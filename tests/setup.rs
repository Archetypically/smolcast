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

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    SetCursorPos,
};
use windows::core::BOOL;

const OPT_IN: &str = "SMOLCAST_SMOKE_DESKTOP";
const WAIT: Duration = Duration::from_secs(15);
/// Lets the page's slide-in finish before a key or a picture.
const SETTLE: Duration = Duration::from_millis(700);
const UNINSTALL_KEY: &str =
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\smolcast";
const RUN_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const PERSONALIZE: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
const SCREENS: &str = "setup-screens";

#[test]
#[ignore = "installs smolcast and drives the desktop; CI runs it with --ignored"]
fn setup_installs_and_uninstalls() {
    assert_eq!(
        std::env::var(OPT_IN).as_deref(),
        Ok("disposable"),
        "this test installs smolcast, types on the desktop and changes the Windows theme; \
         set {OPT_IN}=disposable only on a throwaway machine"
    );
    std::fs::create_dir_all(SCREENS).unwrap();
    // A failure keeps a picture of the whole desktop for diagnosis.
    if let Err(panic) = std::panic::catch_unwind(walk_through) {
        desktop_picture();
        set_dark_apps(false);
        set_transparency(true);
        std::panic::resume_unwind(panic);
    }
}

fn walk_through() {
    let install_dir = local_app_data().join("Programs").join("smolcast");

    // The runner's DWM draws Mica as black, which no desktop shows; with
    // Transparency effects off, the window paints the theme's own
    // background, as it does for anyone who turns them off.
    set_transparency(false);
    set_dark_apps(false);
    reset(&install_dir);
    // The runner has no GPU: the installed copy needs the software OpenGL
    // that CI put beside the test build (decision 029). Setup keeps other
    // files in the folder it installs to.
    std::fs::create_dir_all(&install_dir).unwrap();
    copy_dlls(build_dir(), &install_dir);

    let setup = Window::launch(Command::new(exe()), "smolcast Setup");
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
    let dark = Window::launch(Command::new(exe()), "smolcast Setup");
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
    set_dark_apps(false);
    set_transparency(true);
}

// ---------------------------------------------------------------------------
// The machine

fn desktop_picture() {
    let path = std::env::current_dir()
        .unwrap()
        .join(SCREENS)
        .join("failure-desktop.png");
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
         $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
         $i = New-Object System.Drawing.Bitmap $b.Width, $b.Height; \
         [System.Drawing.Graphics]::FromImage($i).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size); \
         $i.Save('{}')",
        path.display()
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status();
}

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

fn app_data() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap())
}

fn local_app_data() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
}

/// Start from a first run: no settings or state, nothing installed.
fn reset(install_dir: &Path) {
    let _ = std::fs::remove_dir_all(app_data().join("smolcast"));
    let _ = std::fs::remove_dir_all(local_app_data().join("smolcast"));
    let _ = std::fs::remove_file(install_dir.join("smolcast.exe"));
    let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
    let _ = reg(&["delete", RUN_KEY, "/v", "smolcast", "/f"]);
}

fn set_dark_apps(dark: bool) {
    set_personalize("AppsUseLightTheme", !dark);
}

/// Settings > Personalization > Colors > Transparency effects.
fn set_transparency(on: bool) {
    set_personalize("EnableTransparency", on);
}

fn set_personalize(name: &str, on: bool) {
    let value = if on { "1" } else { "0" };
    reg(&[
        "add",
        PERSONALIZE,
        "/v",
        name,
        "/t",
        "REG_DWORD",
        "/d",
        value,
        "/f",
    ])
    .unwrap();
}

fn reg(args: &[&str]) -> std::io::Result<ExitStatus> {
    Command::new("reg")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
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

// ---------------------------------------------------------------------------
// The window under test

struct Window {
    child: std::cell::RefCell<Child>,
    hwnd: HWND,
}

impl Window {
    /// Start `command` and wait for its window titled `title`, then bring it
    /// to the front with a click on its footer, which does nothing else.
    fn launch(mut command: Command, title: &str) -> Self {
        let child = command.spawn().unwrap();
        let pid = child.id();
        let hwnd = wait_for(&format!("the \"{title}\" window"), || {
            visible_window(pid, title)
        });
        let window = Self {
            child: std::cell::RefCell::new(child),
            hwnd,
        };
        let rect = window.rect();
        unsafe { SetCursorPos(rect.left + 24, rect.bottom - 20) }.unwrap();
        send(&[
            mouse_input(MOUSEEVENTF_LEFTDOWN),
            mouse_input(MOUSEEVENTF_LEFTUP),
        ]);
        wait_until("the window to take the foreground", || {
            (unsafe { GetForegroundWindow() }) == hwnd
        });
        thread::sleep(SETTLE);
        window
    }

    /// Enter, then a picture of the page it leads to.
    fn next(&self, picture: &str) {
        key(VK_RETURN);
        thread::sleep(SETTLE);
        self.picture(picture);
    }

    fn exited(&self) -> bool {
        self.child.borrow_mut().try_wait().unwrap().is_some()
    }

    /// The window as DWM draws it, without the invisible resize margin.
    fn rect(&self) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
        }
        .unwrap();
        rect
    }

    /// Save the window, with a little of the desktop around its rounded
    /// corners, as `setup-screens/<name>.png`. The pointer is moved off it
    /// first so no hover shows.
    fn picture(&self, name: &str) {
        unsafe { SetCursorPos(0, 0) }.unwrap();
        thread::sleep(Duration::from_millis(250));
        let r = self.rect();
        let margin = 12;
        let path = Path::new(SCREENS).join(format!("{name}.png"));
        let script = format!(
            "Add-Type -AssemblyName System.Drawing; \
             $i = New-Object System.Drawing.Bitmap {w}, {h}; \
             [System.Drawing.Graphics]::FromImage($i).CopyFromScreen({x}, {y}, 0, 0, $i.Size); \
             $i.Save('{path}', [System.Drawing.Imaging.ImageFormat]::Png)",
            x = r.left - margin,
            y = r.top - margin,
            w = r.right - r.left + 2 * margin,
            h = r.bottom - r.top + 2 * margin,
            // A plain absolute path: .NET refuses canonicalize's \\?\ form.
            path = std::env::current_dir().unwrap().join(&path).display(),
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .unwrap();
        assert!(status.success(), "could not save {}", path.display());
        eprintln!("setup: saved {}", path.display());
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let mut child = self.child.borrow_mut();
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The visible top-level window of process `pid` titled `title`.
fn visible_window(pid: u32, title: &str) -> Option<HWND> {
    struct Search {
        pid: u32,
        title: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == search.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let mut buf = [0u16; 256];
            let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
            if String::from_utf16_lossy(&buf[..len.max(0) as usize]) == search.title {
                search.found = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut search = Search {
        pid,
        title: title.to_owned(),
        found: None,
    };
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize)) };
    search.found
}

// ---------------------------------------------------------------------------
// Real input

fn send(inputs: &[INPUT]) {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    assert_eq!(sent as usize, inputs.len(), "SendInput was blocked");
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn key(vk: VIRTUAL_KEY) {
    send(&[key_input(vk, false), key_input(vk, true)]);
}

// ---------------------------------------------------------------------------
// Waiting

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    wait_for(what, || done().then_some(()));
}

fn wait_for<T>(what: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(100));
    }
}
