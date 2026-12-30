//! As-you-type snippet expansion via Windows UI Automation (plan §10.6,
//! decision 048).
//!
//! One dedicated MTA worker thread registers a UIA focus-changed handler and
//! attaches text-change / selection-change handlers only to editable,
//! non-password controls inside supported apps (`core::snippet_expand`).
//! Callbacks do no UIA calls: they post lightweight notifications to a channel
//! and return immediately, so the worker sleeps at 0% CPU when nobody is
//! typing and never deadlocks COM.
//!
//! The thread exists only while `snippet_expansion` is enabled and at least
//! one snippet has an expandable keyword.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationEventHandler,
    IUIAutomationEventHandler_Impl, IUIAutomationFocusChangedEventHandler,
    IUIAutomationFocusChangedEventHandler_Impl, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRange, IUIAutomationValuePattern,
    TextPatternRangeEndpoint_Start, TextUnit_Character, TreeScope_Subtree,
    UIA_IsReadOnlyAttributeId, UIA_Text_TextChangedEventId, UIA_Text_TextSelectionChangedEventId,
    UIA_TextPattern2Id, UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_BACK, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{BOOL, Ref, Result as WinResult, implement};

use crate::core::snippet_expand::{
    ExpansionGuard, ExpansionMatch, InsertMode, TriggerTable, is_app_allowed,
};
use crate::win::clipboard::{ClipboardSender, process_path_for_pid};
use crate::win::join_by;
use crate::win::paste::send_ctrl_v;

/// How long to wait for Shift (from typing an uppercase letter or symbol such
/// as `:`) to be released before injecting the replacement.
const SHIFT_RELEASE_DEADLINE: Duration = Duration::from_millis(250);
const SHIFT_POLL_TICK: Duration = Duration::from_millis(5);
/// Timeout for a multi-line clipboard write through the clipboard worker.
const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// Messages processed by the snippet-expansion worker loop.
enum WorkerMsg {
    FocusChanged,
    TextChanged,
    SelectionChanged,
    Update {
        triggers: TriggerTable,
        disabled_apps: Vec<String>,
    },
    Shutdown,
}

/// Handle to the running UI Automation snippet-expansion thread.
pub struct SnippetExpander {
    tx: Sender<WorkerMsg>,
    join: Option<JoinHandle<()>>,
}

impl SnippetExpander {
    /// Start the watcher thread with the initial trigger table and disabled
    /// apps list. Fails cleanly if the thread or COM/UIA cannot initialize.
    pub fn start(
        triggers: TriggerTable,
        disabled_apps: Vec<String>,
        clipboard: ClipboardSender,
    ) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let handler_tx = tx.clone();

        let join = thread::Builder::new()
            .name("smolcast-snippets".into())
            .spawn(move || {
                worker_main(rx, handler_tx, ready_tx, triggers, disabled_apps, clipboard);
            })
            .map_err(|e| format!("spawn snippet expander: {e}"))?;

        ready_rx
            .recv()
            .map_err(|e| format!("snippet expander died before ready: {e}"))??;

        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    /// Push a new trigger table and disabled-apps list to the running worker.
    pub fn update(&self, triggers: TriggerTable, disabled_apps: Vec<String>) {
        let _ = self.tx.send(WorkerMsg::Update {
            triggers,
            disabled_apps,
        });
    }

    /// Stop the worker thread, remove all UIA handlers, and join until
    /// `deadline`.
    pub fn shutdown(mut self, deadline: Instant) {
        self.stop_and_join(Some(deadline));
    }

    fn stop_and_join(&mut self, deadline: Option<Instant>) {
        if let Some(join) = self.join.take() {
            let _ = self.tx.send(WorkerMsg::Shutdown);
            join_by(join, deadline);
        }
    }
}

impl Drop for SnippetExpander {
    fn drop(&mut self) {
        self.stop_and_join(None);
    }
}

// ---- UIA COM event handlers -------------------------------------------------
// Callbacks run on UIA's own MTA thread pool and must stay trivial: post one
// enum variant to the worker channel and return immediately.

#[implement(IUIAutomationFocusChangedEventHandler)]
struct FocusHandler {
    tx: Sender<WorkerMsg>,
}

