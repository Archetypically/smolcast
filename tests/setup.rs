//! Setup walk-through (plan §16, decision 044): the real exe's first run on a
//! real desktop, driven with real keys like the smoke test (decision 029).
//! It installs, checks what a user would find afterwards (the installed exe
//! running, Start menu, Installed apps, start at sign-in), uninstalls through
//! the Installed apps command, and checks that it all went away.
//!
//! Each page is saved as a picture of its window in `setup-screens/`, in the
//! light and then the dark Windows theme. CI uploads them; they are what the
//! pull request and docs show.
//!
//! It installs into the user profile and changes the Windows theme, so it
//! only runs where `SMOLCAST_SMOKE_DESKTOP=disposable` says the machine is
//! throwaway. Run it with
//! `cargo test --release --target x86_64-pc-windows-msvc --test setup -- --ignored`.

#![cfg(windows)]

mod common;

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

use common::*;

const UNINSTALL_KEY: &str =
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\smolcast";
const RUN_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const SCREENS: &str = "setup-screens";

#[test]
#[ignore = "installs smolcast and drives the desktop; CI runs it with --ignored"]
fn setup_installs_and_uninstalls() {
    common::run(SCREENS, walk_through);
}

fn walk_through() {
    let install_dir = local_app_data().join("Programs").join("smolcast");

    reset(&install_dir);
    // The runner has no GPU: the installed copy needs the software OpenGL
    // that CI put beside the test build (decision 029). Setup keeps other
    // files in the folder it installs to.
    std::fs::create_dir_all(&install_dir).unwrap();
    copy_dlls(build_dir(), &install_dir);

    let setup = Window::launch(Command::new(exe()), "smolcast Setup", SCREENS);
    setup.picture("light-1-welcome");
    // The second row, then back to the first.
    key(VK_DOWN);
    thread::sleep(SETTLE);
    setup.picture("light-1-welcome-portable");
    key(VK_UP);
    thread::sleep(SETTLE);
    setup.next("light-2-license");
    setup.next("light-3-location");
    setup.next("light-4-options");
    key(VK_RETURN); // Install
    let installed = install_dir.join("smolcast.exe");
    wait_until("the Uninstall entry", || {
        reg_value(UNINSTALL_KEY, "UninstallString").is_some()
    });
    thread::sleep(SETTLE);
    setup.picture("light-5-done");

    // Done, with "Open smolcast now" ticked: the installed copy takes over.
    key(VK_RETURN);
    wait_until("setup to exit", || setup.exited());
    let installed_pid = wait_for("the installed smolcast to run", || {
        processes_of(&installed).into_iter().next()
    });
    wait_until("the installed palette to show", || {
        visible_window(installed_pid, "smolcast").is_some()
    });

    let start_menu = app_data()
        .join("Microsoft\\Windows\\Start Menu\\Programs")
        .join("smolcast.lnk");
    assert!(start_menu.exists(), "no Start menu shortcut");
    let uninstall = reg_value(UNINSTALL_KEY, "UninstallString").unwrap();
    assert!(
        uninstall.contains(&*installed.to_string_lossy()) && uninstall.ends_with("--uninstall"),
        "unexpected UninstallString {uninstall}"
    );
    assert_eq!(
        reg_value(UNINSTALL_KEY, "DisplayVersion").as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    // Dismiss the palette with a click away (it stays on top), so the
    // uninstall window can come to the front.
    unsafe { SetCursorPos(4, 4) }.unwrap();
    send(&[
        mouse_input(MOUSEEVENTF_LEFTDOWN),
        mouse_input(MOUSEEVENTF_LEFTUP),
    ]);
    wait_until("the palette to hide", || {
        visible_window(installed_pid, "smolcast").is_none()
    });
    let config = std::fs::read_to_string(app_data().join("smolcast\\config.toml")).unwrap();
    assert!(config.contains("start_at_login = true"), "{config}");
    // The installed copy registers itself at sign-in from its own path.
    wait_until("the sign-in entry", || {
        reg_value(RUN_KEY, "smolcast")
            .is_some_and(|run| run.contains(&*installed.to_string_lossy()))
    });

    // Uninstall as Settings > Apps does: run the UninstallString.
    let uninstaller = Window::launch(
        {
            let mut command = Command::new(&installed);
            command.arg("--uninstall");
            command
        },
        "Uninstall smolcast",
        SCREENS,
    );
    uninstaller.picture("light-6-uninstall");
    key(VK_RETURN);
    wait_until("the Uninstall entry to go", || {
        reg_value(UNINSTALL_KEY, "DisplayName").is_none()
    });
    thread::sleep(SETTLE);
    uninstaller.picture("light-7-uninstalled");
    key(VK_RETURN);
    wait_until("uninstall to exit", || uninstaller.exited());
    assert!(processes_of(&installed).is_empty(), "smolcast still runs");
    assert!(!start_menu.exists(), "the Start menu shortcut stayed");
    assert!(
        reg_value(RUN_KEY, "smolcast").is_none(),
        "the sign-in entry stayed"
    );
    // The exe is deleted once the uninstaller has exited; PowerShell takes a
    // moment to start.
    let deadline = Instant::now() + Duration::from_secs(60);
    while installed.exists() {
        assert!(Instant::now() < deadline, "the installed exe stayed");
        thread::sleep(Duration::from_millis(250));
    }
    // Settings were kept, and the next download offers setup again.
    assert!(app_data().join("smolcast\\config.toml").exists());

    // The same pages in the dark theme, from a fresh first run.
    set_dark_apps(true);
    reset(&install_dir);
    let dark = Window::launch(Command::new(exe()), "smolcast Setup", SCREENS);
    dark.picture("dark-1-welcome");
    dark.next("dark-2-license");
    dark.next("dark-3-location");
    dark.next("dark-4-options");
    // Back, back, back, then Cancel: nothing is installed.
    for _ in 0..4 {
        key(VK_ESCAPE);
        thread::sleep(SETTLE);
    }
    wait_until("setup to close", || dark.exited());
    assert!(!install_dir.join("smolcast.exe").exists());
}

// ---------------------------------------------------------------------------
// The machine

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_smolcast")
}

fn build_dir() -> &'static Path {
    Path::new(exe()).parent().unwrap()
}

fn copy_dlls(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            std::fs::copy(&path, to.join(entry.file_name())).unwrap();
        }
    }
}

/// Start from a first run: no settings or state, nothing installed.
fn reset(install_dir: &Path) {
    let _ = std::fs::remove_dir_all(app_data().join("smolcast"));
    let _ = std::fs::remove_dir_all(local_app_data().join("smolcast"));
    let _ = std::fs::remove_file(install_dir.join("smolcast.exe"));
    let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
    let _ = reg(&["delete", RUN_KEY, "/v", "smolcast", "/f"]);
}

/// A string value from `reg query`, or `None` when it is absent.
fn reg_value(key: &str, name: &str) -> Option<String> {
    let output = Command::new("reg")
        .args(["query", key, "/v", name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix(name)?.trim_start();
        let rest = rest
            .strip_prefix("REG_SZ")
            .or_else(|| rest.strip_prefix("REG_DWORD"))?;
        Some(rest.trim().to_owned())
    })
}

/// Processes whose image is `exe`, through PowerShell's process list.
fn processes_of(exe: &Path) -> Vec<u32> {
    let script = format!(
        "Get-Process | Where-Object {{ $_.Path -eq '{}' }} | ForEach-Object {{ $_.Id }}",
        exe.display().to_string().replace('\'', "''")
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}
