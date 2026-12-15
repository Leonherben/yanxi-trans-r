#[cfg(target_os = "linux")]
pub mod linux_x11;
#[cfg(target_os = "linux")]
pub use linux_x11::LinuxX11SelectionListener;
#[cfg(target_os = "linux")]
pub mod wayland;
pub mod hotkey;
pub use hotkey::start_global_hotkey_listener;

#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows::WindowsSelectionListener;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::config::SelectionMode;

const REPEAT_WINDOW: Duration = Duration::from_millis(500);
const RECENT_DISMISS_GRACE_MS: u64 = 700;

/// Monotonic generation counter used to invalidate in-flight auto-selection
/// captures whenever mouse-down, outside-click, new selection, or hotkey occurs.
#[derive(Debug, Default)]
pub struct CaptureGeneration(AtomicU64);

impl CaptureGeneration {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub fn advance(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    pub fn is_current(&self, expected: u64) -> bool {
        self.0.load(Ordering::Acquire) == expected
    }
}

/// Invalidate any in-flight mouse auto-selection capture (called on explicit
/// hotkey triggers so stale captures cannot race with hotkey actions).
pub fn invalidate_auto_selection_captures() {
    #[cfg(windows)]
    windows::invalidate_auto_selection_captures();
}

/// Lock-free gate queried by selection listeners BEFORE running UIA or
/// simulated Ctrl+C fallback. Outside-click detection stays independent.
#[derive(Debug)]
pub struct AutoSelectionGate {
    mode: AtomicU8,
    visible: AtomicBool,
    pinned: AtomicBool,
    recent_dismiss_until_ms: AtomicU64,
    epoch: Instant,
}

impl AutoSelectionGate {
    pub fn new(mode: SelectionMode, visible: bool, pinned: bool) -> Self {
        Self {
            mode: AtomicU8::new(Self::encode_mode(mode)),
            visible: AtomicBool::new(visible),
            pinned: AtomicBool::new(pinned),
            recent_dismiss_until_ms: AtomicU64::new(0),
            epoch: Instant::now(),
        }
    }

    fn encode_mode(mode: SelectionMode) -> u8 {
        match mode {
            SelectionMode::Manual => 0,
            SelectionMode::Companion => 1,
            SelectionMode::Automatic => 2,
        }
    }

    pub fn mode(&self) -> SelectionMode {
        match self.mode.load(Ordering::Acquire) {
            0 => SelectionMode::Manual,
            2 => SelectionMode::Automatic,
            _ => SelectionMode::Companion,
        }
    }

    pub fn set_mode(&self, mode: SelectionMode) {
        self.mode.store(Self::encode_mode(mode), Ordering::Release);
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Release);
    }

    pub fn set_pinned(&self, pinned: bool) {
        self.pinned.store(pinned, Ordering::Release);
    }

    pub fn mark_outside_dismiss(&self, now: Instant) {
        let now_ms = now.saturating_duration_since(self.epoch).as_millis() as u64;
        let until = now_ms.saturating_add(RECENT_DISMISS_GRACE_MS).max(1);
        self.recent_dismiss_until_ms.store(until, Ordering::Release);
    }

    pub fn clear_recent_dismiss(&self) {
        self.recent_dismiss_until_ms.store(0, Ordering::Release);
    }

