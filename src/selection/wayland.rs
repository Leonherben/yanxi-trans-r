use std::io::{ErrorKind, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{SelectionBlockReason, SelectionCapture, SelectionFetchResult};

const PASTE_TIMEOUT: Duration = Duration::from_millis(500);

fn max_paste_bytes() -> usize {
    (super::MAX_SELECTION_CHARS + 1) * 4
}

fn has_wayland_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub(crate) fn decode_bounded_output(bytes: &[u8], max_bytes: usize) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let slice = &bytes[..bytes.len().min(max_bytes)];
    let text = match std::str::from_utf8(slice) {
        Ok(valid) => valid.to_owned(),
        Err(err) => {
            // Cut only invalid tail fragments caused by byte-bounded truncation.
            let valid_up_to = err.valid_up_to();
            if valid_up_to > 0 && slice.len() == max_bytes {
                String::from_utf8_lossy(&slice[..valid_up_to]).into_owned()
            } else {
                String::from_utf8_lossy(slice).into_owned()
            }
        }
    };
    (!text.trim().is_empty()).then_some(text)
}

pub(crate) fn run_command_with_limit(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> SelectionFetchResult {
    run_command_with_limit_with_cancel(program, args, timeout, max_bytes, &|| false)
}

pub(crate) fn run_command_with_limit_with_cancel(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionFetchResult {
    if is_cancelled() {
        return SelectionFetchResult::Blocked(SelectionBlockReason::Cancelled);
    }
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return SelectionFetchResult::MissingWaylandTool;
        }
        Err(_) => return SelectionFetchResult::Empty,
    };

    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout {
            let _ = out.take((max_bytes + 1) as u64).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let mut cancelled = false;
    let exited_ok = loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            cancelled = true;
            break false;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };

    if cancelled {
        return SelectionFetchResult::Blocked(SelectionBlockReason::Cancelled);
    }
    if !exited_ok {
        // Return immediately without waiting on the pipe reader thread in case a grandchild still holds stdout open.
        return SelectionFetchResult::Empty;
    }

    let bytes = reader.join().unwrap_or_default();
    if bytes.len() > max_bytes {
        return SelectionFetchResult::TooLong;
    }
    match decode_bounded_output(&bytes, max_bytes) {
        Some(text) if text.chars().count() > super::MAX_SELECTION_CHARS => {
            SelectionFetchResult::TooLong
        }
        Some(text) => SelectionFetchResult::Text(text),
        None => SelectionFetchResult::Empty,
    }
}

pub fn read_primary_selection_with_cancel(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionFetchResult {
    if is_cancelled() {
        return SelectionFetchResult::Blocked(SelectionBlockReason::Cancelled);
    }
    let x11 = super::linux_x11::get_current_selection_with_cancel(is_cancelled);
    match x11 {
        SelectionCapture::Selected(text) => return SelectionFetchResult::Text(text),
        SelectionCapture::TooLong => return SelectionFetchResult::TooLong,
        SelectionCapture::Blocked(SelectionBlockReason::Cancelled) => {
            return SelectionFetchResult::Blocked(SelectionBlockReason::Cancelled);
        }
        _ => {}
    }
    if !has_wayland_display() {
        return SelectionFetchResult::from_capture(x11);
    }
    run_command_with_limit_with_cancel(
        "wl-paste",
        &["--primary", "--no-newline"],
        PASTE_TIMEOUT,
        max_paste_bytes(),
        is_cancelled,
    )
}

pub fn read_clipboard_text() -> SelectionFetchResult {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(text) = cb.get_text() {
            if text.chars().count() > super::MAX_SELECTION_CHARS {
                return SelectionFetchResult::TooLong;
            }
            if !text.trim().is_empty() {
                return SelectionFetchResult::Text(text);
            }
        }
    }
    if !has_wayland_display() {
        return SelectionFetchResult::Empty;
    }
    run_command_with_limit(
        "wl-paste",
        &["--no-newline"],
        PASTE_TIMEOUT,
        max_paste_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_bounded_output_truncates_safely_at_utf8_boundary() {
        let text = "你好世界"; // 12 bytes
        let out = decode_bounded_output(text.as_bytes(), 7).unwrap();
        assert_eq!(out, "你好");
        assert!(decode_bounded_output(b"  \n\t ", 100).is_none());
    }

    #[test]
    fn bounded_command_detects_missing_executable() {
        let res = run_command_with_limit(
            "yanxi-nonexistent-wl-paste-bin-12345",
            &[],
            Duration::from_millis(100),
            1024,
        );
        assert_eq!(res, SelectionFetchResult::MissingWaylandTool);
    }

    #[test]
    fn bounded_command_kills_timed_out_child_and_returns_empty() {
        let start = Instant::now();
        let res = run_command_with_limit(
            "sh",
            &["-c", "exec sleep 2"],
            Duration::from_millis(40),
            1024,
        );
        assert_eq!(res, SelectionFetchResult::Empty);
        assert!(start.elapsed() < Duration::from_millis(600));
    }

    #[test]
    fn bounded_command_reads_stdout_and_enforces_limit() {
        let ok = run_command_with_limit(
            "sh",
            &["-c", "printf 'hello'"],
            Duration::from_millis(300),
            5,
        );
        assert_eq!(ok, SelectionFetchResult::Text("hello".into()));

        let too_long = run_command_with_limit(
            "sh",
            &["-c", "printf 'hello world'"],
            Duration::from_millis(300),
            5,
        );
        assert_eq!(too_long, SelectionFetchResult::TooLong);
    }

    #[test]
    fn bounded_command_honors_cancellation() {
        let res = run_command_with_limit_with_cancel(
            "sh",
            &["-c", "exec sleep 2"],
            Duration::from_millis(500),
            1024,
            &|| true,
        );
        assert_eq!(
            res,
            SelectionFetchResult::Blocked(SelectionBlockReason::Cancelled)
        );
    }
}
