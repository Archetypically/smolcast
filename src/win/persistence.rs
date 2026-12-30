//! Persistence (plan §10.1, §10.4–§10.5): exact state paths, atomic replace,
//! usage quarantine, and the single state-writer thread.
//!
//! Every write goes to a same-directory `<name>.<pid>.<counter>.tmp`, is
//! flushed with `sync_all`, and replaces the destination with
//! `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`. A failure leaves the
//! previous destination untouched; nothing is ever truncated in place.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{
    ERROR_INVALID_DATA, HLOCAL, LocalFree, NTE_BAD_DATA, NTE_BAD_KEY_STATE,
};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};
use windows::core::PCWSTR;

use crate::app::model::{AppEvent, Wake};
use crate::app::notice::{Notice, Severity, op};
use crate::core::favorites::Favorites;
use crate::core::hidden::Hidden;
use crate::core::history::{Payload, decode_record};
use crate::core::tickers::QuoteCache;
use crate::core::usage::Usage;
use crate::core::weather::Forecast;
use crate::win::{known_folder, wide_path};

/// Temp files older than this are leftovers from a crashed write (§10.5).
const STALE_TEMP_AGE: Duration = Duration::from_secs(24 * 60 * 60);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Exact product paths (§10.1).
#[derive(Clone, Debug)]
pub struct StatePaths {
    /// `%APPDATA%\smolcast\config.toml`
    pub config: PathBuf,
    /// `%APPDATA%\smolcast\favorites.json`: user-curated, so it roams with
    /// the config rather than living with the usage cache.
    pub favorites: PathBuf,
    /// `%APPDATA%\smolcast\hidden.json`: user-curated, like favorites.
    pub hidden: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\usage.json`
    pub usage: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\clipboard\`: one DPAPI-encrypted file per
    /// persisted history entry (§7.2).
    pub clipboard_dir: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\update.json`: when updates were last
    /// checked and any skipped version (§13).
    pub update_state: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\weather.json`: the last forecast (§17).
    pub weather: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\tickers.json`: the last stock quotes (§18).
    pub tickers: PathBuf,
    /// `%LOCALAPPDATA%\smolcast\crash.log`: panics, newest last (§14).
    pub crash_log: PathBuf,
}

impl StatePaths {
    pub fn resolve() -> Option<Self> {
        let roaming = known_folder(&FOLDERID_RoamingAppData)?.join("smolcast");
        let local = known_folder(&FOLDERID_LocalAppData)?.join("smolcast");
        Some(Self {
            config: roaming.join("config.toml"),
            favorites: roaming.join("favorites.json"),
            hidden: roaming.join("hidden.json"),
            usage: local.join("usage.json"),
            clipboard_dir: local.join("clipboard"),
            update_state: local.join("update.json"),
            weather: local.join("weather.json"),
            tickers: local.join("tickers.json"),
            crash_log: local.join("crash.log"),
        })
    }
}

/// A persistence failure. Carries the operation and path, never file content.
#[derive(Debug)]
pub struct PersistError {
    pub operation: &'static str,
    pub path: PathBuf,
    pub source: io::Error,
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for PersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn err(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> PersistError + use<> {
    let path = path.to_owned();
    move |source| PersistError {
        operation,
        path,
        source,
    }
}

/// Atomically replace `dest` with `bytes` (§10.5 steps 1–5).
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), PersistError> {
    let dir = dest
        .parent()
        .ok_or_else(|| err("resolve directory of", dest)(io::ErrorKind::InvalidInput.into()))?;
    fs::create_dir_all(dir).map_err(err("create directory", dir))?;

    let temp = dir.join(temp_name(dest, std::process::id(), next_counter()));
    let result = write_synced(&temp, bytes)
        .and_then(|()| move_replace(&temp, dest).map_err(err("replace", dest)));
    if result.is_err() {
        // Best effort: the temp file is ours and never valid state.
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_synced(temp: &Path, bytes: &[u8]) -> Result<(), PersistError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)
        .map_err(err("create", temp))?;
    file.write_all(bytes).map_err(err("write", temp))?;
    file.sync_all().map_err(err("flush", temp))
}

fn move_replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = wide_path(from);
    let to = wide_path(to);
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(io::Error::from)
}

