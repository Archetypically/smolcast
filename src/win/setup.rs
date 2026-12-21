//! First-run setup and uninstall on Windows (plan §16, decision 044): copy
//! the running exe into a per-user folder, add its shortcuts and its
//! Uninstall entry under `HKEY_CURRENT_USER`, and take all of that away again.
//! Nothing here needs admin rights or writes outside the user's profile,
//! except a folder the user chose.
//!
//! The decisions (whether to offer setup, which folder, which values) are in
//! `core::setup`; this module only carries them out.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::System::ProcessStatus::K32EnumProcesses;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_System, IShellLinkW,
    ShellLink,
};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::core::config::{self, Settings};
use crate::core::config_edit;
use crate::core::setup::{
    self, AFTER_SETUP_FLAG, CREATED_FOLDER_VALUE, EXE_NAME, FirstStart, INSTALLED_FILES,
    PORTABLE_MARKER, RegValue, SETUP_FLAG, SHORTCUT_NAME, UNINSTALL_KEY, UNINSTALLED_MARKER,
};
use crate::win::persistence::{StatePaths, atomic_write};
use crate::win::shell::ComApartment;
use crate::win::update::WAIT_PID_FLAG;
use crate::win::{autostart, from_wide_nul, known_folder, package, read_value, wide, wide_path};

/// `CREATE_NO_WINDOW`: the cleanup script runs without a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How long a closed smolcast may take to exit before setup carries on.
const EXIT_WAIT_MS: u32 = 5_000;

/// What this start knows for [`setup::offer_setup`].
pub fn first_start(paths: &StatePaths) -> FirstStart {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let exe_dir = current_dir();
    FirstStart {
        packaged: package::is_packaged(),
        portable: exe_dir
            .as_ref()
            .is_some_and(|dir| dir.join(PORTABLE_MARKER).exists()),
        used_before: (paths.config.exists() || local_state(paths).is_some_and(|dir| dir.exists()))
            && !local_state(paths).is_some_and(|dir| dir.join(UNINSTALLED_MARKER).exists()),
        installed_here: is_installed_copy(),
        relaunched: has(WAIT_PID_FLAG) || has(autostart::LOGIN_FLAG) || has(AFTER_SETUP_FLAG),
        asked: has(SETUP_FLAG),
    }
}

/// `%LOCALAPPDATA%\smolcast`, which any run creates.
fn local_state(paths: &StatePaths) -> Option<&Path> {
    paths.usage.parent()
}

/// The folder holding the running exe.
fn current_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_owned)
}

/// The default install folder, `%LOCALAPPDATA%\Programs\smolcast`.
pub fn default_dir() -> String {
    known_folder(&FOLDERID_LocalAppData)
        .map(|dir| setup::default_install_dir(&dir.to_string_lossy()))
        .unwrap_or_default()
}

/// The running exe's size, for "Space required" and `EstimatedSize`.
pub fn exe_size() -> u64 {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map_or(0, |meta| meta.len())
}

/// What setup was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallChoices {
    /// Checked by `setup::check_install_dir`.
    pub dir: String,
    pub start_menu: bool,
    pub desktop: bool,
    pub start_at_login: bool,
}

/// One install or uninstall step, as the progress page names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Copying,
    Shortcuts,
    Registering,
    Settings,
    Removing,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Self::Copying => "Copying smolcast.exe…",
            Self::Shortcuts => "Adding shortcuts…",
            Self::Registering => "Adding smolcast to Installed apps…",
            Self::Settings => "Saving your choices…",
            Self::Removing => "Removing smolcast…",
        }
    }
}

