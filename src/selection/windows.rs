use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{
    ERROR_SUCCESS, GetLastError, HWND, LPARAM, LRESULT, POINT, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    SetLastError, WPARAM,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EnumClipboardFormats, GetClipboardSequenceNumber,
    OpenClipboard,
};
use windows::Win32::System::Ole::{CF_LOCALE, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONUP, WM_QUIT, WM_RBUTTONUP, WindowFromPoint,
};

use super::{
    AutoSelectionGate, CaptureGeneration, MAX_SELECTION_CHARS, SelectionBlockReason,
    SelectionCapture, SelectionDedup, SelectionEvent, SelectionListener, sanitize_selection_text,
};

#[derive(Clone, Copy)]
enum TriggerKind {
    Selection { generation: u64 },
    OutsideClick,
}

#[derive(Clone, Copy)]
struct TriggerEvent {
    pos: (i32, i32),
    kind: TriggerKind,
}

static HOOK_DOWN_X: AtomicI32 = AtomicI32::new(0);
static HOOK_DOWN_Y: AtomicI32 = AtomicI32::new(0);
static HOOK_LAST_UP_X: AtomicI32 = AtomicI32::new(0);
static HOOK_LAST_UP_Y: AtomicI32 = AtomicI32::new(0);
static HOOK_LAST_UP_MS: AtomicU32 = AtomicU32::new(0);
static HOOK_DBL_CLICK_MS: AtomicU32 = AtomicU32::new(500);
static GLOBAL_CAPTURE_GEN: CaptureGeneration = CaptureGeneration::new();
static HOOK_TRIGGER_TX: Mutex<Option<mpsc::SyncSender<TriggerEvent>>> = Mutex::new(None);

pub(crate) fn invalidate_auto_selection_captures() {
    GLOBAL_CAPTURE_GEN.advance();
}

fn should_emit_auto_selection(
    capture_gen: &CaptureGeneration,
    expected_gen: u64,
    gate: &AutoSelectionGate,
    now: Instant,
) -> bool {
    capture_gen.is_current(expected_gen) && gate.should_capture_auto_selection(now)
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn is_own_process_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid == std::process::id()
}

fn window_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn is_desktop_or_taskbar(hwnd: HWND) -> bool {
    matches!(
        window_class_name(hwnd).as_str(),
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW"
    )
}