impl IUIAutomationFocusChangedEventHandler_Impl for FocusHandler_Impl {
    fn HandleFocusChangedEvent(&self, _sender: Ref<'_, IUIAutomationElement>) -> WinResult<()> {
        let _ = self.tx.send(WorkerMsg::FocusChanged);
        Ok(())
    }
}

#[implement(IUIAutomationEventHandler)]
struct TextEventHandler {
    tx: Sender<WorkerMsg>,
    is_selection: bool,
}

impl IUIAutomationEventHandler_Impl for TextEventHandler_Impl {
    fn HandleAutomationEvent(
        &self,
        _sender: Ref<'_, IUIAutomationElement>,
        _event_id: windows::Win32::UI::Accessibility::UIA_EVENT_ID,
    ) -> WinResult<()> {
        let msg = if self.is_selection {
            WorkerMsg::SelectionChanged
        } else {
            WorkerMsg::TextChanged
        };
        let _ = self.tx.send(msg);
        Ok(())
    }
}

// ---- worker thread ----------------------------------------------------------

fn worker_main(
    rx: Receiver<WorkerMsg>,
    handler_tx: Sender<WorkerMsg>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
    triggers: TriggerTable,
    disabled_apps: Vec<String>,
    clipboard: ClipboardSender,
) {
    // UIA event clients must initialize COM as MTA to avoid deadlocks when
    // callbacks arrive on UIA's thread pool.
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        let _ = ready_tx.send(Err(format!("initialize COM: {e}")));
        return;
    }

    // Run in an inner function so every COM interface (`IUIAutomation`,
    // elements, event handlers) is released strictly before `CoUninitialize`.
    run_uia_worker(rx, handler_tx, ready_tx, triggers, disabled_apps, clipboard);
    unsafe { CoUninitialize() };
}

fn run_uia_worker(
    rx: Receiver<WorkerMsg>,
    handler_tx: Sender<WorkerMsg>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
    triggers: TriggerTable,
    disabled_apps: Vec<String>,
    clipboard: ClipboardSender,
) {
    let uia: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
            Ok(uia) => uia,
            Err(e) => {
                let _ = ready_tx.send(Err(format!("create UI Automation: {e}")));
                return;
            }
        };

    let focus_handler: IUIAutomationFocusChangedEventHandler = FocusHandler {
        tx: handler_tx.clone(),
    }
    .into();
    let text_handler: IUIAutomationEventHandler = TextEventHandler {
        tx: handler_tx.clone(),
        is_selection: false,
    }
    .into();
    let selection_handler: IUIAutomationEventHandler = TextEventHandler {
        tx: handler_tx,
        is_selection: true,
    }
    .into();

    if let Err(e) = unsafe { uia.AddFocusChangedEventHandler(None, &focus_handler) } {
        let _ = ready_tx.send(Err(format!("register UIA focus handler: {e}")));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    let mut state = WorkerState::new(
        uia.clone(),
        text_handler,
        selection_handler,
        triggers,
        disabled_apps,
        clipboard,
    );
    // Inspect whatever control is already focused when expansion turns on.
    state.handle_focus_changed();

    while let Ok(first) = rx.recv() {
        let mut focus = false;
        let mut text = false;
        let mut selection = false;
        let mut stop = false;

        let mut ingest = |msg: WorkerMsg| match msg {
            WorkerMsg::FocusChanged => focus = true,
            WorkerMsg::TextChanged => text = true,
            WorkerMsg::SelectionChanged => selection = true,
            WorkerMsg::Update {
                triggers,
                disabled_apps,
            } => {
                state.update_config(triggers, disabled_apps);
                focus = true;
            }
            WorkerMsg::Shutdown => stop = true,
        };
        ingest(first);
        // Coalesce bursts so rapid focus/text events only inspect the latest state.
        for more in rx.try_iter() {
            ingest(more);
        }

        if stop {
            break;
        }
        if focus {
            state.handle_focus_changed();
        } else if text {
            state.handle_text_changed();
        } else if selection {
            state.handle_selection_changed();
        }
    }

    state.detach();
    let _ = unsafe { uia.RemoveAllEventHandlers() };
}

/// Identity of the foreground window at the moment a control is inspected.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowId {
    hwnd: HWND,
    pid: u32,
    tid: u32,
}

fn foreground_window_id() -> Option<WindowId> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (tid != 0 && pid != 0).then_some(WindowId { hwnd, pid, tid })
}

