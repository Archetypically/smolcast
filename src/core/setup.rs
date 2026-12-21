//! First-run setup (plan §16, decision 044): the choices a first start makes
//! before the palette exists, kept free of Windows APIs so they are tested on
//! the host.
//!
//! smolcast stays one portable exe. A first start by the user (no config yet,
//! no portable marker, not the Store package) offers to put it in a fixed
//! per-user folder, `%LOCALAPPDATA%\Programs\smolcast`, so the sign-in entry
//! and shortcuts keep pointing at it, and to list it under Settings > Apps
//! with an uninstaller. Updates swap the exe in place wherever it is
//! (decision 019), so they work the same installed or portable.

/// A file beside the exe that keeps it portable: setup is never offered.
/// The portable zip ships one; choosing "Run without installing" writes one.
pub const PORTABLE_MARKER: &str = "smolcast.portable";
/// Left in `%LOCALAPPDATA%\\smolcast` by an uninstall that kept settings, so
/// the next download offers setup again although smolcast has run before.
pub const UNINSTALLED_MARKER: &str = "uninstalled";
/// Opens setup even when a first run would not, to install a portable copy.
pub const SETUP_FLAG: &str = "--setup";
/// The Uninstall entry's command: confirm, then remove the installed copy.
pub const UNINSTALL_FLAG: &str = "--uninstall";
/// Passed by setup to the build it starts, beside the updater's wait flag, so
/// that build opens the palette instead of starting quietly in the tray.
pub const AFTER_SETUP_FLAG: &str = "--after-setup";
/// The per-user Uninstall entry, under `HKEY_CURRENT_USER`.
pub const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\smolcast";
/// Our own value in the Uninstall entry: 1 when setup created the install
/// folder, so uninstall removes the folder only then (never a folder that
/// was already there, such as one the user picked, or Downloads for an
/// install in place).
pub const CREATED_FOLDER_VALUE: &str = "smolcastCreatedFolder";
/// The shortcut setup adds to the Start menu and, if asked, the desktop.
pub const SHORTCUT_NAME: &str = "smolcast.lnk";
/// The installed exe's file name, whatever the download was called.
pub const EXE_NAME: &str = "smolcast.exe";

/// What the first start knows before deciding whether to offer setup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FirstStart {
    /// Running from the Microsoft Store package, which the Store installs.
    pub packaged: bool,
    /// [`PORTABLE_MARKER`] is beside the exe.
    pub portable: bool,
    /// smolcast has run here before: `config.toml` exists, or the local
    /// state folder that any run creates (usage, update checks). A copy
    /// from before setup existed is not interrupted after it updates. An
    /// uninstall that kept settings does not count ([`UNINSTALLED_MARKER`]).
    pub used_before: bool,
    /// The exe is already in the folder the Uninstall entry names.
    pub installed_here: bool,
    /// Started at sign-in, by the updater, or by setup itself.
    pub relaunched: bool,
    /// Started with [`SETUP_FLAG`].
    pub asked: bool,
}

/// Whether to show setup before the palette.
pub fn offer_setup(start: FirstStart) -> bool {
    if start.packaged || start.installed_here || start.relaunched {
        return false;
    }
    start.asked || !(start.portable || start.used_before)
}

/// The default install folder under `%LOCALAPPDATA%`.
pub fn default_install_dir(local_app_data: &str) -> String {
    format!(
        "{}\\Programs\\smolcast",
        local_app_data.trim_end_matches(['\\', '/'])
    )
}

/// Why a typed install folder cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderProblem {
    Empty,
    /// Not a full path such as `C:\Tools\smolcast` or `\\server\share\…`.
    NotFull,
    /// The root of a drive or share.
    Root,
    /// A character Windows does not allow in a file name.
    BadCharacter,
}

impl std::fmt::Display for FolderProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "Choose a folder.",
            Self::NotFull => "Use a full path, such as C:\\Tools\\smolcast.",
            Self::Root => "Choose a folder, not the root of a drive.",
            Self::BadCharacter => "A folder name cannot contain < > \" | ? or *.",
        })
    }
}

