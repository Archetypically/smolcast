//! Settings walk-through (plan §12.7): the real exe's Settings at the large
//! window and text sizes, driven with real keys like the smoke test
//! (decision 029). It checks that the window stays where a summon puts it
//! as it grows, shrinks and changes width, and that the footer stays on
//! screen while the sections scroll.
//!
//! Clipboard History's row icons are pictured too, after copying text and
//! an image.
//!
//! Each state is saved as a picture in `settings-screens/`, in the light and
//! dark Windows theme, at each screen size the runner's display accepts. It
//! only runs where `SMOLCAST_SMOKE_DESKTOP=disposable` says the machine is
//! throwaway. Run it with
//! `cargo test --release --target x86_64-pc-windows-msvc --test settings -- --ignored`.

#![cfg(windows)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HANDLE, RECT};
use windows::Win32::Graphics::Gdi::{
    CDS_TYPE, ChangeDisplaySettingsW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_PELSHEIGHT,
    DM_PELSWIDTH, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, IsWindowVisible, SM_CXSCREEN, SM_CYSCREEN, SetCursorPos,
};

use common::*;
use smolcast::core::placement::{Rect, palette_origin};
use smolcast::core::tickers::{Quote, QuoteCache};

const SCREENS: &str = "settings-screens";
/// The first scan of the Start menu.
const SCAN: Duration = Duration::from_secs(4);
/// Long enough for a check against GitHub and a symbol lookup.
const NETWORK: Duration = Duration::from_secs(5);

const SETTINGS: &str = "schema_version = 1\n\
     [settings]\n\
     summon_hotkey = \"control+alt+Space\"\n\
     clipboard_capture = false\n\
     clipboard_max_entries = 100\n\
     clipboard_max_item_bytes = 8388608\n\
     clipboard_max_total_bytes = 67108864\n\
     reduce_motion = \"off\"\n\
     check_for_updates = false\n\
     palette_size = \"large\"\n\
     text_size = \"large\"\n\
     tickers = [\"SHOP\", \"NVDA\"]\n";

#[test]
#[ignore = "drives the desktop; CI runs it with --ignored"]
fn settings_scroll_and_stay_centered() {
    common::run(SCREENS, || {
        let original = Screen(screen());
        eprintln!("screen {}x{}", original.0.0, original.0.1);
        for size in [original.0, (1920, 1080), (1280, 720)] {
            if size != original.0 && !set_screen(size) {
                continue;
            }
            let (width, height) = size;
            for (theme, dark) in [("light", false), ("dark", true)] {
                set_dark_apps(dark);
                walk(&format!("{width}x{height}-{theme}"));
            }
        }
        set_screen(original.0);
        for (theme, dark) in [("light", false), ("dark", true)] {
            set_dark_apps(dark);
            clipboard_icons(theme);
        }
    });
}

fn walk(name: &str) {
    reset();
    let palette = launch();
    assert_centered(&palette, "the root view");
    // Lowercase: the matcher is case-sensitive once a capital is typed, and
    // the command is "smolcast settings".
    type_text("smolcast settings");
    thread::sleep(SETTLE);
    key(VK_RETURN);
    thread::sleep(SETTLE);
    assert_centered(&palette, "Settings");
    assert_on_screen(&palette);
    palette.picture(&format!("{name}-1-top"));

    // Click Check for updates: "Checking…", then the answer beside it.
    // Points are where the large sizes put it at 100% scaling, with the
    // form scrolled to the top; they don't change with the screen size.
    palette.click(222, 199);
    thread::sleep(Duration::from_millis(60));
    palette.picture(&format!("{name}-2-checking"));
    thread::sleep(NETWORK);
    palette.picture(&format!("{name}-3-checked"));

    // Add a symbol in the ticker field.
    palette.click(198, 453);
    thread::sleep(Duration::from_millis(200));
    type_text("AAPL");
    key(VK_RETURN);
    thread::sleep(Duration::from_millis(60));
    palette.picture(&format!("{name}-4-ticker-entering"));
    thread::sleep(NETWORK);
    assert_centered(&palette, "Settings with a third ticker");
    palette.picture(&format!("{name}-5-ticker-added"));

    wheel(&palette, -30);
    thread::sleep(SETTLE);
    assert_on_screen(&palette);
    assert_grown(&palette);
    palette.picture(&format!("{name}-6-bottom"));

    // Esc asks once about the unsaved ticker, then leaves; the palette
    // shrinks back to its summon spot.
    key(VK_ESCAPE);
    thread::sleep(SETTLE);
    key(VK_ESCAPE);
    thread::sleep(SETTLE);
    assert_centered(&palette, "the root view after Settings");
}

/// Clipboard History's row icons: a text entry and an image entry.
fn clipboard_icons(theme: &str) {
    reset();
    let config = SETTINGS.replace(
        "clipboard_capture = false\n",
        "clipboard_capture = true\nclipboard_source = \"smolcast\"\nclipboard_persist = false\n",
    );
    std::fs::write(config_file(), config).unwrap();
    let palette = launch();
    let text: Vec<u8> = "Copied text for the clipboard picture"
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    copy(CF_UNICODETEXT.0 as u32, &text);
    copy(CF_DIB.0 as u32, &dib(64, 48));
    type_text("clipboard history");
    thread::sleep(SETTLE);
    key(VK_RETURN);
    thread::sleep(SETTLE);
    palette.picture(&format!("clipboard-{theme}"));
    key(VK_ESCAPE);
    thread::sleep(SETTLE);
}