    pub fn should_capture_auto_selection(&self, now: Instant) -> bool {
        match self.mode() {
            SelectionMode::Manual => false,
            SelectionMode::Automatic => true,
            SelectionMode::Companion => {
                if self.visible.load(Ordering::Acquire) {
                    return true;
                }
                if self.pinned.load(Ordering::Acquire) {
                    // An explicitly hidden pinned popup stays silent in Companion mode until shown again.
                    return false;
                }
                let until = self.recent_dismiss_until_ms.load(Ordering::Acquire);
                if until == 0 {
                    return false;
                }
                let now_ms = now.saturating_duration_since(self.epoch).as_millis() as u64;
                now_ms < until
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct SelectionDedup {
    last: Option<(String, Instant)>,
}

impl SelectionDedup {
    pub(crate) fn accept(&mut self, text: &str, now: Instant) -> bool {
        if self.last.as_ref().is_some_and(|(last, at)| {
            last == text && now.saturating_duration_since(*at) < REPEAT_WINDOW
        }) {
            return false;
        }
        self.last = Some((text.to_owned(), now));
        true
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn clear(&mut self) {
        self.last = None;
    }
}

/// 选词事件实体
#[derive(Debug, Clone)]
pub enum SelectionEvent {
    Selected {
        text: String,
        pos: (i32, i32), // 鼠标当前屏幕绝对坐标 (x, y)
    },
    Cleared {
        pos: (i32, i32),
    },
    OutsideClick {
        pos: (i32, i32),
    },
}

/// 对捕获的选中文本进行边界清洗与合规性检查（`max_len == 0` 表示不限制最大长度）。
pub fn sanitize_selection_text(text: &str, min_len: usize, max_len: usize) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let char_count = trimmed.chars().count();
    if char_count < min_len || (max_len > 0 && char_count > max_len) {
        return None;
    }

    // 过滤全是不可见符号或标点符号的非法选区
    if !trimmed.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }

    Some(trimmed.to_string())
}

/// 防止极端异常剪贴板二进制/日志爆内存的安全上限（不再锁定 3000 字符限制）。
pub const MAX_SELECTION_CHARS: usize = 100_000;

pub fn validate_selection_text(text: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("请先选中需要翻译的文字".into());
    }
    if trimmed.chars().count() > MAX_SELECTION_CHARS {
        return Err(format!(
            "选中文字超过安全上限（{MAX_SELECTION_CHARS} 字符），请分段翻译"
        ));
    }
    if !trimmed.chars().any(char::is_alphanumeric) {
        return Err("选区中只有标点或符号，请选择包含文字的内容".into());
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionBlockReason {
    /// Clipboard contains non-plain-text formats (rich text, images, files, custom data).
    ClipboardNonPlainText,
    /// Foreground window is a console/terminal where simulated Ctrl+C would send SIGINT.
    ConsoleWindow,
    /// Foreground window changed before simulated Ctrl+C could be sent.
    FocusChanged,
    /// `SendInput` rejected or partially injected events (e.g. elevated / UIPI window).
    InjectDenied,
    /// Modifier keys were held during fallback capture.
    ModifiersHeld,
    /// Capture was superseded by a newer hotkey or mouse/outside-click action.
    Cancelled,
}

impl SelectionBlockReason {
    pub fn user_message(self) -> &'static str {
        match self {
            Self::ClipboardNonPlainText => {
                "剪贴板含富文本、图片或文件，已跳过自动复制以避免覆盖，请手动复制后翻译"
            }
            Self::ConsoleWindow => "终端窗口已跳过自动 Ctrl+C，请手动复制后翻译",
            Self::FocusChanged => "取词期间窗口焦点已切换，已取消自动复制，请重试",
            Self::InjectDenied => {
                "无法向当前窗口发送取词快捷键（可能为管理员权限窗口），请手动复制后翻译"
            }
            Self::ModifiersHeld => "快捷键修饰键未及时松开，已取消自动取词，请松开按键后重试",
            Self::Cancelled => "取词已被新操作取消",
        }
    }
}

/// Structured result of an explicit or fallback selection capture attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionCapture {
    Selected(String),
    TooLong,
    Empty,
    Blocked(SelectionBlockReason),
    TimedOut,
    Failed(String),
}

impl SelectionCapture {
    pub fn into_selected(self) -> Option<String> {
        match self {
            Self::Selected(text) => Some(text),
            _ => None,
        }
    }

    pub fn user_notice(&self) -> Option<String> {
        match self {
            Self::Selected(_) | Self::Empty => None,
            Self::TooLong => Some(format!(
                "选中文字超过安全上限（{MAX_SELECTION_CHARS} 字符），请分段翻译"
            )),
            Self::Blocked(SelectionBlockReason::Cancelled) => None,
            Self::Blocked(reason) => Some(reason.user_message().to_owned()),
            Self::TimedOut => Some("等待取词响应超时，请松开修饰键重试或手动复制后翻译".into()),
            Self::Failed(msg) => Some(msg.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionFetchResult {
    Text(String),
    TooLong,
    Empty,
    MissingWaylandTool,
    Blocked(SelectionBlockReason),
    TimedOut,
    Failed(String),
}

pub(crate) const WAYLAND_WL_PASTE_HINT: &str =
    "Wayland 会话下未找到 wl-paste，请安装 wl-clipboard 后重试（如 sudo apt install wl-clipboard）";

impl SelectionFetchResult {
    pub fn from_capture(capture: SelectionCapture) -> Self {
        match capture {
            SelectionCapture::Selected(text) if !text.trim().is_empty() => Self::Text(text),
            SelectionCapture::Selected(_) | SelectionCapture::Empty => Self::Empty,
            SelectionCapture::TooLong => Self::TooLong,
            SelectionCapture::Blocked(reason) => Self::Blocked(reason),
            SelectionCapture::TimedOut => Self::TimedOut,
            SelectionCapture::Failed(msg) => Self::Failed(msg),
        }
    }

    pub fn into_capture(self) -> SelectionCapture {
        match self {
            Self::Text(text) if !text.trim().is_empty() => SelectionCapture::Selected(text),
            Self::Text(_) | Self::Empty => SelectionCapture::Empty,
            Self::TooLong => SelectionCapture::TooLong,
            Self::MissingWaylandTool => SelectionCapture::Failed(WAYLAND_WL_PASTE_HINT.into()),
            Self::Blocked(reason) => SelectionCapture::Blocked(reason),
            Self::TimedOut => SelectionCapture::TimedOut,
            Self::Failed(msg) => SelectionCapture::Failed(msg),
        }
    }
}

/// 只读取当前平台选区；Linux 仅读 PRIMARY，Windows 优先 UIA 并在必要时安全回退剪贴板。
pub fn get_current_selection() -> SelectionCapture {
    get_current_selection_with_cancel(&|| false)
}

/// 带取消检测的跨平台选区读取（用于在修饰键/剪贴板等待期间被更新的热键及时中断）。
pub fn get_current_selection_with_cancel(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionCapture {
    #[cfg(target_os = "linux")]
    {
        linux_x11::get_current_selection_with_cancel(is_cancelled)
    }
    #[cfg(windows)]
    {
        windows::get_current_selection_with_cancel(is_cancelled)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = is_cancelled;
        SelectionCapture::Empty
    }
}

/// 跨平台选区读取（Linux 在 Wayland 会话下当 X11 PRIMARY 为空时回退 wl-paste --primary）。
pub fn read_primary_selection() -> SelectionFetchResult {
    read_primary_selection_with_cancel(&|| false)
}

/// 带取消检测的跨平台选区读取（热键与冷启动/IPC 共用，保留 Wayland `wl-paste --primary` 回退）。
pub fn read_primary_selection_with_cancel(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionFetchResult {
    #[cfg(target_os = "linux")]
    {
        wayland::read_primary_selection_with_cancel(is_cancelled)
    }
    #[cfg(windows)]
    {
        SelectionFetchResult::from_capture(windows::get_current_selection_with_cancel(is_cancelled))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = is_cancelled;
        SelectionFetchResult::Empty
    }
}

/// 跨平台剪贴板读取（Linux 在 Wayland 会话下回退 wl-paste）。
pub fn read_clipboard_text() -> SelectionFetchResult {
    #[cfg(target_os = "linux")]
    {
        wayland::read_clipboard_text()
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(text) = cb.get_text() {
                if text.chars().count() > MAX_SELECTION_CHARS {
                    return SelectionFetchResult::TooLong;
                }
                if !text.trim().is_empty() {
                    return SelectionFetchResult::Text(text);
                }
            }
        }
        SelectionFetchResult::Empty
    }
}

/// 选词监听器通用 Trait
pub trait SelectionListener: Send + Sync {
    /// 启动监听，并在有选词事件发生时向 Channel 发送数据
    fn start(
        &self,
        tx: tokio::sync::mpsc::UnboundedSender<SelectionEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// 停止监听并释放系统资源
    fn stop(&self);

    /// 查询当前是否处于监听运行中
    fn is_running(&self) -> bool;
}

/// 创建当前平台最优的选词监听器实现
pub fn create_selection_listener(
    debounce_ms: u64,
    min_length: usize,
    max_length: usize,
    auto_selection_gate: Arc<AutoSelectionGate>,
) -> Box<dyn SelectionListener> {
    #[cfg(target_os = "linux")]
    {
        Box::new(LinuxX11SelectionListener::new(
            debounce_ms,
            min_length,
            max_length,
            auto_selection_gate,
        ))
    }
    #[cfg(windows)]
    {
        Box::new(WindowsSelectionListener::new(
            debounce_ms,
            min_length,
            max_length,
            auto_selection_gate,
        ))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        compile_error!("当前操作系统平台暂未支持划词监听器");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_filter_counts_characters() {
        assert_eq!(sanitize_selection_text(" 中文 ", 2, 2), Some("中文".into()));
        assert!(sanitize_selection_text("中", 2, 3).is_none());
        assert!(sanitize_selection_text("中文语", 1, 2).is_none());
        assert!(sanitize_selection_text("。！？", 1, 10).is_none());
    }

    #[test]
    fn manual_selection_validation_boundaries() {
        let long_text = "中".repeat(5000);
        assert_eq!(validate_selection_text(&long_text), Ok(long_text));
        let at_limit = "中".repeat(MAX_SELECTION_CHARS);
        assert_eq!(validate_selection_text(&at_limit), Ok(at_limit.clone()));
        assert!(
            validate_selection_text(&(at_limit + "文"))
                .unwrap_err()
                .contains(&MAX_SELECTION_CHARS.to_string())
        );
        assert!(validate_selection_text(" \n\t").is_err());
        assert!(validate_selection_text("……？！").is_err());
        assert_eq!(
            validate_selection_text(" 你好，world！ "),
            Ok("你好，world！".into())
        );
    }

    #[test]
    fn same_word_is_allowed_after_repeat_window() {
        let mut dedup = SelectionDedup::default();
        let start = Instant::now();
        assert!(dedup.accept("你好", start));
        assert!(!dedup.accept("你好", start + Duration::from_millis(499)));
        // Rejected duplicates do not extend the window.
        assert!(dedup.accept("你好", start + Duration::from_millis(500)));
        assert!(!dedup.accept("你好", start + Duration::from_millis(501)));
        assert!(dedup.accept("世界", start + Duration::from_millis(502)));
    }

    #[test]
    fn clearing_allows_immediate_reselection() {
        let mut dedup = SelectionDedup::default();
        let now = Instant::now();
        assert!(dedup.accept("同词", now));
        dedup.clear();
        assert!(dedup.accept("同词", now + Duration::from_millis(1)));
    }

    #[test]
    fn selection_capture_notices_distinguish_empty_cancelled_and_errors() {
        assert_eq!(SelectionCapture::Empty.user_notice(), None);
        assert_eq!(
            SelectionCapture::Selected("hello".into()).user_notice(),
            None
        );
        assert_eq!(
            SelectionCapture::Blocked(SelectionBlockReason::Cancelled).user_notice(),
            None
        );
        for reason in [
            SelectionBlockReason::ClipboardNonPlainText,
            SelectionBlockReason::ConsoleWindow,
            SelectionBlockReason::FocusChanged,
            SelectionBlockReason::InjectDenied,
            SelectionBlockReason::ModifiersHeld,
        ] {
            let notice = SelectionCapture::Blocked(reason)
                .user_notice()
                .expect("non-cancelled block reason should surface a notice");
            assert!(!notice.trim().is_empty());
        }
        assert!(SelectionCapture::TimedOut.user_notice().is_some());
        assert_eq!(
            SelectionCapture::Failed("boom".into()).user_notice(),
            Some("boom".into())
        );

        assert_eq!(
            SelectionFetchResult::from_capture(SelectionCapture::Selected("   ".into())),
            SelectionFetchResult::Empty
        );
        assert_eq!(
            SelectionFetchResult::from_capture(SelectionCapture::Blocked(
                SelectionBlockReason::InjectDenied
            )),
            SelectionFetchResult::Blocked(SelectionBlockReason::InjectDenied)
        );
        assert_eq!(
            SelectionFetchResult::from_capture(SelectionCapture::TimedOut),
            SelectionFetchResult::TimedOut
        );
    }

    #[test]
    fn auto_selection_gate_enforces_mode_visibility_pin_and_dismiss_grace() {
        let gate = AutoSelectionGate::new(SelectionMode::Manual, true, true);
        let t0 = Instant::now();
        // Manual mode never permits auto-selection, even when visible or pinned.
        assert!(!gate.should_capture_auto_selection(t0));

        // Automatic mode always permits auto-selection, even when hidden.
        gate.set_mode(SelectionMode::Automatic);
        gate.set_visible(false);
        gate.set_pinned(false);
        assert!(gate.should_capture_auto_selection(t0));

        // Companion mode gates on visible or recent outside-click dismiss;
        // an explicitly hidden pinned popup must NOT auto-wake.
        gate.set_mode(SelectionMode::Companion);
        assert!(!gate.should_capture_auto_selection(t0));
        gate.set_visible(true);
        assert!(gate.should_capture_auto_selection(t0));
        gate.set_visible(false);
        assert!(!gate.should_capture_auto_selection(t0));
        gate.set_pinned(true);
        assert!(!gate.should_capture_auto_selection(t0));
        gate.set_pinned(false);
        assert!(!gate.should_capture_auto_selection(t0));

        // Recent outside-click dismissal keeps Companion active during grace window.
        gate.mark_outside_dismiss(t0);
        assert!(gate.should_capture_auto_selection(t0 + Duration::from_millis(699)));
        assert!(!gate.should_capture_auto_selection(t0 + Duration::from_millis(700)));

        // Explicit hide clears recent dismiss immediately.
        gate.mark_outside_dismiss(t0);
        gate.clear_recent_dismiss();
        assert!(!gate.should_capture_auto_selection(t0 + Duration::from_millis(10)));
    }

    #[test]
    fn capture_generation_invalidates_stale_captures_monotonically() {
        let capture_gen = CaptureGeneration::new();
        assert_eq!(capture_gen.current(), 0);
        let first = capture_gen.advance();
        assert_eq!(first, 1);
        assert!(capture_gen.is_current(first));
        let second = capture_gen.advance();
        assert_eq!(second, 2);
        assert!(!capture_gen.is_current(first));
        assert!(capture_gen.is_current(second));
    }

    #[test]
    fn truncation_and_leading_whitespace_cannot_bypass_max_selection() {
        assert_eq!(
            SelectionFetchResult::from_capture(SelectionCapture::TooLong),
            SelectionFetchResult::TooLong
        );
        assert!(SelectionCapture::TooLong.user_notice().is_some());
        let over_limit = "a".repeat(MAX_SELECTION_CHARS + 1);
        assert!(validate_selection_text(&over_limit).is_err());
    }
}