fn is_taskbar_or_tray_window(hwnd: HWND) -> bool {
    let is_tray_class = |h: HWND| {
        matches!(
            window_class_name(h).as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlWindow"
                | "TrayNotifyWnd"
        )
    };
    if is_tray_class(hwnd) {
        return true;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    !root.0.is_null() && is_tray_class(root)
}

fn is_console_window(hwnd: HWND) -> bool {
    matches!(
        window_class_name(hwnd).as_str(),
        "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "mintty"
    )
}

fn read_uia_selection() -> Option<SelectionCapture> {
    // Use MTA for UIA calls on non-pumping worker threads so COM never stalls waiting on an STA loop.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _guard = if hr == S_OK || hr == S_FALSE {
        ComGuard(true)
    } else if hr == RPC_E_CHANGED_MODE {
        ComGuard(false)
    } else {
        return None;
    };

    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let element = unsafe { automation.GetFocusedElement() }.ok()?;
    if unsafe { element.CurrentProcessId() }.ok() == Some(std::process::id() as i32) {
        return None;
    }

    let pattern: IUIAutomationTextPattern =
        unsafe { element.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
    let ranges = unsafe { pattern.GetSelection() }.ok()?;
    let len = unsafe { ranges.Length() }.ok()?;
    if len <= 0 {
        return None;
    }

    let limit = (MAX_SELECTION_CHARS as i32) + 1;
    let mut parts = Vec::new();
    let mut total_chars = 0usize;
    for idx in 0..len {
        if let Ok(range) = unsafe { ranges.GetElement(idx) } {
            if let Ok(bstr) = unsafe { range.GetText(limit) } {
                let text = bstr.to_string();
                total_chars = total_chars.saturating_add(text.chars().count());
                if total_chars > MAX_SELECTION_CHARS {
                    return Some(SelectionCapture::TooLong);
                }
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            }
        }
    }

    if parts.is_empty() {
        None
    } else {
        let joined = parts.join("\n");
        if joined.chars().count() > MAX_SELECTION_CHARS {
            Some(SelectionCapture::TooLong)
        } else {
            Some(SelectionCapture::Selected(joined))
        }
    }
}

static CLIPBOARD_FALLBACK_LOCK: Mutex<()> = Mutex::new(());

const HOTKEY_MODIFIER_RELEASE_TIMEOUT: Duration = Duration::from_millis(700);
const CLIPBOARD_COPY_WAIT_TIMEOUT: Duration = Duration::from_millis(380);
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(12);
const CLIPBOARD_RETRY_ATTEMPTS: usize = 5;
const CLIPBOARD_RETRY_BACKOFF: Duration = Duration::from_millis(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardFormatPolicy {
    Empty,
    PlainTextOnly,
    ContainsNonPlainText,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreviousClipboard {
    Empty,
    PlainText(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RestoreAction {
    RestoreText(String),
    Clear,
    SkipConcurrentChange,
}

fn is_plain_text_clipboard_format(format: u32) -> bool {
    format == CF_UNICODETEXT.0 as u32
        || format == CF_TEXT.0 as u32
        || format == CF_OEMTEXT.0 as u32
        || format == CF_LOCALE.0 as u32
}

/// Exact clipboard format-set inspection policy: allow simulated Ctrl+C fallback
/// ONLY when the clipboard is truly empty OR every present format belongs to the
/// plain-text family (`CF_UNICODETEXT`, `CF_TEXT`, `CF_OEMTEXT`, `CF_LOCALE`).
fn classify_clipboard_formats(formats: &[u32]) -> ClipboardFormatPolicy {
    if formats.is_empty() {
        return ClipboardFormatPolicy::Empty;
    }
    if formats
        .iter()
        .copied()
        .all(is_plain_text_clipboard_format)
    {
        ClipboardFormatPolicy::PlainTextOnly
    } else {
        ClipboardFormatPolicy::ContainsNonPlainText
    }
}

/// Decide whether restoring the previous clipboard snapshot is still safe.
/// If the sequence number changed after our copy settled, a concurrent copy
/// happened and we MUST skip restoration so user content is never clobbered.
fn plan_clipboard_restore(
    previous: PreviousClipboard,
    seq_after_copy: u32,
    seq_before_restore: u32,
) -> RestoreAction {
    if seq_before_restore != seq_after_copy {
        return RestoreAction::SkipConcurrentChange;
    }
    match previous {
        PreviousClipboard::PlainText(text) => RestoreAction::RestoreText(text),
        PreviousClipboard::Empty => RestoreAction::Clear,
    }
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard_with_retry(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<ClipboardGuard, SelectionCapture> {
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        if is_cancelled() {
            return Err(SelectionCapture::Blocked(SelectionBlockReason::Cancelled));
        }
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            std::thread::sleep(CLIPBOARD_RETRY_BACKOFF);
        }
    }
    Err(SelectionCapture::Failed(
        "剪贴板正被其他程序占用，已取消自动取词，请重试".into(),
    ))
}

fn inspect_clipboard_policy(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(ClipboardFormatPolicy, u32), SelectionCapture> {
    let _guard = open_clipboard_with_retry(is_cancelled)?;
    let seq = unsafe { GetClipboardSequenceNumber() };
    let count = unsafe { CountClipboardFormats() };
    if count == 0 {
        return Ok((ClipboardFormatPolicy::Empty, seq));
    }

    let mut formats = Vec::with_capacity(count.max(0) as usize);
    let mut fmt = 0u32;
    loop {
        unsafe { SetLastError(ERROR_SUCCESS) };
        fmt = unsafe { EnumClipboardFormats(fmt) };
        if fmt == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_SUCCESS {
                return Err(SelectionCapture::Failed(
                    "读取剪贴板格式失败，已取消自动取词以避免覆盖".into(),
                ));
            }
            break;
        }
        formats.push(fmt);
    }

    let policy = classify_clipboard_formats(&formats);
    if policy == ClipboardFormatPolicy::ContainsNonPlainText {
        return Err(SelectionCapture::Blocked(
            SelectionBlockReason::ClipboardNonPlainText,
        ));
    }
    Ok((policy, seq))
}

fn read_clipboard_text_with_retry(
    clipboard: &mut arboard::Clipboard,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(String, u32, u32), arboard::Error> {
    let mut last_err = arboard::Error::Unknown {
        description: "clipboard read did not run".into(),
    };
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        let seq_before = unsafe { GetClipboardSequenceNumber() };
        match clipboard.get_text() {
            Ok(text) => {
                let seq_after = unsafe { GetClipboardSequenceNumber() };
                return Ok((text, seq_before, seq_after));
            }
            Err(err) => {
                last_err = err;
                if attempt + 1 >= CLIPBOARD_RETRY_ATTEMPTS || is_cancelled() {
                    break;
                }
                std::thread::sleep(CLIPBOARD_RETRY_BACKOFF);
            }
        }
    }
    Err(last_err)
}

fn apply_clipboard_restore(
    clipboard: &mut arboard::Clipboard,
    previous: PreviousClipboard,
    seq_after_copy: u32,
) {
    let seq_before_restore = unsafe { GetClipboardSequenceNumber() };
    match plan_clipboard_restore(previous, seq_after_copy, seq_before_restore) {
        RestoreAction::RestoreText(prev) => {
            let _ = clipboard.set_text(prev);
        }
        RestoreAction::Clear => {
            let _ = clipboard.clear();
        }
        RestoreAction::SkipConcurrentChange => {}
    }
}

fn key_is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

fn any_modifier_down() -> bool {
    const MODIFIERS: [VIRTUAL_KEY; 11] = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ];
    MODIFIERS.into_iter().any(key_is_down)
}

fn send_ctrl_c() -> bool {
    let key_event = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key_event(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key_event(VK_C, KEYBD_EVENT_FLAGS(0)),
        key_event(VK_C, KEYEVENTF_KEYUP),
        key_event(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

fn read_via_clipboard_fallback(
    wait_for_modifiers: bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionCapture {
    if is_cancelled() {
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }

    let initial_fg = unsafe { GetForegroundWindow() };
    if initial_fg.0.is_null()
        || is_own_process_window(initial_fg)
        || is_desktop_or_taskbar(initial_fg)
    {
        return SelectionCapture::Empty;
    }
    if is_console_window(initial_fg) {
        return SelectionCapture::Blocked(SelectionBlockReason::ConsoleWindow);
    }

    if wait_for_modifiers {
        let deadline = Instant::now() + HOTKEY_MODIFIER_RELEASE_TIMEOUT;
        while any_modifier_down() {
            if is_cancelled() {
                return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
            }
            if unsafe { GetForegroundWindow() } != initial_fg {
                return SelectionCapture::Blocked(SelectionBlockReason::FocusChanged);
            }
            if Instant::now() >= deadline {
                return SelectionCapture::TimedOut;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    } else if any_modifier_down() {
        return SelectionCapture::Blocked(SelectionBlockReason::ModifiersHeld);
    }

    // Serialize all in-process simulated Ctrl+C transactions across hotkey,
    // mouse selection monitor, and CLI pre-capture threads.
    let _tx_guard = CLIPBOARD_FALLBACK_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if is_cancelled() {
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }
    if unsafe { GetForegroundWindow() } != initial_fg {
        return SelectionCapture::Blocked(SelectionBlockReason::FocusChanged);
    }
    if any_modifier_down() {
        return SelectionCapture::Blocked(SelectionBlockReason::ModifiersHeld);
    }

    let (policy, seq_inspect) = match inspect_clipboard_policy(is_cancelled) {
        Ok(res) => res,
        Err(capture) => return capture,
    };

    let mut clipboard = match arboard::Clipboard::new() {
        Ok(cb) => cb,
        Err(_) => {
            return SelectionCapture::Failed("初始化剪贴板访问失败，已取消自动取词".into());
        }
    };

    let previous = match policy {
        ClipboardFormatPolicy::Empty => PreviousClipboard::Empty,
        ClipboardFormatPolicy::PlainTextOnly => {
            match read_clipboard_text_with_retry(&mut clipboard, is_cancelled) {
                Ok((prev_text, seq_read_before, seq_read_after)) => {
                    if seq_read_before != seq_inspect || seq_read_after != seq_inspect {
                        return SelectionCapture::Failed(
                            "剪贴板在取词前发生变动，已安全取消自动取词".into(),
                        );
                    }
                    PreviousClipboard::PlainText(prev_text)
                }
                Err(_) => {
                    // Never treat a clipboard read failure as empty (which would call clear()).
                    return SelectionCapture::Failed(
                        "读取原剪贴板内容失败，已取消自动取词以避免覆盖".into(),
                    );
                }
            }
        }
        ClipboardFormatPolicy::ContainsNonPlainText => {
            return SelectionCapture::Blocked(SelectionBlockReason::ClipboardNonPlainText);
        }
    };

    if is_cancelled() {
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }
    if unsafe { GetForegroundWindow() } != initial_fg {
        return SelectionCapture::Blocked(SelectionBlockReason::FocusChanged);
    }
    if any_modifier_down() {
        return SelectionCapture::Blocked(SelectionBlockReason::ModifiersHeld);
    }
    let seq_before = unsafe { GetClipboardSequenceNumber() };
    if seq_before != seq_inspect {
        return SelectionCapture::Failed("剪贴板在取词前发生变动，已安全取消自动取词".into());
    }

    if !send_ctrl_c() {
        return SelectionCapture::Blocked(SelectionBlockReason::InjectDenied);
    }

    let deadline = Instant::now() + CLIPBOARD_COPY_WAIT_TIMEOUT;
    let mut changed_seq: Option<u32> = None;
    let mut cancelled_during_wait = false;
    while Instant::now() < deadline {
        let current_seq = unsafe { GetClipboardSequenceNumber() };
        if current_seq != seq_before {
            changed_seq = Some(current_seq);
            break;
        }
        if is_cancelled() {
            let final_seq = unsafe { GetClipboardSequenceNumber() };
            if final_seq != seq_before {
                changed_seq = Some(final_seq);
                cancelled_during_wait = true;
                break;
            }
            return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
        }
        std::thread::sleep(CLIPBOARD_POLL_INTERVAL);
    }

    let Some(observed_seq) = changed_seq else {
        return SelectionCapture::Empty;
    };

    if cancelled_during_wait {
        apply_clipboard_restore(&mut clipboard, previous, observed_seq);
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }

    let read_result = read_clipboard_text_with_retry(&mut clipboard, is_cancelled);
    match read_result {
        Ok((copied, seq_read_before, seq_read_after)) => {
            if seq_read_before == seq_read_after {
                apply_clipboard_restore(&mut clipboard, previous, seq_read_after);
            }
            if is_cancelled() {
                SelectionCapture::Blocked(SelectionBlockReason::Cancelled)
            } else if copied.chars().count() > MAX_SELECTION_CHARS {
                SelectionCapture::TooLong
            } else if copied.trim().is_empty() {
                SelectionCapture::Empty
            } else {
                SelectionCapture::Selected(copied)
            }
        }
        Err(_) => {
            apply_clipboard_restore(&mut clipboard, previous, observed_seq);
            if is_cancelled() {
                SelectionCapture::Blocked(SelectionBlockReason::Cancelled)
            } else {
                SelectionCapture::Failed("读取剪贴板选区失败，请重试或手动复制后翻译".into())
            }
        }
    }
}

/// 读取当前选区文本：优先使用 UI Automation，必要时通过受保护的 Ctrl+C 回退。
pub fn get_current_selection() -> SelectionCapture {
    get_current_selection_with_cancel(&|| false)
}

/// 带取消回调的当前选区读取（供全局热键工作线程及时中断过期请求）。
pub fn get_current_selection_with_cancel(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionCapture {
    if is_cancelled() {
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }
    match read_uia_selection() {
        Some(SelectionCapture::Selected(text)) => {
            if is_cancelled() {
                return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
            }
            return SelectionCapture::Selected(text);
        }
        Some(capture) => return capture,
        None => {}
    }
    read_via_clipboard_fallback(true, is_cancelled)
}

unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode >= 0 && lparam.0 != 0 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if (info.flags & LLMHF_INJECTED) == 0 {
            let msg = wparam.0 as u32;
            if msg == WM_LBUTTONDOWN {
                HOOK_DOWN_X.store(info.pt.x, Ordering::Relaxed);
                HOOK_DOWN_Y.store(info.pt.y, Ordering::Relaxed);
                GLOBAL_CAPTURE_GEN.advance();
            } else if msg == WM_LBUTTONUP {
                let up_x = info.pt.x;
                let up_y = info.pt.y;
                let down_x = HOOK_DOWN_X.load(Ordering::Relaxed);
                let down_y = HOOK_DOWN_Y.load(Ordering::Relaxed);
                let is_drag = (up_x - down_x).abs() >= 6 || (up_y - down_y).abs() >= 6;

                let last_up_x = HOOK_LAST_UP_X.swap(up_x, Ordering::Relaxed);
                let last_up_y = HOOK_LAST_UP_Y.swap(up_y, Ordering::Relaxed);
                let last_up_ms = HOOK_LAST_UP_MS.swap(info.time, Ordering::Relaxed);
                let dbl_ms = HOOK_DBL_CLICK_MS.load(Ordering::Relaxed);
                let is_double_click = !is_drag
                    && last_up_ms != 0
                    && info.time.saturating_sub(last_up_ms) <= dbl_ms
                    && (up_x - last_up_x).abs() <= 6
                    && (up_y - last_up_y).abs() <= 6;

                let shift_held = key_is_down(VK_SHIFT)
                    || key_is_down(VK_LSHIFT)
                    || key_is_down(VK_RSHIFT);
                let kind = if is_drag || is_double_click || shift_held {
                    let generation = GLOBAL_CAPTURE_GEN.advance();
                    TriggerKind::Selection { generation }
                } else {
                    GLOBAL_CAPTURE_GEN.advance();
                    TriggerKind::OutsideClick
                };
                if let Ok(guard) = HOOK_TRIGGER_TX.try_lock() {
                    if let Some(tx) = guard.as_ref() {
                        let _ = tx.try_send(TriggerEvent {
                            pos: (up_x, up_y),
                            kind,
                        });
                    }
                }
            } else if msg == WM_RBUTTONUP || msg == WM_MBUTTONUP {
                GLOBAL_CAPTURE_GEN.advance();
                if let Ok(guard) = HOOK_TRIGGER_TX.try_lock() {
                    if let Some(tx) = guard.as_ref() {
                        let _ = tx.try_send(TriggerEvent {
                            pos: (info.pt.x, info.pt.y),
                            kind: TriggerKind::OutsideClick,
                        });
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

pub struct WindowsSelectionListener {
    debounce_ms: u64,
    min_length: usize,
    max_length: usize,
    auto_selection_gate: Arc<AutoSelectionGate>,
    is_running: Arc<AtomicBool>,
    hook_thread_id: Arc<AtomicU32>,
}

impl WindowsSelectionListener {
    pub fn new(
        debounce_ms: u64,
        min_length: usize,
        max_length: usize,
        auto_selection_gate: Arc<AutoSelectionGate>,
    ) -> Self {
        Self {
            debounce_ms,
            min_length,
            max_length,
            auto_selection_gate,
            is_running: Arc::new(AtomicBool::new(false)),
            hook_thread_id: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl SelectionListener for WindowsSelectionListener {
    fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    fn stop(&self) {
        self.is_running.store(false, Ordering::SeqCst);
        let tid = self.hook_thread_id.swap(0, Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut guard) = HOOK_TRIGGER_TX.lock() {
            *guard = None;
        }
    }

    fn start(
        &self,
        tx: UnboundedSender<SelectionEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.is_running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let dbl_ms = unsafe { GetDoubleClickTime() };
        if dbl_ms > 0 {
            HOOK_DBL_CLICK_MS.store(dbl_ms, Ordering::Relaxed);
        }

        let (trigger_tx, trigger_rx) = mpsc::sync_channel::<TriggerEvent>(16);
        if let Ok(mut guard) = HOOK_TRIGGER_TX.lock() {
            *guard = Some(trigger_tx);
        }

        let is_running_worker = Arc::clone(&self.is_running);
        let auto_selection_gate = Arc::clone(&self.auto_selection_gate);
        let debounce_ms = self.debounce_ms;
        let min_length = self.min_length;
        let max_length = self.max_length;

        std::thread::Builder::new()
            .name("yanxi-win-selection-worker".into())
            .spawn(move || {
                let mut dedup = SelectionDedup::default();
                while let Ok(mut latest) = trigger_rx.recv() {
                    if !is_running_worker.load(Ordering::SeqCst) {
                        break;
                    }
                    let mut latest_gen = match latest.kind {
                        TriggerKind::OutsideClick => {
                            let at_point = unsafe {
                                WindowFromPoint(POINT {
                                    x: latest.pos.0,
                                    y: latest.pos.1,
                                })
                            };
                            if !is_taskbar_or_tray_window(at_point) {
                                let _ = tx.send(SelectionEvent::OutsideClick { pos: latest.pos });
                            }
                            continue;
                        }
                        TriggerKind::Selection { generation } => generation,
                    };

                    // Gate auto-selection BEFORE debounce, UIA, or simulated Ctrl+C so
                    // Manual mode and hidden Companion mode never inject keys or query UIA.
                    if !should_emit_auto_selection(
                        &GLOBAL_CAPTURE_GEN,
                        latest_gen,
                        &auto_selection_gate,
                        Instant::now(),
                    ) {
                        continue;
                    }

                    if debounce_ms > 0 {
                        std::thread::sleep(Duration::from_millis(debounce_ms));
                        while let Ok(newer) = trigger_rx.try_recv() {
                            match newer.kind {
                                TriggerKind::OutsideClick => {
                                    let at_point = unsafe {
                                        WindowFromPoint(POINT {
                                            x: newer.pos.0,
                                            y: newer.pos.1,
                                        })
                                    };
                                    if !is_taskbar_or_tray_window(at_point) {
                                        let _ = tx.send(SelectionEvent::OutsideClick {
                                            pos: newer.pos,
                                        });
                                    }
                                }
                                TriggerKind::Selection { generation } => {
                                    latest = newer;
                                    latest_gen = generation;
                                }
                            }
                        }
                    }
                    if !is_running_worker.load(Ordering::SeqCst) {
                        break;
                    }
                    if !should_emit_auto_selection(
                        &GLOBAL_CAPTURE_GEN,
                        latest_gen,
                        &auto_selection_gate,
                        Instant::now(),
                    ) {
                        continue;
                    }

                    let at_point = unsafe {
                        WindowFromPoint(POINT {
                            x: latest.pos.0,
                            y: latest.pos.1,
                        })
                    };
                    let fg = unsafe { GetForegroundWindow() };
                    if is_own_process_window(at_point)
                        || is_own_process_window(fg)
                        || is_desktop_or_taskbar(at_point)
                    {
                        continue;
                    }

                    let text = match read_uia_selection() {
                        Some(SelectionCapture::Selected(raw)) => Some(raw),
                        Some(_) => None,
                        None => {
                            if !should_emit_auto_selection(
                                &GLOBAL_CAPTURE_GEN,
                                latest_gen,
                                &auto_selection_gate,
                                Instant::now(),
                            ) {
                                continue;
                            }
                            let is_cancelled = || !GLOBAL_CAPTURE_GEN.is_current(latest_gen);
                            read_via_clipboard_fallback(false, &is_cancelled).into_selected()
                        }
                    };
                    if !should_emit_auto_selection(
                        &GLOBAL_CAPTURE_GEN,
                        latest_gen,
                        &auto_selection_gate,
                        Instant::now(),
                    ) {
                        continue;
                    }
                    if let Some(raw) = text {
                        if let Some(clean) = sanitize_selection_text(&raw, min_length, max_length) {
                            if dedup.accept(&clean, Instant::now()) {
                                let _ = tx.send(SelectionEvent::Selected {
                                    text: clean,
                                    pos: latest.pos,
                                });
                            }
                        }
                    }
                }
            })?;

        let is_running_hook = Arc::clone(&self.is_running);
        let hook_tid = Arc::clone(&self.hook_thread_id);
        std::thread::Builder::new()
            .name("yanxi-win-mouse-hook".into())
            .spawn(move || {
                let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
                hook_tid.store(tid, Ordering::SeqCst);

                let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) } {
                    Ok(h) => h,
                    Err(e) => {
                        eprintln!("[Yanxi Windows] 安装鼠标划词钩子失败: {e}");
                        is_running_hook.store(false, Ordering::SeqCst);
                        hook_tid.store(0, Ordering::SeqCst);
                        return;
                    }
                };

                let mut msg = MSG::default();
                while is_running_hook.load(Ordering::SeqCst) {
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                }

                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                hook_tid.store(0, Ordering::SeqCst);
                is_running_hook.store(false, Ordering::SeqCst);
            })
            .inspect_err(|_| {
                self.stop();
            })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP};

    #[test]
    fn clipboard_format_policy_allows_only_empty_or_plain_text_family() {
        assert_eq!(classify_clipboard_formats(&[]), ClipboardFormatPolicy::Empty);
        assert_eq!(
            classify_clipboard_formats(&[CF_UNICODETEXT.0 as u32]),
            ClipboardFormatPolicy::PlainTextOnly
        );
        assert_eq!(
            classify_clipboard_formats(&[
                CF_UNICODETEXT.0 as u32,
                CF_LOCALE.0 as u32,
                CF_TEXT.0 as u32,
                CF_OEMTEXT.0 as u32,
            ]),
            ClipboardFormatPolicy::PlainTextOnly
        );
    }

    #[test]
    fn clipboard_format_policy_blocks_rich_text_images_files_and_custom_formats() {
        // Rich text / HTML registered formats sit in the 0xC000..=0xFFFF range.
        let html_format = 0xC0A5u32;
        let rtf_format = 0xC0B2u32;
        assert_eq!(
            classify_clipboard_formats(&[CF_UNICODETEXT.0 as u32, html_format]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        assert_eq!(
            classify_clipboard_formats(&[CF_UNICODETEXT.0 as u32, rtf_format]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        assert_eq!(
            classify_clipboard_formats(&[CF_BITMAP.0 as u32]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        assert_eq!(
            classify_clipboard_formats(&[CF_UNICODETEXT.0 as u32, CF_DIB.0 as u32]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        assert_eq!(
            classify_clipboard_formats(&[CF_DIBV5.0 as u32]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        assert_eq!(
            classify_clipboard_formats(&[CF_HDROP.0 as u32]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
        // Unknown / app-private format alongside plain text must still abort.
        assert_eq!(
            classify_clipboard_formats(&[CF_UNICODETEXT.0 as u32, 0x0400]),
            ClipboardFormatPolicy::ContainsNonPlainText
        );
    }

    #[test]
    fn clipboard_restore_skips_when_sequence_changed_concurrently() {
        assert_eq!(
            plan_clipboard_restore(PreviousClipboard::PlainText("old".into()), 42, 42),
            RestoreAction::RestoreText("old".into())
        );
        assert_eq!(
            plan_clipboard_restore(PreviousClipboard::Empty, 42, 42),
            RestoreAction::Clear
        );
        assert_eq!(
            plan_clipboard_restore(PreviousClipboard::PlainText("old".into()), 42, 43),
            RestoreAction::SkipConcurrentChange
        );
        assert_eq!(
            plan_clipboard_restore(PreviousClipboard::Empty, 42, 43),
            RestoreAction::SkipConcurrentChange
        );
    }

    #[test]
    fn stale_capture_or_disallowed_mode_discards_auto_selection_emission() {
        use crate::config::SelectionMode;

        let capture_gen = CaptureGeneration::new();
        let gate = AutoSelectionGate::new(SelectionMode::Automatic, false, false);
        let now = Instant::now();

        let g1 = capture_gen.advance();
        assert!(should_emit_auto_selection(&capture_gen, g1, &gate, now));

        // Outside click / new selection / hotkey advances generation -> g1 discarded.
        let g2 = capture_gen.advance();
        assert!(!should_emit_auto_selection(&capture_gen, g1, &gate, now));
        assert!(should_emit_auto_selection(&capture_gen, g2, &gate, now));

        // Switching to Manual or hidden Companion blocks emission even for current gen.
        gate.set_mode(SelectionMode::Manual);
        assert!(!should_emit_auto_selection(&capture_gen, g2, &gate, now));
        gate.set_mode(SelectionMode::Companion);
        assert!(!should_emit_auto_selection(&capture_gen, g2, &gate, now));
        gate.set_visible(true);
        assert!(should_emit_auto_selection(&capture_gen, g2, &gate, now));
    }
}
