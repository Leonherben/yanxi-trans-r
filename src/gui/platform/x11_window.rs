use std::cell::RefCell;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _,
    EventMask, PropMode, StackMode,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::gui::platform::{ScreenMetrics, WindowMoveRequest, default_window_size};
use crate::gui::state::SharedPopupState;

thread_local! {
    static X11_CONN: RefCell<Option<(RustConnection, usize, u32)>> = const { RefCell::new(None) };
}

fn with_x11_conn<R>(f: impl FnOnce(&RustConnection, usize, u32) -> R) -> Option<R> {
    X11_CONN.with(|cell| {
        let mut opt = cell.borrow_mut();
        if opt.is_none() {
            if let Ok((conn, screen_num)) = x11rb::connect(None) {
                if let Some(atom) = conn
                    .intern_atom(false, b"_NET_MOVERESIZE_WINDOW")
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.atom)
                {
                    *opt = Some((conn, screen_num, atom));
                }
            }
        }
        opt.as_ref()
            .map(|(conn, screen_num, atom)| f(conn, *screen_num, *atom))
    })
}

pub(crate) fn move_resize_x11(win: u32, x: i32, y: i32, w: u32, h: u32) {
    with_x11_conn(|conn, screen_num, atom| {
        let root = conn.setup().roots[screen_num].root;
        let flags = 0x0F01u32; // NorthWest + x + y + w + h
        let data = [flags, x.max(0) as u32, y.max(0) as u32, w, h];
        let event = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: win,
            type_: atom,
            data: ClientMessageData::from(data),
        };
        // Avoid synchronous cookie.check() on every drag frame.
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = conn.flush();
    });
}

pub(crate) fn get_window_position_x11(win: u32) -> Option<(i32, i32)> {
    with_x11_conn(|conn, screen_num, _| {
        let root = conn.setup().roots[screen_num].root;
        conn.translate_coordinates(win, root, 0, 0)
            .ok()?
            .reply()
            .ok()
            .map(|reply| (reply.dst_x as i32, reply.dst_y as i32))
    })
    .flatten()
}

pub(crate) fn cursor_pos_x11() -> Option<(i32, i32)> {
    with_x11_conn(|conn, screen_num, _| {
        let root = conn.setup().roots[screen_num].root;
        conn.query_pointer(root)
            .ok()?
            .reply()
            .ok()
            .map(|reply| (reply.root_x as i32, reply.root_y as i32))
    })
    .flatten()
}

fn send_wm_state_x11(win: u32, action: u32, prop_names: &[&[u8]]) {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(Ok(state)) = conn.intern_atom(false, b"_NET_WM_STATE").map(|c| c.reply()) else {
        return;
    };
    for name in prop_names {
        let Ok(Ok(atom)) = conn.intern_atom(false, name).map(|c| c.reply()) else {
            continue;
        };
        let event = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: win,
            type_: state.atom,
            data: ClientMessageData::from([action, atom.atom, 0, 1, 0]),
        };
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
    }
    let _ = conn.flush();
}

/// Clear WM window states that override an explicit size (maximized/fullscreen).
pub(crate) fn clear_maximized_state_x11(win: u32) {
    send_wm_state_x11(
        win,
        0,
        &[
            b"_NET_WM_STATE_MAXIMIZED_VERT",
            b"_NET_WM_STATE_MAXIMIZED_HORZ",
            b"_NET_WM_STATE_FULLSCREEN",
        ],
    );
}

pub(crate) fn set_always_on_top_x11(win: u32, always_on_top: bool) {
    let action = if always_on_top { 1 } else { 0 };
    send_wm_state_x11(win, action, &[b"_NET_WM_STATE_ABOVE"]);
}

pub(crate) fn raise_window_x11(win: u32) {
    if let Ok((conn, _)) = x11rb::connect(None) {
        let _ = conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let _ = conn.flush();
    }
}