fn next_counter() -> u64 {
    TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// `<file name>.<pid>.<counter>.tmp`
fn temp_name(dest: &Path, pid: u32, counter: u64) -> String {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    format!("{name}.{pid}.{counter}.tmp")
}

/// True only for names produced by [`temp_name`] for `dest_name`.
fn is_temp_for(file_name: &str, dest_name: &str) -> bool {
    let Some(rest) = file_name
        .strip_prefix(dest_name)
        .and_then(|r| r.strip_prefix('.'))
        .and_then(|r| r.strip_suffix(".tmp"))
    else {
        return false;
    };
    let mut parts = rest.split('.');
    let numeric =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    numeric(parts.next()) && numeric(parts.next()) && parts.next().is_none()
}

/// Delete this destination's smolcast temp files older than 24 hours (§10.5).
/// Returns how many were removed; failures are ignored because a leftover temp
/// file is never read as state.
pub fn remove_stale_temps(dest: &Path) -> usize {
    let (Some(dir), Some(dest_name)) = (dest.parent(), dest.file_name()) else {
        return 0;
    };
    let dest_name = dest_name.to_string_lossy();
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    entries
        .flatten()
        .filter(|entry| is_temp_for(&entry.file_name().to_string_lossy(), &dest_name))
        .filter(|entry| {
            entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_TEMP_AGE)
        })
        .filter(|entry| fs::remove_file(entry.path()).is_ok())
        .count()
}

/// State read from disk at startup. `writable` is false when a file exists
/// but could not be read or moved aside: saving would replace data that may
/// still be good, so this session keeps changes in memory only.
pub struct Stored<T> {
    pub value: T,
    pub writable: bool,
}

/// Load usage state (§10.4); see [`load_versioned`].
pub fn load_usage(path: &Path) -> (Stored<Usage>, Option<Notice>) {
    load_versioned(path, "usage", "Launch history", op::USAGE, Usage::decode)
}

/// Load favorites; see [`load_versioned`].
pub fn load_favorites(path: &Path) -> (Stored<Favorites>, Option<Notice>) {
    load_versioned(
        path,
        "favorites",
        "Favorites",
        op::LAUNCHER,
        Favorites::decode,
    )
}

/// Load hidden entries; see [`load_versioned`].
pub fn load_hidden(path: &Path) -> (Stored<Hidden>, Option<Notice>) {
    load_versioned(
        path,
        "hidden",
        "Hidden entries",
        op::LAUNCHER,
        Hidden::decode,
    )
}

/// The last forecast, or `None` when there is none to read. It is a cache:
/// the next summon asks again.
pub fn load_forecast(path: &Path) -> Option<Forecast> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The last stock quotes, or `None` when there is none to read. It is a cache:
/// the next summon asks again.
pub fn load_tickers(path: &Path) -> Option<QuoteCache> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Missing means empty and writable. A file that does not decode is renamed
/// to `<stem>.corrupt-<unix_ms>.json` and replaced by empty state. A file
/// that cannot be read (locked, access denied) or moved aside is never
/// overwritten: the session starts empty without saving, and says so.
fn load_versioned<T: Default, E: std::fmt::Display>(
    path: &Path,
    stem: &str,
    what: &str,
    operation: &'static str,
    decode: impl Fn(&[u8]) -> Result<T, E>,
) -> (Stored<T>, Option<Notice>) {
    let empty = |writable, message: String| {
        let notice = Notice::new(Severity::Warning, operation, message);
        (
            Stored {
                value: T::default(),
                writable,
            },
            Some(notice),
        )
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let stored = Stored {
                value: T::default(),
                writable: true,
            };
            return (stored, None);
        }
        Err(e) => {
            return empty(
                false,
                format!("{what} could not be read ({e}); changes this session will not be saved."),
            );
        }
    };
    match decode(&bytes) {
        Ok(value) => (
            Stored {
                value,
                writable: true,
            },
            None,
        ),
        Err(decode_error) => {
            let aside = path.with_file_name(format!("{stem}.corrupt-{}.json", unix_ms_now()));
            match fs::rename(path, &aside) {
                Ok(()) => empty(
                    true,
                    format!(
                        "{what} was unreadable ({decode_error}) and was reset; the old file was \
                         kept as {}.",
                        aside.display()
                    ),
                ),
                Err(e) => empty(
                    false,
                    format!(
                        "{what} was unreadable ({decode_error}) and could not be moved aside \
                         ({e}); changes this session will not be saved."
                    ),
                ),
            }
        }
    }
}