/// A typed install folder, trimmed and without a trailing separator, or why
/// it cannot be used. Windows path rules, checked as text so they hold on any
/// host: a drive path (`C:\…`) or a UNC path (`\\server\share\…`).
pub fn check_install_dir(text: &str) -> Result<String, FolderProblem> {
    let trimmed = text.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return Err(FolderProblem::Empty);
    }
    let bytes = trimmed.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let unc = trimmed.starts_with("\\\\");
    if drive {
        if bytes.len() == 2 {
            return Err(FolderProblem::Root);
        }
        if !matches!(bytes[2], b'\\' | b'/') {
            return Err(FolderProblem::NotFull);
        }
    } else if unc {
        // \\server\share is the share's root.
        let parts = trimmed[2..].split(['\\', '/']).filter(|p| !p.is_empty());
        if parts.count() < 3 {
            return Err(FolderProblem::Root);
        }
    } else {
        return Err(FolderProblem::NotFull);
    }
    let rest = &trimmed[2..];
    if rest
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | ':') || c.is_control())
    {
        return Err(FolderProblem::BadCharacter);
    }
    Ok(trimmed.replace('/', "\\"))
}

/// Whether two Windows paths name the same place, ignoring case and a
/// trailing separator. NTFS names are case-insensitive for this purpose.
pub fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        p.trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// A registry value in the Uninstall entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegValue {
    Text(String),
    Number(u32),
}

/// The Uninstall entry's values for an exe installed in `dir`, `exe_bytes`
/// long. Settings > Apps shows the name, publisher, version and size, and its
/// Uninstall button runs `UninstallString`.
pub fn uninstall_values(
    dir: &str,
    exe_bytes: u64,
    created_folder: bool,
) -> Vec<(&'static str, RegValue)> {
    let exe = format!("{dir}\\{EXE_NAME}");
    let text = |s: &str| RegValue::Text(s.to_owned());
    vec![
        ("DisplayName", text("smolcast")),
        ("DisplayVersion", text(env!("CARGO_PKG_VERSION"))),
        ("Publisher", text(env!("CARGO_PKG_AUTHORS"))),
        ("DisplayIcon", RegValue::Text(format!("{exe},0"))),
        ("InstallLocation", text(dir)),
        (
            "UninstallString",
            RegValue::Text(format!("\"{exe}\" {UNINSTALL_FLAG}")),
        ),
        ("URLInfoAbout", text(env!("CARGO_PKG_HOMEPAGE"))),
        ("HelpLink", text(env!("CARGO_PKG_REPOSITORY"))),
        ("EstimatedSize", RegValue::Number(size_kib(exe_bytes))),
        ("NoModify", RegValue::Number(1)),
        ("NoRepair", RegValue::Number(1)),
        (
            CREATED_FOLDER_VALUE,
            RegValue::Number(created_folder.into()),
        ),
    ]
}

/// The values a newer build rewrites in an existing Uninstall entry after an
/// update swapped the exe in place, so Settings > Apps shows what runs.
pub fn refreshed_values(exe_bytes: u64) -> Vec<(&'static str, RegValue)> {
    vec![
        (
            "DisplayVersion",
            RegValue::Text(env!("CARGO_PKG_VERSION").to_owned()),
        ),
        ("EstimatedSize", RegValue::Number(size_kib(exe_bytes))),
    ]
}

/// Bytes as whole KiB, rounded up, as `EstimatedSize` wants.
fn size_kib(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX)
}

/// Files setup may put in the install folder, and the only ones uninstall
/// deletes there: the exe and the updater's leftovers (decision 019). The
/// folder itself goes only if setup created it and it is then empty, so
/// choosing an existing folder such as `C:\Tools` never loses anything.
pub const INSTALLED_FILES: [&str; 3] = [EXE_NAME, "smolcast.exe.old", "smolcast.exe.new"];