/// Install as `choices` say. Returns the installed exe. A failure names the
/// step; what was done before it stays, and running setup again repairs it.
pub fn install(
    choices: &InstallChoices,
    paths: &StatePaths,
    mut progress: impl FnMut(Step),
) -> Result<PathBuf, String> {
    let source =
        std::env::current_exe().map_err(|e| format!("Could not find smolcast.exe: {e}"))?;
    let dir = PathBuf::from(&choices.dir);
    let target = dir.join(EXE_NAME);

    // Whether uninstall may remove the folder: setup creates it now, or a
    // setup before this one did.
    let created_folder = !dir.exists()
        || (installed_location()
            .is_some_and(|installed| setup::same_path(&installed, &choices.dir))
            && created_folder());
    if !setup::same_path(&source.to_string_lossy(), &target.to_string_lossy()) {
        progress(Step::Copying);
        // A copy in the target still running holds it open. This process
        // holds the single-instance mutex, so that can only be one started
        // in another Windows session.
        close_others(&target);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        copy_exe(&source, &target)?;
    }

    progress(Step::Shortcuts);
    let _com = ComApartment::enter().map_err(|e| format!("Could not add shortcuts: {e}"))?;
    for (wanted, folder) in [
        (choices.start_menu, FOLDERID_Programs),
        (choices.desktop, FOLDERID_Desktop),
    ] {
        let Some(link) = known_folder(&folder).map(|dir| dir.join(SHORTCUT_NAME)) else {
            continue;
        };
        if wanted {
            create_shortcut(&link, &target)
                .map_err(|e| format!("Could not add {}: {e}", link.display()))?;
        } else {
            // Unticked on a reinstall: drop the one setup made before.
            remove_shortcut_to(&link, &target);
        }
    }

    progress(Step::Registering);
    write_uninstall_entry(&setup::uninstall_values(
        &choices.dir,
        exe_size(),
        created_folder,
    ))
    .map_err(|code| format!("Could not add smolcast to Installed apps (error {code})."))?;

    // The installed copy reconciles the Run key with this setting when it
    // starts (plan §12.7), from its own path. Writing the config also marks
    // smolcast as set up, so setup is not offered again.
    progress(Step::Settings);
    save_start_at_login(&paths.config, choices.start_at_login)?;
    if let Some(dir) = local_state(paths) {
        let _ = std::fs::remove_file(dir.join(UNINSTALLED_MARKER));
    }
    Ok(target)
}

/// Copy `source` over `target`. A `target` still in use is renamed aside
/// first, as the updater does (decision 019), and the old copy removed.
fn copy_exe(source: &Path, target: &Path) -> Result<(), String> {
    let with = |suffix: &str| {
        let mut name = target.file_name().unwrap_or_default().to_owned();
        name.push(suffix);
        target.with_file_name(name)
    };
    let (new, old) = (with(".new"), with(".old"));
    let failed = |e: std::io::Error| format!("Could not copy smolcast.exe: {e}");
    std::fs::copy(source, &new).map_err(failed)?;
    let _ = std::fs::remove_file(&old);
    if target.exists()
        && let Err(e) = std::fs::rename(target, &old)
    {
        let _ = std::fs::remove_file(&new);
        return Err(failed(e));
    }
    if let Err(e) = std::fs::rename(&new, target) {
        let _ = std::fs::rename(&old, target);
        let _ = std::fs::remove_file(&new);
        return Err(failed(e));
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Set `start_at_login` in `config.toml`, creating the file with defaults
/// when it is absent. An existing file keeps its comments (§10.2) and is
/// never overwritten when it does not parse.
fn save_start_at_login(path: &Path, enabled: bool) -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("Could not save your choices: {e}");
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(failed(&e)),
    };
    let mut settings = match &existing {
        Some(text) => {
            config::parse_str(text, path)
                .map_err(|e| failed(&e))?
                .settings
        }
        None => Settings::default(),
    };
    if existing.is_some() && settings.start_at_login == enabled {
        return Ok(());
    }
    settings.start_at_login = enabled;
    let text = config_edit::write_settings(existing.as_deref(), &settings, path)
        .map_err(|e| failed(&e))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    }
    atomic_write(path, text.as_bytes()).map_err(|e| failed(&e))
}

/// "Run without installing": a marker beside the exe keeps it portable, so
/// setup is not offered again. A folder that is not writable only means the
/// offer comes back next time.
pub fn keep_portable() {
    if let Some(dir) = current_dir() {
        let _ = std::fs::write(
            dir.join(PORTABLE_MARKER),
            "This file keeps smolcast portable. smolcast runs from this folder and never offers setup.\r\n",
        );
    }
}

/// Start `exe` to take over from this process: it waits for this one to
/// exit, then opens the palette (decision 037).
pub fn start(exe: &Path) -> std::io::Result<()> {
    std::process::Command::new(exe)
        .arg(WAIT_PID_FLAG)
        .arg(std::process::id().to_string())
        .arg(AFTER_SETUP_FLAG)
        .spawn()
        .map(drop)
}

