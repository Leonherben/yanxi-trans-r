use std::sync::{Arc, Mutex};

use crate::gui::platform;
use crate::gui::show_or_toggle_from_tray;
use crate::gui::state::{ActiveView, SharedPopupState, TranslationStatus};
use crate::selection::{SelectionFetchResult, read_clipboard_text, read_primary_selection};
use crate::single_instance::IpcCommand;

const WAYLAND_WL_PASTE_HINT: &str =
    "Wayland 会话下未找到 wl-paste，请安装 wl-clipboard 后重试（如 sudo apt install wl-clipboard）";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupOptions {
    pub start_hidden_override: Option<bool>,
    pub initial_ipc_command: Option<IpcCommand>,
    pub prefetched_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Version,
    Help,
    Run(StartupOptions),
}

pub fn help_text() -> &'static str {
    concat!(
        "言蹊翻译 (yanxi) ",
        env!("CARGO_PKG_VERSION"),
        "\n\n",
        "用法:\n",
        "  yanxi [选项]\n\n",
        "选项:\n",
        "  -V, --version               显示版本号并退出\n",
        "  -h, --help                  显示帮助信息并退出\n",
        "      --hidden                静默启动（隐藏主浮窗；若已有实例则不唤醒）\n",
        "      --toggle                切换悬浮窗显示/隐藏状态\n",
        "      --translate-selection   抓取当前选区并立即翻译\n",
        "      --translate-clipboard   抓取剪贴板文本并立即翻译\n",
        "      --history               打开本地翻译历史与收藏视图\n",
    )
}

pub fn parse_cli_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut options = StartupOptions::default();
    for raw in args {
        let arg = raw.as_ref();
        match arg {
            "-V" | "--version" => return Ok(CliAction::Version),
            "-h" | "--help" => return Ok(CliAction::Help),
            "--hidden" => options.start_hidden_override = Some(true),
            "--toggle" => options.initial_ipc_command = Some(IpcCommand::Toggle),
            "--translate-selection" => {
                options.initial_ipc_command = Some(IpcCommand::TranslateSelection);
            }
            "--translate-clipboard" => {
                options.initial_ipc_command = Some(IpcCommand::TranslateClipboard);
            }
            "--history" => options.initial_ipc_command = Some(IpcCommand::ShowHistory),
            other => {
                return Err(format!(
                    "未知参数: {other}\n请使用 `yanxi --help` 查看可用选项。"
                ));
            }
        }
    }
    Ok(CliAction::Run(options))
}

pub(super) fn prefetch_for_cold_start(
    options: &mut StartupOptions,
) -> Option<(bool, SelectionFetchResult)> {
    match options.initial_ipc_command {
        Some(IpcCommand::TranslateSelection) if options.prefetched_text.is_none() => {
            let fetched = read_primary_selection();
            if let SelectionFetchResult::Text(ref text) = fetched {
                options.prefetched_text = Some(text.clone());
            }
            Some((false, fetched))
        }
        Some(IpcCommand::TranslateClipboard) if options.prefetched_text.is_none() => {
            let fetched = read_clipboard_text();
            if let SelectionFetchResult::Text(ref text) = fetched {
                options.prefetched_text = Some(text.clone());
            }
            Some((true, fetched))
        }
        Some(IpcCommand::TranslateSelection) => options
            .prefetched_text
            .clone()
            .map(|t| (false, SelectionFetchResult::Text(t))),
        Some(IpcCommand::TranslateClipboard) => options
            .prefetched_text
            .clone()
            .map(|t| (true, SelectionFetchResult::Text(t))),
        _ => None,
    }
}

pub(super) fn apply_cold_start_options(
    lock: &mut SharedPopupState,
    options: &StartupOptions,
    cold_fetch: Option<(bool, SelectionFetchResult)>,
) {
    let now = std::time::Instant::now();
    if options.start_hidden_override == Some(true) && options.initial_ipc_command.is_none() {
        lock.set_hidden_initial();
    }

    match options.initial_ipc_command {
        Some(IpcCommand::Toggle) | Some(IpcCommand::Activate) => {
            lock.mark_shown(now);
            lock.active_view = ActiveView::Translator;
        }
        Some(IpcCommand::ShowHistory) => {
            lock.mark_shown(now);
            lock.active_view = ActiveView::History;
            lock.history.confirm_clear = false;
            lock.request_history_load();
        }
        Some(IpcCommand::TranslateSelection | IpcCommand::TranslateClipboard) => {
            if let Some((is_clipboard, fetch)) = cold_fetch {
                apply_fetch_to_locked_state(lock, fetch, is_clipboard, now);
            }
        }
        None => {}
    }
}