/// Megabytes to one decimal, for "Space required".
pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// A PowerShell script for `-EncodedCommand`: base64 of its UTF-16LE text,
/// so paths reach PowerShell without a second layer of command-line quoting.
pub fn encode_powershell(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A PowerShell single-quoted string literal. PowerShell ends such a string
/// at `'` and at the typographic single quotes too (U+2018 to U+201B), as
/// in a folder named O’Brien; each is escaped by doubling it.
pub fn powershell_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// The script that removes the installed exe once uninstall's process `pid`
/// has exited (a running exe cannot be deleted), then `created_dir`, the
/// folder setup created, if it is empty. It waits at most 30 seconds, so a
/// stuck or reused process id cannot keep it running.
pub fn cleanup_script(pid: u32, exe: &str, created_dir: Option<&str>) -> String {
    let mut script = format!(
        "Wait-Process -Id {pid} -Timeout 30 -ErrorAction SilentlyContinue; \
         Remove-Item -LiteralPath {} -Force -ErrorAction SilentlyContinue",
        powershell_literal(exe),
    );
    if let Some(dir) = created_dir {
        let dir = powershell_literal(dir);
        script.push_str(&format!(
            "; if (-not (Get-ChildItem -LiteralPath {dir} -Force -ErrorAction SilentlyContinue)) \
             {{ Remove-Item -LiteralPath {dir} -ErrorAction SilentlyContinue }}"
        ));
    }
    script
}

/// The installer's pages, in order. Install runs between Options and Done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SetupPage {
    Welcome,
    License,
    Location,
    Options,
    Installing,
    Done,
}

impl SetupPage {
    /// The page Next leads to; the last page has none.
    pub fn next(self) -> Option<Self> {
        Some(match self {
            Self::Welcome => Self::License,
            Self::License => Self::Location,
            Self::Location => Self::Options,
            Self::Options => Self::Installing,
            Self::Installing => Self::Done,
            Self::Done => return None,
        })
    }

    /// The page Back returns to. Installing and Done cannot go back.
    pub fn back(self) -> Option<Self> {
        match self {
            Self::License => Some(Self::Welcome),
            Self::Location => Some(Self::License),
            Self::Options => Some(Self::Location),
            Self::Welcome | Self::Installing | Self::Done => None,
        }
    }

