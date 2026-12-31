//! What the desktop walk-throughs share (decision 029): the real exe's window
//! driven with real keys, pictures of it, and the machine's theme.

// Each test binary uses a part of this.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    SetCursorPos,
};
use windows::core::BOOL;

const OPT_IN: &str = "SMOLCAST_SMOKE_DESKTOP";
const WAIT: Duration = Duration::from_secs(15);
/// Lets the page's slide-in finish before a key or a picture.
pub const SETTLE: Duration = Duration::from_millis(700);
const PERSONALIZE: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

/// Run `walk_through` on a throwaway desktop, with its pictures in the
/// folder `screens`. A failure keeps a picture of the whole desktop there.
pub fn run(screens: &str, walk_through: fn()) {
    assert_eq!(
        std::env::var(OPT_IN).as_deref(),
        Ok("disposable"),
        "this test resets smolcast's state, types on the desktop and changes the Windows theme; \
         set {OPT_IN}=disposable only on a throwaway machine"
    );
    std::fs::create_dir_all(screens).unwrap();
    // The runner's DWM draws Mica as black, which no desktop shows; with
    // Transparency effects off, the window paints the theme's own
    // background, as it does for anyone who turns them off.
    set_transparency(false);
    set_dark_apps(false);
    let result = std::panic::catch_unwind(walk_through);
    if result.is_err() {
        desktop_picture(screens);
    }
    set_dark_apps(false);
    set_transparency(true);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn desktop_picture(screens: &str) {
    let path = std::env::current_dir()
        .unwrap()
        .join(screens)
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

pub fn app_data() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap())
}

pub fn local_app_data() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
}

pub fn set_dark_apps(dark: bool) {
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

pub fn reg(args: &[&str]) -> std::io::Result<ExitStatus> {
    Command::new("reg")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
}

// ---------------------------------------------------------------------------
// The window under test

pub struct Window {
    child: std::cell::RefCell<Child>,
    hwnd: HWND,
    screens: &'static str,
}

impl Window {
    /// Start `command` and wait for its window titled `title`, then bring it
    /// to the front with a click on its footer, which does nothing else but
    /// take the focus from a text field.
    pub fn launch(mut command: Command, title: &str, screens: &'static str) -> Self {
        let child = command.spawn().unwrap();
        let pid = child.id();
        let hwnd = wait_for(&format!("the \"{title}\" window"), || {
            visible_window(pid, title)
        });
        let window = Self {
            child: std::cell::RefCell::new(child),
            hwnd,
            screens,
        };
        let rect = window.rect();
        window.click(24, rect.bottom - rect.top - 20);
        wait_until("the window to take the foreground", || {
            (unsafe { GetForegroundWindow() }) == hwnd
        });
        thread::sleep(SETTLE);
        window
    }

    /// Click at a point in the window.
    pub fn click(&self, x: i32, y: i32) {
        let rect = self.rect();
        unsafe { SetCursorPos(rect.left + x, rect.top + y) }.unwrap();
        send(&[
            mouse_input(MOUSEEVENTF_LEFTDOWN),
            mouse_input(MOUSEEVENTF_LEFTUP),
        ]);
    }

    /// Enter, then a picture of the page it leads to.
    pub fn next(&self, picture: &str) {
        key(VK_RETURN);
        thread::sleep(SETTLE);
        self.picture(picture);
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn exited(&self) -> bool {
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
    /// corners, as `<name>.png` in its pictures' folder. The pointer is moved off it
    /// first so no hover shows.
    pub fn picture(&self, name: &str) {
        unsafe { SetCursorPos(0, 0) }.unwrap();
        thread::sleep(Duration::from_millis(250));
        let r = self.rect();
        let margin = 12;
        let path = Path::new(self.screens).join(format!("{name}.png"));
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
        eprintln!("saved {}", path.display());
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
pub fn visible_window(pid: u32, title: &str) -> Option<HWND> {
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

pub fn send(inputs: &[INPUT]) {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    assert_eq!(sent as usize, inputs.len(), "SendInput was blocked");
}

pub fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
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

pub fn mouse_input(flags: MOUSE_EVENT_FLAGS) -> INPUT {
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

pub fn key(vk: VIRTUAL_KEY) {
    send(&[key_input(vk, false), key_input(vk, true)]);
}

/// Press `vk` while `held` is down, for long enough that the app sees both.
pub fn chord(held: VIRTUAL_KEY, vk: VIRTUAL_KEY) {
    send(&[key_input(held, false), key_input(vk, false)]);
    thread::sleep(Duration::from_millis(80));
    send(&[key_input(vk, true), key_input(held, true)]);
}

pub fn type_text(text: &str) {
    for unit in text.encode_utf16() {
        send(&[KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|up| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | up,
                    ..Default::default()
                },
            },
        }));
        thread::sleep(Duration::from_millis(15));
    }
}

// ---------------------------------------------------------------------------
// Waiting

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    wait_for(what, || done().then_some(()));
}

pub fn wait_for<T>(what: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(100));
    }
}