/// Current UTC time in Unix milliseconds; a pre-1970 clock reads as 0.
pub fn unix_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Persisted clipboard-history operations (§7.2), executed in order.
pub enum ClipboardStoreCommand {
    /// Encrypt and write one entry record (from `encode_record`).
    Save {
        token: String,
        record: Vec<u8>,
    },
    Delete {
        token: String,
    },
    /// Delete every stored entry.
    Clear,
    /// Decrypt and decode every stored entry; the result arrives as
    /// `AppEvent::ClipboardHistoryLoaded`.
    Load {
        item_cap: usize,
    },
}

/// One entry read back from disk.
#[derive(Debug)]
pub struct LoadedEntry {
    pub token: String,
    pub payload: Payload,
    pub captured_at_ms: i64,
}

const CLIP_EXTENSION: &str = "clip";
/// DPAPI secondary entropy: binds blobs to this purpose.
const CLIP_ENTROPY: &[u8] = b"smolcast.clipboard.v1";

enum WriterCommand {
    Usage {
        generation: u64,
        bytes: Vec<u8>,
    },
    /// The whole favorites document; the newest queued one wins.
    Favorites(Vec<u8>),
    /// The whole hidden-entries document; the newest queued one wins.
    Hidden(Vec<u8>),
    /// The last forecast to keep, or `None` to delete the file.
    Forecast(Option<Vec<u8>>),
    /// The last stock quotes to keep, or `None` to delete the file.
    Tickers(Option<Vec<u8>>),
    Clipboard(ClipboardStoreCommand),
    Shutdown,
}

/// The one persistence worker (§10.5). It serializes writes and coalesces
/// queued usage snapshots to the newest generation, so an older snapshot can
/// never replace a newer one.
pub struct StateWriter {
    tx: Sender<WriterCommand>,
    join: Option<JoinHandle<()>>,
}

impl StateWriter {
    pub fn start(paths: &StatePaths, wake: Wake) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let paths = paths.clone();
        let join = thread::Builder::new()
            .name("smolcast-state".into())
            .spawn(move || writer_main(rx, paths, wake))?;
        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    /// Queue a usage snapshot. `generation` must increase with every snapshot.
    pub fn save_usage(&self, generation: u64, bytes: Vec<u8>) {
        let _ = self.tx.send(WriterCommand::Usage { generation, bytes });
    }

    pub fn save_favorites(&self, bytes: Vec<u8>) {
        let _ = self.tx.send(WriterCommand::Favorites(bytes));
    }

    pub fn save_hidden(&self, bytes: Vec<u8>) {
        let _ = self.tx.send(WriterCommand::Hidden(bytes));
    }

    /// Keep the last forecast, or forget it with `None` (§17).
    pub fn save_forecast(&self, bytes: Option<Vec<u8>>) {
        let _ = self.tx.send(WriterCommand::Forecast(bytes));
    }

    /// Keep the last stock quotes, or forget them with `None` (§18).
    pub fn save_tickers(&self, bytes: Option<Vec<u8>>) {
        let _ = self.tx.send(WriterCommand::Tickers(bytes));
    }

    pub fn clipboard(&self, command: ClipboardStoreCommand) {
        let _ = self.tx.send(WriterCommand::Clipboard(command));
    }