/// The folder the Uninstall entry names, if there is an entry.
pub fn installed_location() -> Option<String> {
    let key = wide(UNINSTALL_KEY);
    let mut buffer = vec![0u16; 2048];
    let mut bytes = (buffer.len() * 2) as u32;
    read_value(
        HKEY_CURRENT_USER,
        PCWSTR(key.as_ptr()),
        windows::core::w!("InstallLocation"),
        RRF_RT_REG_SZ,
        buffer.as_mut_ptr().cast(),
        &mut bytes,
    )?;
    let location = from_wide_nul(&buffer);
    (!location.is_empty()).then_some(location)
}

/// After an update swapped the installed exe in place, bring the Uninstall
/// entry's version and size up to date. Only the installed copy does this; a
/// portable copy elsewhere leaves the entry alone.
pub fn refresh_uninstall_entry() {
    if is_installed_copy() {
        let _ = write_uninstall_entry(&setup::refreshed_values(exe_size()));
    }
}

/// Whether the Uninstall entry says setup created the install folder.
fn created_folder() -> bool {
    let key = wide(UNINSTALL_KEY);
    let name = wide(CREATED_FOLDER_VALUE);
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    read_value(
        HKEY_CURRENT_USER,
        PCWSTR(key.as_ptr()),
        PCWSTR(name.as_ptr()),
        RRF_RT_REG_DWORD,
        (&mut value as *mut u32).cast(),
        &mut bytes,
    )
    .is_some()
        && value == 1
}

/// Closes the key on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// Create or update the Uninstall entry with `values`. Errors are the
/// Win32 code.
fn write_uninstall_entry(values: &[(&str, RegValue)]) -> Result<(), u32> {
    let subkey = wide(UNINSTALL_KEY);
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status.0);
    }
    let key = Key(key);
    for (name, value) in values {
        let name = wide(name);
        let (kind, data): (_, Vec<u8>) = match value {
            RegValue::Text(text) => (
                REG_SZ,
                wide(text).into_iter().flat_map(u16::to_le_bytes).collect(),
            ),
            RegValue::Number(n) => (REG_DWORD, n.to_le_bytes().to_vec()),
        };
        let status =
            unsafe { RegSetValueExW(key.0, PCWSTR(name.as_ptr()), None, kind, Some(&data)) };
        if status != ERROR_SUCCESS {
            return Err(status.0);
        }
    }
    Ok(())
}

/// Delete the Uninstall entry and everything under it. An absent entry is
/// fine.
fn remove_uninstall_entry() -> Result<(), u32> {
    let subkey = wide(UNINSTALL_KEY);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr())) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(status.0)
    }
}

/// A shortcut at `link` that opens `target` from its folder.
fn create_shortcut(link: &Path, target: &Path) -> windows::core::Result<()> {
    let target_w = wide_path(target);
    let dir_w = wide_path(target.parent().unwrap_or(target));
    let description = wide("Open smolcast, the command palette");
    let link_w = wide_path(link);
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell_link.SetPath(PCWSTR(target_w.as_ptr()))?;
        shell_link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))?;
        shell_link.SetDescription(PCWSTR(description.as_ptr()))?;
        shell_link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)?;
        shell_link
            .cast::<IPersistFile>()?
            .Save(PCWSTR(link_w.as_ptr()), true)
    }
}

/// Delete the shortcut at `link` if it opens `target`; one the user made
/// for something else under the same name stays.
fn remove_shortcut_to(link: &Path, target: &Path) {
    if link_target(link).is_some_and(|t| setup::same_path(&t, &target.to_string_lossy())) {
        let _ = std::fs::remove_file(link);
    }
}

/// The file a shortcut opens. Needs COM on this thread.
fn link_target(link: &Path) -> Option<String> {
    if !link.exists() {
        return None;
    }
    let link_w = wide_path(link);
    let mut buffer = vec![0u16; 32 * 1024];
    unsafe {
        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        shell_link
            .cast::<IPersistFile>()
            .ok()?
            .Load(PCWSTR(link_w.as_ptr()), STGM_READ)
            .ok()?;
        shell_link
            .GetPath(&mut buffer, std::ptr::null_mut(), 0)
            .ok()?;
    }
    let target = from_wide_nul(&buffer);
    (!target.is_empty()).then_some(target)
}