fn apply_fetch_to_locked_state(
    lock: &mut SharedPopupState,
    fetch: SelectionFetchResult,
    is_clipboard: bool,
    now: std::time::Instant,
) {
    lock.mark_shown(now);
    lock.active_view = ActiveView::Translator;
    match fetch {
        SelectionFetchResult::Text(text) => match crate::selection::validate_selection_text(&text) {
            Ok(clean) => {
                lock.edit_text = clean.clone();
                lock.trigger_translate(&clean);
            }
            Err(message) => {
                lock.current_hash_key = None;
                lock.current_is_favorite = false;
                lock.status = TranslationStatus::Error {
                    original_text: String::new(),
                    message,
                };
            }
        },
        SelectionFetchResult::TooLong => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message: format!(
                    "选中文字超过安全上限（{} 字符），请分段翻译",
                    crate::selection::MAX_SELECTION_CHARS
                ),
            };
        }
        SelectionFetchResult::MissingWaylandTool => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message: WAYLAND_WL_PASTE_HINT.into(),
            };
        }
        SelectionFetchResult::Blocked(reason) => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message: reason.user_message().into(),
            };
        }
        SelectionFetchResult::TimedOut => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message: "等待取词响应超时，请松开修饰键重试或手动复制后翻译".into(),
            };
        }
        SelectionFetchResult::Failed(message) => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message,
            };
        }
        SelectionFetchResult::Empty => {
            lock.current_hash_key = None;
            lock.current_is_favorite = false;
            let message = if is_clipboard {
                "剪贴板中没有可翻译的文本"
            } else {
                "未检测到选中文本，请先划选需要翻译的内容"
            };
            lock.status = TranslationStatus::Error {
                original_text: String::new(),
                message: message.into(),
            };
        }
    }
}

pub(super) fn handle_ipc_command(
    cmd: IpcCommand,
    state: &Arc<Mutex<SharedPopupState>>,
    rt_handle: &tokio::runtime::Handle,
) {
    match cmd {
        IpcCommand::Activate => {
            let (x11_win, win32_hwnd, is_pinned, ctx) = match state.lock() {
                Ok(mut lock) => {
                    lock.mark_shown(std::time::Instant::now());
                    lock.should_update_pos = true;
                    lock.queue_win32_show(true);
                    (
                        lock.x11_window,
                        lock.win32_hwnd,
                        lock.is_pinned,
                        lock.ctx.clone(),
                    )
                }
                Err(_) => return,
            };
            #[cfg(target_os = "linux")]
            if !is_pinned {
                if let Some(win) = x11_win {
                    platform::x11_window::raise_window_x11(win);
                }
            }
            #[cfg(windows)]
            if let Some(hwnd) = win32_hwnd {
                platform::win32_window::wake_win32_window(hwnd);
            }
            let _ = (x11_win, win32_hwnd, is_pinned);
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        }
        IpcCommand::Toggle => show_or_toggle_from_tray(state, true, |_| {}),
        IpcCommand::ShowHistory => show_or_toggle_from_tray(state, false, |lock| {
            lock.active_view = ActiveView::History;
            lock.history.confirm_clear = false;
            lock.request_history_load();
        }),
        IpcCommand::TranslateSelection | IpcCommand::TranslateClipboard => {
            let is_clipboard = matches!(cmd, IpcCommand::TranslateClipboard);
            let state_async = Arc::clone(state);
            rt_handle.spawn(async move {
                let fetch = tokio::task::spawn_blocking(move || {
                    if is_clipboard {
                        read_clipboard_text()
                    } else {
                        read_primary_selection()
                    }
                })
                .await
                .unwrap_or(SelectionFetchResult::Empty);
                show_or_toggle_from_tray(&state_async, false, |lock| {
                    apply_fetch_to_locked_state(
                        lock,
                        fetch,
                        is_clipboard,
                        std::time::Instant::now(),
                    );
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_and_rejects_unknown_arguments() {
        assert_eq!(parse_cli_args(["--version"]), Ok(CliAction::Version));
        assert_eq!(parse_cli_args(["-V"]), Ok(CliAction::Version));
        assert_eq!(parse_cli_args(["--help"]), Ok(CliAction::Help));
        assert_eq!(parse_cli_args(["-h"]), Ok(CliAction::Help));
        assert_eq!(
            parse_cli_args(["--hidden"]),
            Ok(CliAction::Run(StartupOptions {
                start_hidden_override: Some(true),
                initial_ipc_command: None,
                prefetched_text: None,
            }))
        );
        assert_eq!(
            parse_cli_args(["--toggle"]),
            Ok(CliAction::Run(StartupOptions {
                start_hidden_override: None,
                initial_ipc_command: Some(IpcCommand::Toggle),
                prefetched_text: None,
            }))
        );
        assert_eq!(
            parse_cli_args(["--translate-selection"]),
            Ok(CliAction::Run(StartupOptions {
                start_hidden_override: None,
                initial_ipc_command: Some(IpcCommand::TranslateSelection),
                prefetched_text: None,
            }))
        );
        assert_eq!(
            parse_cli_args(["--translate-clipboard"]),
            Ok(CliAction::Run(StartupOptions {
                start_hidden_override: None,
                initial_ipc_command: Some(IpcCommand::TranslateClipboard),
                prefetched_text: None,
            }))
        );
        assert_eq!(
            parse_cli_args(["--history"]),
            Ok(CliAction::Run(StartupOptions {
                start_hidden_override: None,
                initial_ipc_command: Some(IpcCommand::ShowHistory),
                prefetched_text: None,
            }))
        );
        assert!(parse_cli_args(["--nope"]).is_err());
    }
}