    /// Flush queued snapshots, stop, and join (§1.5 step 4).
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = self.tx.send(WriterCommand::Shutdown);
            let _ = join.join();
        }
    }
}

impl Drop for StateWriter {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn writer_main(rx: Receiver<WriterCommand>, paths: StatePaths, wake: Wake) {
    let StatePaths {
        usage: usage_path,
        clipboard_dir,
        favorites: favorites_path,
        hidden: hidden_path,
        weather: weather_path,
        tickers: tickers_path,
        ..
    } = paths;
    remove_stale_temps(&usage_path);
    remove_stale_temps(&favorites_path);
    remove_stale_temps(&hidden_path);
    remove_stale_temps(&weather_path);
    remove_stale_temps(&tickers_path);
    let mut written_generation = 0u64;
    while let Ok(first) = rx.recv() {
        let mut newest: Option<(u64, Vec<u8>)> = None;
        let mut favorites: Option<Vec<u8>> = None;
        let mut hidden: Option<Vec<u8>> = None;
        let mut stop = false;
        for command in std::iter::once(first).chain(rx.try_iter()) {
            match command {
                WriterCommand::Usage { generation, bytes } => {
                    if newest.as_ref().is_none_or(|(g, _)| generation > *g) {
                        newest = Some((generation, bytes));
                    }
                }
                WriterCommand::Favorites(bytes) => favorites = Some(bytes),
                WriterCommand::Hidden(bytes) => hidden = Some(bytes),
                // A lost cache write only means asking again after a restart.
                WriterCommand::Forecast(Some(bytes)) => {
                    let _ = atomic_write(&weather_path, &bytes);
                }
                WriterCommand::Forecast(None) => {
                    let _ = fs::remove_file(&weather_path);
                }
                WriterCommand::Tickers(Some(bytes)) => {
                    let _ = atomic_write(&tickers_path, &bytes);
                }
                WriterCommand::Tickers(None) => {
                    let _ = fs::remove_file(&tickers_path);
                }
                // Clipboard operations are not coalesced: each runs in order.
                WriterCommand::Clipboard(command) => {
                    clipboard_store(&clipboard_dir, command, &wake)
                }
                WriterCommand::Shutdown => stop = true,
            }
        }
        save_document(&favorites_path, favorites, "favorites", &wake);
        save_document(&hidden_path, hidden, "hidden entries", &wake);
        if let Some((generation, bytes)) = newest
            && generation > written_generation
        {
            match atomic_write(&usage_path, &bytes) {
                Ok(()) => written_generation = generation,
                Err(e) => wake.send(AppEvent::Notice(Notice::new(
                    Severity::Warning,
                    op::USAGE,
                    format!("Could not save launch history: {e}"),
                ))),
            }
        }
        if stop {
            break;
        }
    }
}

/// Write a whole-document snapshot; a failed write is reported as a notice.
fn save_document(path: &Path, bytes: Option<Vec<u8>>, what: &str, wake: &Wake) {
    if let Some(bytes) = bytes
        && let Err(e) = atomic_write(path, &bytes)
    {
        wake.send(AppEvent::Notice(Notice::new(
            Severity::Warning,
            op::LAUNCHER,
            format!("Could not save {what}: {e}"),
        )));
    }
}

fn clipboard_store(dir: &Path, command: ClipboardStoreCommand, wake: &Wake) {
    let failed = |e: String| {
        wake.send(AppEvent::Notice(Notice::new(
            Severity::Warning,
            op::CLIPBOARD,
            format!("Clipboard history storage: {e}"),
        )));
    };
    match command {
        ClipboardStoreCommand::Save { token, record } => {
            let path = dir.join(format!("{token}.{CLIP_EXTENSION}"));
            match dpapi_protect(&record) {
                Ok(blob) => {
                    if let Err(e) = atomic_write(&path, &blob) {
                        failed(e.to_string());
                    }
                }
                Err(e) => failed(format!("encrypt: {e}")),
            }
        }
        ClipboardStoreCommand::Delete { token } => {
            let _ = fs::remove_file(dir.join(format!("{token}.{CLIP_EXTENSION}")));
        }
        ClipboardStoreCommand::Clear => {
            for path in clip_files(dir) {
                let _ = fs::remove_file(path);
            }
        }
        ClipboardStoreCommand::Load { item_cap } => {
            let entries = load_clipboard(dir, item_cap);
            wake.send(AppEvent::ClipboardHistoryLoaded(entries));
        }
    }
}

/// Stored entry files, plus removal of this directory's stale temp files.
fn clip_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.extension().is_some_and(|e| e == CLIP_EXTENSION) {
            files.push(path);
        } else if let Some(dest) = name.find(".clip.").map(|i| &name[..i + 5])
            && is_temp_for(&name, dest)
        {
            remove_stale_temps(&dir.join(dest));
        }
    }
    files
}