struct WorkerState {
    uia: IUIAutomation,
    text_handler: IUIAutomationEventHandler,
    selection_handler: IUIAutomationEventHandler,
    triggers: TriggerTable,
    disabled_apps: Vec<String>,
    clipboard: ClipboardSender,
    guard: ExpansionGuard,
    attached: Option<IUIAutomationElement>,
    attached_control_id: u64,
    next_control_id: u64,
    own_pid: u32,
}

impl WorkerState {
    fn new(
        uia: IUIAutomation,
        text_handler: IUIAutomationEventHandler,
        selection_handler: IUIAutomationEventHandler,
        triggers: TriggerTable,
        disabled_apps: Vec<String>,
        clipboard: ClipboardSender,
    ) -> Self {
        let window_chars = triggers.context_chars();
        Self {
            uia,
            text_handler,
            selection_handler,
            triggers,
            disabled_apps,
            clipboard,
            guard: ExpansionGuard::new(window_chars),
            attached: None,
            attached_control_id: 0,
            next_control_id: 1,
            own_pid: unsafe { GetCurrentProcessId() },
        }
    }

    fn update_config(&mut self, triggers: TriggerTable, disabled_apps: Vec<String>) {
        self.detach();
        self.guard.reset(triggers.context_chars());
        self.triggers = triggers;
        self.disabled_apps = disabled_apps;
    }

    fn detach(&mut self) {
        if let Some(el) = self.attached.take() {
            let _ = unsafe {
                self.uia.RemoveAutomationEventHandler(
                    UIA_Text_TextChangedEventId,
                    &el,
                    &self.text_handler,
                )
            };
            let _ = unsafe {
                self.uia.RemoveAutomationEventHandler(
                    UIA_Text_TextSelectionChangedEventId,
                    &el,
                    &self.selection_handler,
                )
            };
        }
    }

    /// Check whether the current foreground window belongs to an allowed app
    /// before touching any UI Automation API on it.
    fn allowed_foreground(&self) -> Option<WindowId> {
        let win = foreground_window_id()?;
        if win.pid == self.own_pid {
            return None;
        }
        let path = process_path_for_pid(win.pid)?;
        is_app_allowed(&path, &self.disabled_apps).then_some(win)
    }

    fn handle_focus_changed(&mut self) {
        if self.triggers.is_empty() {
            self.detach();
            return;
        }
        if self.allowed_foreground().is_none() {
            self.detach();
            self.guard.reset(self.triggers.context_chars());
            return;
        }

        let Ok(focused) = (unsafe { self.uia.GetFocusedElement() }) else {
            self.detach();
            return;
        };

        if !is_editable_non_password(&focused) {
            self.detach();
            self.guard.reset(self.triggers.context_chars());
            return;
        }

        let same = self
            .attached
            .as_ref()
            .is_some_and(|prev| elements_equal(&self.uia, prev, &focused));
        if !same {
            self.detach();
            let attached_ok = unsafe {
                self.uia.AddAutomationEventHandler(
                    UIA_Text_TextChangedEventId,
                    &focused,
                    TreeScope_Subtree,
                    None,
                    &self.text_handler,
                )
            }
            .is_ok();
            if !attached_ok {
                return;
            }
            let _ = unsafe {
                self.uia.AddAutomationEventHandler(
                    UIA_Text_TextSelectionChangedEventId,
                    &focused,
                    TreeScope_Subtree,
                    None,
                    &self.selection_handler,
                )
            };
            self.attached_control_id = self.next_control_id;
            self.next_control_id = self.next_control_id.wrapping_add(1).max(1);
            self.attached = Some(focused.clone());
        }

        if let Some(before_caret) = read_text_before_caret(&focused, self.triggers.context_chars())
        {
            self.guard.on_focus(self.attached_control_id, &before_caret);
        }
    }

    fn handle_selection_changed(&mut self) {
        if self.attached.is_none() || self.allowed_foreground().is_none() {
            return;
        }
        let Ok(focused) = (unsafe { self.uia.GetFocusedElement() }) else {
            return;
        };
        if !self
            .attached
            .as_ref()
            .is_some_and(|prev| elements_equal(&self.uia, prev, &focused))
        {
            return;
        }
        if let Some(before_caret) = read_text_before_caret(&focused, self.triggers.context_chars())
        {
            self.guard
                .on_selection_changed(self.attached_control_id, &before_caret);
        }
    }