/// Copy `bytes` in `format` the way any app does; smolcast's listener
/// captures it. The test process owns no window, so focus stays put.
fn copy(format: u32, bytes: &[u8]) {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
        let dst = GlobalLock(memory) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(memory);
        wait_until("the clipboard to open", || OpenClipboard(None).is_ok());
        EmptyClipboard().unwrap();
        SetClipboardData(format, Some(HANDLE(memory.0))).unwrap();
        CloseClipboard().unwrap();
    }
    // The capture is asynchronous and has no visible sign.
    thread::sleep(Duration::from_millis(700));
}

/// A `width`×`height` 32-bit bottom-up DIB in one blue.
fn dib(width: i32, height: i32) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in [40i32, width, height] {
        bytes.extend(field.to_le_bytes());
    }
    bytes.extend(1u16.to_le_bytes()); // planes
    bytes.extend(32u16.to_le_bytes()); // bits per pixel
    bytes.extend([0u8; 24]); // BI_RGB, size, resolution, palette
    for _ in 0..width * height {
        bytes.extend([180, 130, 70, 255]); // BGRA
    }
    bytes
}

/// The window sits where a summon puts a window of its size.
fn assert_centered(palette: &Window, what: &str) {
    let (window, work) = rects(palette);
    let want = palette_origin(work, window.width(), window.height());
    let got = (window.left, window.top);
    assert!(
        (got.0 - want.0).abs() <= 1 && (got.1 - want.1).abs() <= 1,
        "{what}: window at {got:?}, its summon spot is {want:?} (window {window:?}, work area {work:?})"
    );
}

/// Settings at the large sizes is taller than the base 544 points: the
/// window grew to show it, up to 85% of the monitor, rather than staying at
/// the base and scrolling early.
fn assert_grown(palette: &Window) {
    let (window, work) = rects(palette);
    let monitor = screen().1 as i32;
    let cap = monitor * 85 / 100;
    let base = (544.0 * dpi_scale(palette)).round() as i32;
    assert!(
        window.height() > base.min(cap) - 2 && window.height() <= cap + 2,
        "window {window:?} is {} tall; expected more than the base {base} and at most {cap} (work area {work:?})",
        window.height()
    );
}

fn dpi_scale(palette: &Window) -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    (unsafe { GetDpiForWindow(palette.hwnd()) }) as f32 / 96.0
}

/// The whole window, footer included, is inside the work area.
fn assert_on_screen(palette: &Window) {
    let (window, work) = rects(palette);
    assert!(
        window.top >= work.top && window.bottom <= work.bottom,
        "window {window:?} runs out of the work area {work:?}"
    );
}

fn rects(palette: &Window) -> (Rect, Rect) {
    let hwnd = palette.hwnd();
    assert!(
        unsafe { IsWindowVisible(hwnd) }.as_bool(),
        "the palette is hidden"
    );
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.unwrap();
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    assert!(unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool());
    (to_rect(rect), to_rect(info.rcWork))
}

fn to_rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// Turn the mouse wheel over the window by `notches` (negative is down).
fn wheel(palette: &Window, notches: i32) {
    let (window, _) = rects(palette);
    let (x, y) = (
        (window.left + window.right) / 2,
        (window.top + window.bottom) / 2,
    );
    unsafe { SetCursorPos(x, y) }.unwrap();
    for _ in 0..notches.abs() {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    mouseData: (120 * notches.signum()) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    ..Default::default()
                },
            },
        };
        send(&[input]);
        thread::sleep(Duration::from_millis(20));
    }
}

/// Puts the screen back to its starting resolution, even after a failure.
struct Screen((u32, u32));

impl Drop for Screen {
    fn drop(&mut self) {
        set_screen(self.0);
    }
}

fn screen() -> (u32, u32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN) as u32,
            GetSystemMetrics(SM_CYSCREEN) as u32,
        )
    }
}

/// Change the primary display's resolution for this session; false when the
/// display does not offer it.
fn set_screen((width, height): (u32, u32)) -> bool {
    if screen() == (width, height) {
        return true;
    }
    let mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT,
        dmPelsWidth: width,
        dmPelsHeight: height,
        ..Default::default()
    };
    let result = unsafe { ChangeDisplaySettingsW(Some(&mode), CDS_TYPE(0)) };
    let ok = result == DISP_CHANGE_SUCCESSFUL;
    eprintln!(
        "screen {width}x{height}: {}",
        if ok { "set" } else { "not offered" }
    );
    if ok {
        thread::sleep(Duration::from_secs(2));
    }
    ok
}

fn launch() -> Window {
    let palette = Window::launch(
        Command::new(env!("CARGO_BIN_EXE_smolcast")),
        "smolcast",
        SCREENS,
    );
    // Back into the search field.
    palette.click(200, 24);
    thread::sleep(SCAN);
    palette
}

fn reset() {
    let (roaming, local) = (config_file(), tickers_file());
    for file in [&roaming, &local] {
        let dir = file.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(roaming, SETTINGS).unwrap();
    std::fs::write(local, serde_json::to_vec(&quotes()).unwrap()).unwrap();
}

fn config_file() -> PathBuf {
    app_data().join("smolcast").join("config.toml")
}

fn tickers_file() -> PathBuf {
    local_app_data().join("smolcast").join("tickers.json")
}

fn quotes() -> QuoteCache {
    let fetched_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let quote = |symbol: &str, name: &str, price: f64| Quote {
        symbol: symbol.into(),
        name: Some(name.into()),
        currency: "USD".into(),
        price,
        change: Some(1.0),
        change_percent: Some(0.5),
        fetched_ms,
    };
    let mut quotes = BTreeMap::new();
    quotes.insert("SHOP".into(), quote("SHOP", "Shopify Inc.", 151.20));
    quotes.insert("NVDA".into(), quote("NVDA", "NVIDIA Corporation", 148.90));
    QuoteCache { quotes }
}