/// Read every stored entry, oldest first. A file that is definitely bad is
/// deleted: it decrypts but does not decode, or DPAPI calls it damaged or
/// its key gone (a Windows password reset). Any other decryption failure may
/// pass (the profile still loading), so the file is kept, as is one that
/// cannot be read right now (an antivirus or indexer holding it) and a
/// record over the current item cap, which a later higher cap can load
/// again.
fn load_clipboard(dir: &Path, item_cap: usize) -> Vec<LoadedEntry> {
    let mut loaded = Vec::new();
    for path in clip_files(dir) {
        let Some(token) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        let Ok(blob) = fs::read(&path) else {
            continue;
        };
        let plain = match dpapi_unprotect(&blob) {
            Ok(plain) => plain,
            Err(e) if is_bad_blob(&e) => {
                let _ = fs::remove_file(&path);
                continue;
            }
            Err(_) => continue,
        };
        match decode_record(&plain, usize::MAX) {
            Ok((payload, _)) if payload.byte_len() > item_cap => {}
            Ok((payload, captured_at_ms)) => loaded.push(LoadedEntry {
                token,
                payload,
                captured_at_ms,
            }),
            Err(_) => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    loaded.sort_by(|a, b| {
        a.captured_at_ms
            .cmp(&b.captured_at_ms)
            .then_with(|| a.token.cmp(&b.token))
    });
    loaded
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    }
}

/// Copy a DPAPI output blob, zero it, and free it.
fn take_blob(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe {
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(Some(HLOCAL(out.pbData.cast())));
    }
    bytes
}

/// Encrypt for the current Windows user (DPAPI, user scope).
fn dpapi_protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let (input, entropy) = (blob(plain), blob(CLIP_ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .map_err(io::Error::from)?;
    Ok(take_blob(out))
}

/// DPAPI errors that will not pass: a damaged blob, or a key that no longer
/// exists.
fn is_bad_blob(e: &windows::core::Error) -> bool {
    let code = e.code();
    code == ERROR_INVALID_DATA.to_hresult() || code == NTE_BAD_DATA || code == NTE_BAD_KEY_STATE
}

fn dpapi_unprotect(cipher: &[u8]) -> windows::core::Result<Vec<u8>> {
    let (input, entropy) = (blob(cipher), blob(CLIP_ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }?;
    Ok(take_blob(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_names_round_trip_and_reject_lookalikes() {
        let dest = Path::new("C:\\x\\usage.json");
        let name = temp_name(dest, 4242, 7);
        assert_eq!(name, "usage.json.4242.7.tmp");
        assert!(is_temp_for(&name, "usage.json"));
        for other in [
            "usage.json",
            "usage.json.tmp",
            "usage.json.1.tmp",
            "usage.json.1.2.3.tmp",
            "usage.json.a.2.tmp",
            "usage.json..2.tmp",
            "config.toml.1.2.tmp",
            "usage.json.1.2.tmp.bak",
            "usage.corrupt-1.json",
        ] {
            assert!(!is_temp_for(other, "usage.json"), "{other}");
        }
    }
}