    fn handle_text_changed(&mut self) {
        if self.triggers.is_empty() {
            return;
        }
        let Some(win) = self.allowed_foreground() else {
            self.detach();
            self.guard.reset(self.triggers.context_chars());
            return;
        };
        // Shortcuts (Ctrl+V, Ctrl+Z, Alt+...) never trigger expansion.
        if shortcut_modifier_down() {
            return;
        }

        let Ok(focused) = (unsafe { self.uia.GetFocusedElement() }) else {
            return;
        };
        if !is_editable_non_password(&focused) {
            return;
        }
        let same = self
            .attached
            .as_ref()
            .is_some_and(|prev| elements_equal(&self.uia, prev, &focused));
        if !same {
            // Focus moved without a preceding FocusChanged delivery; re-attach
            // and seed without expanding.
            self.handle_focus_changed();
            return;
        }

        let Some(before_caret) = read_text_before_caret(&focused, self.triggers.context_chars())
        else {
            return;
        };

        let now = Instant::now();
        let Some(matched) = self.guard.on_text_changed(
            self.attached_control_id,
            &before_caret,
            &self.triggers,
            now,
        ) else {
            return;
        };

        self.perform_expansion(win, &focused, &matched);
    }

    fn perform_expansion(
        &mut self,
        win: WindowId,
        expected_element: &IUIAutomationElement,
        matched: &ExpansionMatch,
    ) {
        // For multi-line or long snippets, write the clipboard BEFORE touching
        // the target control so a clipboard failure leaves the typed keyword
        // intact.
        if matched.mode == InsertMode::PasteClipboard
            && self
                .clipboard
                .set_text_sync(matched.replacement.clone(), CLIPBOARD_WRITE_TIMEOUT)
                .is_err()
        {
            return;
        }

        // Wait briefly for Shift to release (e.g. after typing `:` or uppercase,
        // or if Shift was pressed during the clipboard write); abort if any
        // shortcut modifier is pressed or focus moves.
        if !wait_for_modifiers_release(win) {
            return;
        }

        // Re-verify foreground window, focused element, non-password/editable
        // state, and exact keyword right before swapping.
        let Ok(focused) = (unsafe { self.uia.GetFocusedElement() }) else {
            return;
        };
        if !elements_equal(&self.uia, expected_element, &focused)
            || !is_editable_non_password(&focused)
        {
            return;
        }
        let Some(before_caret) = read_text_before_caret(&focused, self.triggers.context_chars())
        else {
            return;
        };
        if !before_caret.ends_with(&matched.expected_suffix) {
            return;
        }

        // Arm the guard before injecting so our own input events are ignored.
        self.guard.record_expansion(
            self.attached_control_id,
            &before_caret,
            matched,
            Instant::now(),
        );

        // `expected_suffix` is strictly ASCII and we just verified a collapsed
        // caret immediately after it, so `replace_chars` Backspaces delete the
        // exact keyword without relying on flaky async UIA `TextRange::Select`.
        match matched.mode {
            InsertMode::TypeUnicode => {
                let _ = send_backspaces_and_unicode(matched.replace_chars, &matched.replacement);
            }
            InsertMode::PasteClipboard => {
                if !send_backspaces_and_unicode(matched.replace_chars, "") {
                    return;
                }
                let _ = send_ctrl_v();
            }
        }
    }
}

fn elements_equal(uia: &IUIAutomation, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
    unsafe { uia.CompareElements(a, b) }
        .map(BOOL::as_bool)
        .unwrap_or(false)
}

fn is_editable_non_password(el: &IUIAutomationElement) -> bool {
    if unsafe { el.CurrentIsPassword() }
        .map(BOOL::as_bool)
        .unwrap_or(true)
    {
        return false;
    }
    if !unsafe { el.CurrentIsEnabled() }
        .map(BOOL::as_bool)
        .unwrap_or(false)
    {
        return false;
    }
    if let Ok(val) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
        && unsafe { val.CurrentIsReadOnly() }
            .map(BOOL::as_bool)
            .unwrap_or(false)
    {
        return false;
    }
    // Only attach listeners to controls that expose a text pattern, avoiding
    // buttons, tabs, lists, and menus.
    unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) }.is_ok()
        || unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }.is_ok()
}