/// Owns a process handle.
struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// End every other process of this user running `exe`, waiting briefly for
/// each to exit. smolcast keeps no state that a hard exit loses: its files
/// are replaced atomically (§10.5).
fn close_others(exe: &Path) {
    let exe = exe.to_string_lossy();
    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    let listed = unsafe {
        K32EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * size_of::<u32>()) as u32,
            &mut needed,
        )
    };
    if !listed.as_bool() {
        return;
    }
    pids.truncate(needed as usize / size_of::<u32>());
    let own = std::process::id();
    for pid in pids.into_iter().filter(|&pid| pid != 0 && pid != own) {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        // Other users' and protected processes refuse; they are not ours.
        let Ok(handle) = (unsafe { OpenProcess(access, false, pid) }) else {
            continue;
        };
        let process = Process(handle);
        if image_path(&process).is_some_and(|path| setup::same_path(&path, &exe))
            && unsafe { TerminateProcess(process.0, 0) }.is_ok()
        {
            unsafe { WaitForSingleObject(process.0, EXIT_WAIT_MS) };
        }
    }
}

fn image_path(process: &Process) -> Option<String> {
    let mut buffer = vec![0u16; 32 * 1024];
    let mut len = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// Whether this exe is the installed copy: `smolcast.exe` in the folder the
/// Uninstall entry names. Uninstall acts only from it; from any other copy
/// it would remove an install that copy is not part of.
pub fn is_installed_copy() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let named = exe
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(EXE_NAME));
    named
        && exe
            .parent()
            .zip(installed_location())
            .is_some_and(|(dir, installed)| setup::same_path(&dir.to_string_lossy(), &installed))
}

/// Remove the installed copy: other running copies, shortcuts, its sign-in
/// entry, the files setup put in the folder (never anything else), if asked
/// settings and history, and last the Uninstall entry, so a failure part way
/// leaves an uninstall to run again. Returns the install folder if setup
/// created it, for [`remove_self_after_exit`], which deletes the running exe
/// once this process ends.
pub fn uninstall(
    paths: &StatePaths,
    remove_data: bool,
    mut progress: impl FnMut(Step),
) -> Result<Option<PathBuf>, String> {
    if !is_installed_copy() {
        return Err("This copy of smolcast is not the installed one.".to_owned());
    }
    let exe = std::env::current_exe().map_err(|e| format!("Could not find smolcast.exe: {e}"))?;
    let dir = exe.parent().map(Path::to_owned).unwrap_or_default();
    let created = created_folder().then(|| dir.clone());

    progress(Step::Removing);
    close_others(&exe);
    if let Ok(_com) = ComApartment::enter() {
        for folder in [FOLDERID_Programs, FOLDERID_Desktop] {
            if let Some(link) = known_folder(&folder).map(|dir| dir.join(SHORTCUT_NAME)) {
                remove_shortcut_to(&link, &exe);
            }
        }
    }
    autostart::remove_if_starts(&exe)
        .map_err(|e| format!("Could not remove the sign-in entry: {e}"))?;
    for name in INSTALLED_FILES.iter().filter(|&&name| name != EXE_NAME) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    if !remove_data && let Some(dir) = local_state(paths) {
        // Settings stay; a later download should still offer setup.
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(dir.join(UNINSTALLED_MARKER), "");
    }
    if remove_data {
        for data in [paths.config.parent(), paths.usage.parent()]
            .into_iter()
            .flatten()
        {
            match std::fs::remove_dir_all(data) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Could not delete {}: {e}", data.display())),
            }
        }
    }
    remove_uninstall_entry()
        .map_err(|code| format!("Could not remove smolcast from Installed apps (error {code})."))?;
    Ok(created)
}

/// Delete the running exe once this process has exited, then `created_dir`
/// if it is empty, through a hidden PowerShell that waits for the exit.
pub fn remove_self_after_exit(created_dir: Option<&Path>) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let created_dir = created_dir.map(|dir| dir.to_string_lossy().into_owned());
    let script = setup::cleanup_script(
        std::process::id(),
        &exe.to_string_lossy(),
        created_dir.as_deref(),
    );
    let powershell = known_folder(&FOLDERID_System)
        .map(|system| system.join("WindowsPowerShell\\v1.0\\powershell.exe"))
        .ok_or_else(|| std::io::Error::other("System32 not found"))?;
    std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden"])
        .args(["-EncodedCommand", &setup::encode_powershell(&script)])
        // Not left in the folder it deletes.
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
}