pub(crate) fn get_window_geometry_x11(win: u32) -> Option<((f32, f32), (f32, f32))> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let position = conn
        .translate_coordinates(win, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    let size = conn.get_geometry(win).ok()?.reply().ok()?;
    Some((
        (position.dst_x as f32, position.dst_y as f32),
        (size.width as f32, size.height as f32),
    ))
}

pub(crate) fn initial_screen_metrics_x11() -> Option<ScreenMetrics> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = &conn.setup().roots[screen_num];
    let sw = root.width_in_pixels as f32;
    let sh = root.height_in_pixels as f32;
    Some(ScreenMetrics {
        origin: (0.0, 0.0),
        size: (sw, sh),
        window_size: default_window_size(sw, sh),
        scale: 1.0,
    })
}

pub(crate) fn prepare_hotkey_follow_x11(
    lock: &mut SharedPopupState,
) -> (Option<WindowMoveRequest<u32>>, Option<u32>) {
    let mut x11_move = None;
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        let s_w = conn.setup().roots[screen_num].width_in_pixels as f32;
        let s_h = conn.setup().roots[screen_num].height_in_pixels as f32;
        lock.screen_size = (s_w, s_h);
        if let Ok(cookie) = conn.query_pointer(root) {
            if let Ok(reply) = cookie.reply() {
                let (px, py) = (reply.root_x as i32, reply.root_y as i32);
                lock.cursor_pos = (px, py);
                let (win_w, win_h) = lock.window_size;
                let target_pos =
                    SharedPopupState::compute_target_pos(px, py, win_w, win_h, s_w, s_h);
                lock.window_pos = Some(target_pos);
                if let Some(win) = lock.x11_window {
                    x11_move = Some(WindowMoveRequest {
                        handle: win,
                        pos: target_pos,
                        size: (win_w, win_h),
                    });
                }
            }
        }
    }
    (x11_move, lock.x11_window)
}

/// Find our own popup window by the process id the toolkit publishes.
/// Matching the title alone can select another running translation window.
pub(crate) fn find_own_popup_window(pid: u32) -> Option<u32> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let pid_atom = conn
        .intern_atom(false, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let name_atom = conn
        .intern_atom(false, b"_NET_WM_NAME")
        .ok()?
        .reply()
        .ok()?
        .atom;
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let tree = conn.query_tree(root).ok()?.reply().ok()?;
        for win in tree.children {
            let name = conn
                .get_property(false, win, name_atom, AtomEnum::ANY, 0, 128)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
                .unwrap_or_default();
            if !name.contains("yanxi-popup") {
                continue;
            }
            let owner = conn
                .get_property(false, win, pid_atom, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().and_then(|mut values| values.next()));
            if owner == Some(pid) {
                return Some(win);
            }
        }
    }
    None
}

/// Mark the window as a non-taskbar popup and sync always-on-top state.
pub(crate) fn apply_popup_window_role(win: u32, always_on_top: bool) {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let Ok(state_atom) = conn.intern_atom(false, b"_NET_WM_STATE").map(|c| c.reply()) else {
        return;
    };
    let Ok(state_atom) = state_atom else {
        return;
    };
    let mut names = vec!["_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"];
    if always_on_top {
        names.push("_NET_WM_STATE_ABOVE");
    }
    let atoms: Vec<u32> = names
        .iter()
        .filter_map(|name| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok())
        .map(|reply| reply.atom)
        .collect();
    let _ = conn.change_property32(
        PropMode::APPEND,
        win,
        state_atom.atom,
        AtomEnum::ATOM,
        &atoms,
    );
    let _ = conn.flush();
    let _ = screen_num;
}

/// Place a newly mapped window at the stored (or screen-centred) position.
pub(crate) fn center_popup_window(win: u32) {
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let screen = &conn.setup().roots[screen_num];
    let (sw, sh) = (
        screen.width_in_pixels as f32,
        screen.height_in_pixels as f32,
    );
    let (w, h) = default_window_size(sw, sh);
    move_resize_x11(
        win,
        ((sw - w) / 2.0).max(10.0) as i32,
        ((sh - h) / 2.0).max(10.0) as i32,
        w as u32,
        h as u32,
    );
}