fn bstr_to_string(b: &windows::core::BSTR) -> String {
    String::from_utf16_lossy(b)
}

/// Read up to `max_chars` immediately before a collapsed, non-read-only caret
/// in `el`. Returns `None` if the control has no active caret, is read-only,
/// or currently has non-empty text selected.
fn read_text_before_caret(el: &IUIAutomationElement, max_chars: usize) -> Option<String> {
    let caret = get_collapsed_caret_range(el)?;
    // Controls without `ValuePattern` (e.g. Chromium/Firefox documents) expose
    // read-only state via `UIA_IsReadOnlyAttributeId` on the text range.
    if let Ok(attr) = unsafe { caret.GetAttributeValue(UIA_IsReadOnlyAttributeId) }
        && bool::try_from(&attr).unwrap_or(false)
    {
        return None;
    }
    let before = unsafe { caret.Clone() }.ok()?;
    let _ = unsafe {
        before.MoveEndpointByUnit(
            TextPatternRangeEndpoint_Start,
            TextUnit_Character,
            -(max_chars as i32),
        )
    };
    // `before` is already bounded to `max_chars` UIA characters; allow ample
    // UTF-16 code units so emojis or CRLF pairs before the keyword never
    // truncate the suffix.
    let utf16_cap = (max_chars.saturating_mul(8)) as i32;
    let text = bstr_to_string(&unsafe { before.GetText(utf16_cap) }.ok()?);
    Some(text)
}

fn get_collapsed_caret_range(el: &IUIAutomationElement) -> Option<IUIAutomationTextRange> {
    let range = if let Ok(tp2) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) }
    {
        let mut is_active = BOOL(0);
        let range = unsafe { tp2.GetCaretRange(&mut is_active) }.ok()?;
        if !is_active.as_bool() {
            return None;
        }
        range
    } else {
        let tp = unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
            .ok()?;
        let selection = unsafe { tp.GetSelection() }.ok()?;
        if unsafe { selection.Length() }.ok()? != 1 {
            return None;
        }
        unsafe { selection.GetElement(0) }.ok()?
    };

    // Only expand at a collapsed caret, never over an active text selection.
    let selected = unsafe { range.GetText(1) }.ok()?;
    if !selected.is_empty() {
        return None;
    }
    Some(range)
}

const SHORTCUT_MODIFIERS: [VIRTUAL_KEY; 6] = [
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LWIN,
    VK_RWIN,
];

const SHIFT_MODIFIERS: [VIRTUAL_KEY; 2] = [VK_LSHIFT, VK_RSHIFT];

fn key_down(vk: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(i32::from(vk.0)) };
    (state as u16) & 0x8000 != 0
}

fn shortcut_modifier_down() -> bool {
    SHORTCUT_MODIFIERS.iter().copied().any(key_down)
}

fn shift_down() -> bool {
    SHIFT_MODIFIERS.iter().copied().any(key_down)
}

fn wait_for_modifiers_release(win: WindowId) -> bool {
    let start = Instant::now();
    loop {
        if foreground_window_id() != Some(win) || shortcut_modifier_down() {
            return false;
        }
        if !shift_down() {
            return true;
        }
        if start.elapsed() > SHIFT_RELEASE_DEADLINE {
            return false;
        }
        thread::sleep(SHIFT_POLL_TICK);
    }
}

/// Inject `backspaces` `VK_BACK` presses followed by `text` as Unicode
/// keystrokes in one `SendInput` batch.
fn send_backspaces_and_unicode(backspaces: usize, text: &str) -> bool {
    let utf16_len = text.encode_utf16().count();
    let mut inputs = Vec::with_capacity((backspaces + utf16_len) * 2);

    for _ in 0..backspaces {
        inputs.push(vk_input(VK_BACK, false));
        inputs.push(vk_input(VK_BACK, true));
    }
    for code_unit in text.encode_utf16() {
        inputs.push(unicode_input(code_unit, false));
        inputs.push(unicode_input(code_unit, true));
    }
    if inputs.is_empty() {
        return true;
    }
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    sent == inputs.len() as u32
}

fn vk_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_input(code_unit: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code_unit,
                dwFlags: if up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