    /// "Step n of 4" for the pages that ask something.
    pub fn step(self) -> Option<(u8, u8)> {
        let n = match self {
            Self::Welcome => 1,
            Self::License => 2,
            Self::Location => 3,
            Self::Options => 4,
            Self::Installing | Self::Done => return None,
        };
        Some((n, 4))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> FirstStart {
        FirstStart::default()
    }

    #[test]
    fn a_first_start_by_the_user_offers_setup() {
        assert!(offer_setup(fresh()));
    }

    #[test]
    fn a_used_or_portable_copy_is_left_alone() {
        for start in [
            FirstStart {
                used_before: true,
                ..fresh()
            },
            FirstStart {
                portable: true,
                ..fresh()
            },
        ] {
            assert!(!offer_setup(start));
            // Unless the user asks for it.
            assert!(offer_setup(FirstStart {
                asked: true,
                ..start
            }));
        }
    }

    #[test]
    fn never_offered_where_it_cannot_help() {
        for start in [
            FirstStart {
                packaged: true,
                asked: true,
                ..fresh()
            },
            FirstStart {
                installed_here: true,
                asked: true,
                ..fresh()
            },
            FirstStart {
                relaunched: true,
                asked: true,
                ..fresh()
            },
        ] {
            assert!(!offer_setup(start));
        }
    }

    #[test]
    fn the_default_folder_is_under_local_app_data() {
        assert_eq!(
            default_install_dir("C:\\Users\\me\\AppData\\Local\\"),
            "C:\\Users\\me\\AppData\\Local\\Programs\\smolcast"
        );
    }

    #[test]
    fn install_folders_are_checked_as_windows_paths() {
        assert_eq!(
            check_install_dir("  C:\\Tools\\smolcast\\ "),
            Ok("C:\\Tools\\smolcast".to_owned())
        );
        assert_eq!(
            check_install_dir("D:/apps/smolcast"),
            Ok("D:\\apps\\smolcast".to_owned())
        );
        assert_eq!(
            check_install_dir("\\\\server\\share\\smolcast"),
            Ok("\\\\server\\share\\smolcast".to_owned())
        );
        assert_eq!(check_install_dir(""), Err(FolderProblem::Empty));
        assert_eq!(check_install_dir("C:"), Err(FolderProblem::Root));
        assert_eq!(check_install_dir("C:\\"), Err(FolderProblem::Root));
        assert_eq!(
            check_install_dir("\\\\server\\share"),
            Err(FolderProblem::Root)
        );
        assert_eq!(check_install_dir("smolcast"), Err(FolderProblem::NotFull));
        assert_eq!(check_install_dir("C:smolcast"), Err(FolderProblem::NotFull));
        assert_eq!(
            check_install_dir("C:\\what?"),
            Err(FolderProblem::BadCharacter)
        );
        assert_eq!(
            check_install_dir("C:\\a\\b:c"),
            Err(FolderProblem::BadCharacter)
        );
    }

    #[test]
    fn paths_compare_without_case_or_trailing_separator() {
        assert!(same_path(
            "C:\\Users\\Me\\Programs\\",
            "c:/users/me/programs"
        ));
        assert!(!same_path("C:\\a", "C:\\ab"));
    }

    #[test]
    fn the_uninstall_entry_runs_the_installed_exe() {
        let values = uninstall_values(
            "C:\\Users\\me\\AppData\\Local\\Programs\\smolcast",
            8_000_001,
            true,
        );
        let get = |name: &str| values.iter().find(|(n, _)| *n == name).map(|(_, v)| v);
        assert_eq!(
            get("UninstallString"),
            Some(&RegValue::Text(
                "\"C:\\Users\\me\\AppData\\Local\\Programs\\smolcast\\smolcast.exe\" --uninstall"
                    .to_owned()
            ))
        );
        assert_eq!(get("EstimatedSize"), Some(&RegValue::Number(7813)));
        assert_eq!(get(CREATED_FOLDER_VALUE), Some(&RegValue::Number(1)));
        assert_eq!(
            get("DisplayVersion"),
            Some(&RegValue::Text(env!("CARGO_PKG_VERSION").to_owned()))
        );
    }

    #[test]
    fn pages_go_forward_and_back_in_order() {
        let mut page = SetupPage::Welcome;
        let mut seen = vec![page];
        while let Some(next) = page.next() {
            page = next;
            seen.push(page);
        }
        assert_eq!(seen.len(), 6);
        assert_eq!(SetupPage::Options.back(), Some(SetupPage::Location));
        assert_eq!(SetupPage::Installing.back(), None);
        assert_eq!(SetupPage::Done.back(), None);
        assert_eq!(SetupPage::Location.step(), Some((3, 4)));
    }

    #[test]
    fn powershell_scripts_are_encoded_as_utf16_base64() {
        // [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('ab'))
        assert_eq!(encode_powershell("ab"), "YQBiAA==");
        assert_eq!(encode_powershell("a"), "YQA=");
        assert_eq!(encode_powershell("abc"), "YQBiAGMA");
        assert_eq!(powershell_literal("C:\\it's"), "'C:\\it''s'");
        assert_eq!(
            powershell_literal("O\u{2019}Brien"),
            "'O\u{2019}\u{2019}Brien'"
        );
        let script = cleanup_script(42, "C:\\x\\smolcast.exe", Some("C:\\x"));
        assert!(script.starts_with("Wait-Process -Id 42 -Timeout 30 "));
        assert!(script.contains("-LiteralPath 'C:\\x\\smolcast.exe' -Force"));
        assert!(script.contains("Get-ChildItem -LiteralPath 'C:\\x'"));
        // A folder setup did not create is never removed.
        assert!(!cleanup_script(42, "C:\\x\\smolcast.exe", None).contains("Get-ChildItem"));
    }

    #[test]
    fn sizes_read_as_megabytes() {
        assert_eq!(megabytes(8_234_567), "8.2 MB");
    }
}
