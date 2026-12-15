use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use x11rb::connection::Connection;
use x11rb::protocol::xfixes;
use x11rb::protocol::xinput;
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::rust_connection::{DefaultStream, PollMode, Stream};
use x11rb::utils::RawFdContainer;

use super::{
    AutoSelectionGate, SelectionBlockReason, SelectionCapture, SelectionDedup, SelectionEvent,
    SelectionListener, sanitize_selection_text,
};

/// x11rb's default poll can wait indefinitely. This stream bounds handshake,
/// property replies, and flushing as well as the selection notification itself.
struct DeadlineStream {
    inner: DefaultStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn check_deadline(&self) -> std::io::Result<()> {
        if Instant::now() >= self.deadline {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "X11 selection deadline",
            ))
        } else {
            Ok(())
        }
    }
}

impl Stream for DeadlineStream {
    fn poll(&self, _mode: PollMode) -> std::io::Result<()> {
        self.check_deadline()?;
        // Stream::poll explicitly permits spurious readiness. The read/write
        // calls remain nonblocking, so sleeping briefly avoids a busy loop.
        std::thread::sleep(Duration::from_millis(2));
        self.check_deadline()
    }

    fn read(&self, buf: &mut [u8], fds: &mut Vec<RawFdContainer>) -> std::io::Result<usize> {
        self.check_deadline()?;
        self.inner.read(buf, fds)
    }

    fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> std::io::Result<usize> {
        self.check_deadline()?;
        self.inner.write(buf, fds)
    }
}

/// Linux's std UnixStream::connect has no timeout. Create a nonblocking socket
/// so even a full X server listen backlog cannot stall the hotkey thread.
fn connect_local_deadline(path: &str, deadline: Instant) -> Option<std::os::unix::net::UnixStream> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    #[repr(C)]
    struct UnixAddress {
        family: u16,
        path: [u8; 108],
    }
    unsafe extern "C" {
        #[link_name = "socket"]
        fn socket_raw(domain: i32, kind: i32, protocol: i32) -> i32;
        #[link_name = "connect"]
        fn connect_raw(fd: i32, address: *const UnixAddress, len: u32) -> i32;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 108 || bytes.contains(&0) {
        return None;
    }
    let mut address = UnixAddress {
        family: 1,
        path: [0; 108],
    }; // AF_UNIX
    address.path[..bytes.len()].copy_from_slice(bytes);
    // Linux SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC; no shared fd ownership.
    let fd = unsafe { socket_raw(1, 1 | 0x800 | 0x80000, 0) };
    if fd < 0 {
        return None;
    }
    // SAFETY: socket returned a newly owned valid fd, transferred exactly once.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    while Instant::now() < deadline {
        // SAFETY: address has Linux sockaddr_un layout and its length includes
        // the initialized, NUL-terminated path; fd stays alive through the call.
        let result =
            unsafe { connect_raw(owned.as_raw_fd(), &address, (2 + bytes.len() + 1) as u32) };
        if result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(106) {
            return Some(std::os::unix::net::UnixStream::from(owned)); // EISCONN
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(4 | 11 | 114 | 115) => std::thread::sleep(Duration::from_millis(2)),
            _ => return None,
        }
    }
    None
}

/// Bounded ICCCM `INCR` incremental selection receiver shared by hotkey capture and auto-selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IncrStep {
    Pending,
    Complete(Vec<u8>),
    TooLong,
}

#[derive(Debug)]
pub(crate) struct IncrReceiver {
    buffer: Vec<u8>,
    max_bytes: usize,
    deadline: Instant,
}

impl IncrReceiver {
    pub(crate) fn new(max_bytes: usize, deadline: Instant) -> Self {
        Self {
            buffer: Vec::new(),
            max_bytes,
            deadline,
        }
    }

    pub(crate) fn is_expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(crate) fn push_chunk(&mut self, bytes: &[u8], bytes_after: u32) -> IncrStep {
        if bytes_after > 0 || self.buffer.len().saturating_add(bytes.len()) > self.max_bytes {
            return IncrStep::TooLong;
        }
        if bytes.is_empty() {
            return IncrStep::Complete(std::mem::take(&mut self.buffer));
        }
        self.buffer.extend_from_slice(bytes);
        IncrStep::Pending
    }
}

fn decode_selection_bytes(bytes: Vec<u8>, is_utf8: bool) -> Result<String, &'static str> {
    if is_utf8 {
        String::from_utf8(bytes).map_err(|_| "选区内容 UTF-8 解码失败")
    } else {
        Ok(bytes.into_iter().map(char::from).collect())
    }
}

#[derive(Debug)]
struct PendingSelectionRequest {
    _generation: u64,
    _owner: u32,
    property: u32,
    pos: (i32, i32),
    incr: Option<IncrReceiver>,
}

fn should_accept_selection_notify(
    pending: &PendingSelectionRequest,
    notify: &xproto::SelectionNotifyEvent,
    expected_requestor: u32,
    expected_selection: u32,
    expected_target: u32,
) -> bool {
    if notify.requestor != expected_requestor
        || notify.selection != expected_selection
        || notify.target != expected_target
    {
        return false;
    }
    if notify.property == 0 {
        pending.incr.is_none()
    } else {
        notify.property == pending.property
    }
}

/// Direct PRIMARY conversion avoids arboard's unspecified blocking timeout.
/// No helper threads, processes, or CLIPBOARD requests are created.
pub fn get_current_selection() -> SelectionCapture {
    get_current_selection_with_cancel(&|| false)
}

/// Cancellable PRIMARY selection capture for Linux X11/XWayland.
pub fn get_current_selection_with_cancel(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> SelectionCapture {
    use x11rb::reexports::x11rb_protocol::{parse_display, xauth};
    if is_cancelled() {
        return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    let display = match parse_display::parse_display(None) {
        Ok(d) => d,
        Err(_) => return SelectionCapture::Failed("无法连接 X11 显示服务".into()),
    };
    let screen_num = usize::from(display.screen);
    // Only Unix sockets and numeric TCP addresses: avoid unbounded DNS/connect.
    let mut connected = None;
    for addr in display.connect_instruction() {
        if is_cancelled() {
            return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
        }
        if Instant::now() >= deadline {
            return SelectionCapture::TimedOut;
        }
        let candidate = match addr {
            parse_display::ConnectAddress::Socket(path) => connect_local_deadline(&path, deadline)
                .and_then(|stream| DefaultStream::from_unix_stream(stream).ok()),
            parse_display::ConnectAddress::Hostname(host, port) => {
                let ip = if host == "localhost" {
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                } else {
                    match host.parse::<std::net::IpAddr>() {
                        Ok(ip) => ip,
                        Err(_) => continue,
                    }
                };
                let socket = std::net::SocketAddr::new(ip, port);
                let timeout = deadline.saturating_duration_since(Instant::now());
                std::net::TcpStream::connect_timeout(&socket, timeout)
                    .ok()
                    .and_then(|stream| DefaultStream::from_tcp_stream(stream).ok())
            }
            _ => None,
        };
        if let Some(value) = candidate {
            connected = Some(value);
            break;
        }
    }
    let Some((inner, (family, address))) = connected else {
        return if Instant::now() >= deadline {
            SelectionCapture::TimedOut
        } else {
            SelectionCapture::Failed("连接 X11 选区服务失败".into())
        };
    };
    let (auth_name, auth_data) = xauth::get_auth(family, &address, display.display)
        .ok()
        .flatten()
        .unwrap_or_default();
    let conn = match RustConnection::connect_to_stream_with_auth_info(
        DeadlineStream { inner, deadline },
        screen_num,
        auth_name,
        auth_data,
    ) {
        Ok(c) => c,
        Err(_) => {
            return if Instant::now() >= deadline {
                SelectionCapture::TimedOut
            } else {
                SelectionCapture::Failed("建立 X11 选区连接失败".into())
            };
        }
    };
    let root = conn.setup().roots[screen_num].root;
    let Ok(window) = conn.generate_id() else {
        return SelectionCapture::Failed("创建 X11 选区辅助窗口失败".into());
    };
    let mut win_aux = CreateWindowAux::new();
    win_aux.event_mask = Some(EventMask::PROPERTY_CHANGE);
    if conn
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &win_aux,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok())
        .is_none()
    {
        return SelectionCapture::Failed("初始化 X11 选区辅助窗口失败".into());
    }
    // Dropping this private connection destroys its auxiliary window even on timeout.
    let primary = u32::from(AtomEnum::PRIMARY);
    let owner = match conn
        .get_selection_owner(primary)
        .ok()
        .and_then(|c| c.reply().ok())
    {
        Some(reply) => reply.owner,
        None => {
            return if Instant::now() >= deadline {
                SelectionCapture::TimedOut
            } else {
                SelectionCapture::Failed("查询 X11 选区归属失败".into())
            };
        }
    };
    if owner == 0 {
        return SelectionCapture::Empty;
    }
    let Some(utf8) = conn
        .intern_atom(false, b"UTF8_STRING")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
    else {
        return SelectionCapture::Failed("获取 X11 UTF8_STRING 原子失败".into());
    };
    let Some(property) = conn
        .intern_atom(false, b"YANXI_CURRENT_SELECTION")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
    else {
        return SelectionCapture::Failed("获取 X11 选区属性原子失败".into());
    };
    let incr_atom = conn
        .intern_atom(false, b"INCR")
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
        .unwrap_or(0);
    for target in [utf8, u32::from(AtomEnum::STRING)] {
        if is_cancelled() {
            return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
        }
        if conn
            .convert_selection(window, primary, target, property, x11rb::CURRENT_TIME)
            .is_err()
            || conn.flush().is_err()
        {
            return SelectionCapture::Failed("请求 X11 选区转换失败".into());
        }
        let mut active_incr: Option<IncrReceiver> = None;
        let limit = (super::MAX_SELECTION_CHARS + 1) * 4;
        while Instant::now() < deadline {
            if is_cancelled() {
                return SelectionCapture::Blocked(SelectionBlockReason::Cancelled);
            }
            match conn.poll_for_event() {
                Ok(Some(x11rb::protocol::Event::SelectionNotify(event)))
                    if active_incr.is_none()
                        && event.requestor == window
                        && event.selection == primary
                        && event.target == target =>
                {
                    if event.property == 0 {
                        break;
                    }
                    // Read enough to let the validator report >MAX_SELECTION_CHARS, never truncate
                    // an oversized property into apparently valid input.
                    let Some(reply) = conn
                        .get_property(
                            true,
                            window,
                            property,
                            AtomEnum::ANY,
                            0,
                            limit.div_ceil(4) as u32,
                        )
                        .ok()
                        .and_then(|c| c.reply().ok())
                    else {
                        return SelectionCapture::Failed("读取 X11 选区属性失败".into());
                    };
                    if incr_atom != 0 && reply.type_ == incr_atom {
                        // ICCCM INCR: get_property(delete=true) already deleted the property to
                        // acknowledge and request the first chunk. Never decode the length integer.
                        active_incr = Some(IncrReceiver::new(limit, deadline));
                        continue;
                    }
                    if reply.format != 8 || reply.type_ != target {
                        return SelectionCapture::Empty;
                    }
                    if reply.bytes_after > 0 {
                        return SelectionCapture::TooLong;
                    }
                    let text = match decode_selection_bytes(reply.value, target == utf8) {
                        Ok(s) => s,
                        Err(msg) => return SelectionCapture::Failed(msg.into()),
                    };
                    if text.chars().count() > super::MAX_SELECTION_CHARS {
                        return SelectionCapture::TooLong;
                    }
                    return if text.trim().is_empty() {
                        SelectionCapture::Empty
                    } else {
                        SelectionCapture::Selected(text)
                    };
                }
                Ok(Some(x11rb::protocol::Event::PropertyNotify(ev)))
                    if ev.window == window
                        && ev.atom == property
                        && ev.state == xproto::Property::NEW_VALUE =>
                {
                    if let Some(incr) = active_incr.as_mut() {
                        let Some(reply) = conn
                            .get_property(
                                true,
                                window,
                                property,
                                AtomEnum::ANY,
                                0,
                                limit.div_ceil(4) as u32,
                            )
                            .ok()
                            .and_then(|c| c.reply().ok())
                        else {
                            return SelectionCapture::Failed("读取 X11 INCR 选区块失败".into());
                        };
                        match incr.push_chunk(&reply.value, reply.bytes_after) {
                            IncrStep::Pending => {}
                            IncrStep::TooLong => return SelectionCapture::TooLong,
                            IncrStep::Complete(bytes) => {
                                let text = match decode_selection_bytes(bytes, target == utf8) {
                                    Ok(s) => s,
                                    Err(msg) => return SelectionCapture::Failed(msg.into()),
                                };
                                if text.chars().count() > super::MAX_SELECTION_CHARS {
                                    return SelectionCapture::TooLong;
                                }
                                return if text.trim().is_empty() {
                                    SelectionCapture::Empty
                                } else {
                                    SelectionCapture::Selected(text)
                                };
                            }
                        }
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => return SelectionCapture::Failed("轮询 X11 选区事件失败".into()),
            }
        }
    }
    if Instant::now() >= deadline {
        SelectionCapture::TimedOut
    } else {
        SelectionCapture::Empty
    }
}

pub struct LinuxX11SelectionListener {
    debounce_ms: u64,
    min_length: usize,
    max_length: usize,
    _auto_selection_gate: Arc<AutoSelectionGate>,
    is_running: Arc<AtomicBool>,
}

impl LinuxX11SelectionListener {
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
            _auto_selection_gate: auto_selection_gate,
            is_running: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl SelectionListener for LinuxX11SelectionListener {
    fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    fn stop(&self) {
        self.is_running.store(false, Ordering::SeqCst);
    }

    fn start(
        &self,
        tx: UnboundedSender<SelectionEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.is_running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let is_running = Arc::clone(&self.is_running);
        let debounce_ms = self.debounce_ms;
        let min_length = self.min_length;
        let max_length = self.max_length;

        std::thread::Builder::new()
            .name("yanxi-x11-selection".into())
            .spawn(move || {
                let (conn, screen_num) = match RustConnection::connect(None) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("[Yanxi X11] 无法连接至 X11 显示服务: {e}");
                        is_running.store(false, Ordering::SeqCst);
                        return;
                    }
                };

                let screen = &conn.setup().roots[screen_num];
                let root = screen.root;

                // 协商 XFixes 扩展 (5.0)
                if let Err(e) = xfixes::query_version(&conn, 5, 0).map_err(|e| e.to_string()) {
                    eprintln!("[Yanxi X11] 无法查询 XFixes 扩展: {e}");
                    is_running.store(false, Ordering::SeqCst);
                    return;
                }

                // 创建未映射的隐藏接收窗口
                let dummy_window = match conn.generate_id() {
                    Ok(id) => id,
                    Err(e) => {
                        eprintln!("[Yanxi X11] 生成窗口 ID 失败: {e}");
                        is_running.store(false, Ordering::SeqCst);
                        return;
                    }
                };

                let mut aux = CreateWindowAux::new();
                aux.event_mask = Some(EventMask::PROPERTY_CHANGE);

                if let Err(e) = conn.create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    dummy_window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    0,
                    &aux,
                ) {
                    eprintln!("[Yanxi X11] 创建辅助窗口失败: {e}");
                    is_running.store(false, Ordering::SeqCst);
                    return;
                }

                let primary_atom: u32 = AtomEnum::PRIMARY.into();
                let utf8_atom = conn
                    .intern_atom(false, b"UTF8_STRING")
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.atom)
                    .unwrap_or(AtomEnum::STRING.into());
                let incr_atom = conn
                    .intern_atom(false, b"INCR")
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.atom)
                    .unwrap_or(0);
                let prop_slots: Vec<u32> = (0..8)
                    .filter_map(|i| {
                        let name = format!("YANXI_SELECTION_{i}");
                        conn.intern_atom(false, name.as_bytes())
                            .ok()
                            .and_then(|c| c.reply().ok())
                            .map(|r| r.atom)
                    })
                    .collect();
                let fallback_prop = conn
                    .intern_atom(false, b"YANXI_SELECTION")
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.atom)
                    .unwrap_or(utf8_atom);

                // 通过 XFixes 监听 PRIMARY 选区变动
                let selection_mask = xfixes::SelectionEventMask::SET_SELECTION_OWNER
                    | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE;

                if let Err(e) = xfixes::select_selection_input(
                    &conn,
                    dummy_window,
                    primary_atom,
                    selection_mask,
                ) {
                    eprintln!("[Yanxi X11] 注册 XFixes 选区监听失败: {e}");
                    is_running.store(false, Ordering::SeqCst);
                    return;
                }

                // 被动监听根窗口原始鼠标按键释放，用于未固定弹窗的外部点击自动收起（零指针抓取）
                let xinput_ready = xinput::xi_query_version(&conn, 2, 0)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some()
                    && xinput::xi_select_events(
                        &conn,
                        root,
                        &[xinput::EventMask {
                            deviceid: 1, // XIAllMasterDevices
                            mask: vec![
                                xinput::XIEventMask::RAW_BUTTON_PRESS
                                    | xinput::XIEventMask::RAW_BUTTON_RELEASE,
                            ],
                        }],
                    )
                    .is_ok();
                if !xinput_ready {
                    eprintln!("[Yanxi X11] XInput2 被动鼠标监听不可用，将仅保留失焦自动收起");
                }

                let _ = conn.flush();
                println!("[Yanxi X11] 🎯 X11 选区监听线程启动完成");

                let mut pending: Option<PendingSelectionRequest> = None;
                let mut request_gen: u64 = 0;
                let mut dedup = SelectionDedup::default();
                let mut last_button_press: Option<(u32, (i32, i32))> = None;
                let max_bytes = (max_length.saturating_add(1)).saturating_mul(4);

                while is_running.load(Ordering::SeqCst) {
                    if pending
                        .as_ref()
                        .and_then(|req| req.incr.as_ref())
                        .is_some_and(|incr| incr.is_expired(Instant::now()))
                    {
                        if let Some(req) = pending.take() {
                            let _ = conn.delete_property(dummy_window, req.property);
                            let _ = conn.flush();
                        }
                    }

                    let event = match conn.poll_for_event() {
                        Ok(Some(ev)) => ev,
                        Ok(None) => {
                            std::thread::sleep(Duration::from_millis(20));
                            continue;
                        }
                        Err(e) => {
                            eprintln!("[Yanxi X11] X11 事件循环异常中断: {e}");
                            break;
                        }
                    };

                    match event {
                        x11rb::protocol::Event::XfixesSelectionNotify(notify) => {
                            if notify.selection == primary_atom {
                                if notify.owner == 0 {
                                    // 选区被释放清空 (例如点击了空白区域取消选区)
                                    let pos = xproto::query_pointer(&conn, root)
                                        .ok()
                                        .and_then(|c| c.reply().ok())
                                        .map(|p| (p.root_x as i32, p.root_y as i32))
                                        .unwrap_or((0, 0));
                                    dedup.clear();
                                    if let Some(old) = pending.take() {
                                        let _ = conn.delete_property(dummy_window, old.property);
                                        let _ = conn.flush();
                                    }
                                    let _ = tx.send(SelectionEvent::Cleared { pos });
                                } else {
                                    // 用户划词产生了新的选区
                                    if debounce_ms > 0 {
                                        let deadline = std::time::Instant::now()
                                            + Duration::from_millis(debounce_ms);
                                        while std::time::Instant::now() < deadline
                                            && is_running.load(Ordering::SeqCst)
                                        {
                                            std::thread::sleep(Duration::from_millis(10));
                                        }
                                    }

                                    // 智能消抖：检测鼠标左键是否仍在按住状态（即处于连续拖拽中）
                                    for _ in 0..10 {
                                        if !is_running.load(Ordering::SeqCst) {
                                            break;
                                        }
                                        if let Some(reply) = xproto::query_pointer(&conn, root)
                                            .ok()
                                            .and_then(|c| c.reply().ok())
                                        {
                                            if !reply.mask.contains(KeyButMask::BUTTON1) {
                                                break;
                                            }
                                        }
                                        std::thread::sleep(Duration::from_millis(30));
                                    }

                                    // 获取当前鼠标绝对坐标
                                    let pos = xproto::query_pointer(&conn, root)
                                        .ok()
                                        .and_then(|c| c.reply().ok())
                                        .map(|p| (p.root_x as i32, p.root_y as i32))
                                        .unwrap_or((0, 0));

                                    request_gen = request_gen.wrapping_add(1);
                                    let prop = if prop_slots.is_empty() {
                                        fallback_prop
                                    } else {
                                        prop_slots[(request_gen as usize) % prop_slots.len()]
                                    };
                                    if let Some(old) = pending.take() {
                                        let _ = conn.delete_property(dummy_window, old.property);
                                    }
                                    let _ = conn.delete_property(dummy_window, prop);
                                    pending = Some(PendingSelectionRequest {
                                        _generation: request_gen,
                                        _owner: notify.owner,
                                        property: prop,
                                        pos,
                                        incr: None,
                                    });

                                    // 请求转换选区数据至 UTF8_STRING
                                    let _ = conn.convert_selection(
                                        dummy_window,
                                        primary_atom,
                                        utf8_atom,
                                        prop,
                                        x11rb::CURRENT_TIME,
                                    );
                                    let _ = conn.flush();
                                }
                            }
                        }
                        x11rb::protocol::Event::SelectionNotify(notify) => {
                            let matches = pending.as_ref().is_some_and(|req| {
                                should_accept_selection_notify(
                                    req,
                                    &notify,
                                    dummy_window,
                                    primary_atom,
                                    utf8_atom,
                                )
                            });
                            if matches {
                                if notify.property == 0 {
                                    pending = None;
                                } else if let Some(reply) = conn
                                    .get_property(
                                        true, // 读取后自动清理 property
                                        dummy_window,
                                        notify.property,
                                        AtomEnum::ANY,
                                        0,
                                        max_bytes.div_ceil(4) as u32,
                                    )
                                    .ok()
                                    .and_then(|c| c.reply().ok())
                                {
                                    if incr_atom != 0 && reply.type_ == incr_atom {
                                        if let Some(req) = pending.as_mut() {
                                            req.incr = Some(IncrReceiver::new(
                                                max_bytes,
                                                Instant::now() + Duration::from_millis(1500),
                                            ));
                                        }
                                    } else {
                                        let pos = pending.take().map(|r| r.pos).unwrap_or((0, 0));
                                        if reply.bytes_after == 0
                                            && reply.format == 8
                                            && reply.type_ == utf8_atom
                                        {
                                            let text = String::from_utf8_lossy(&reply.value);
                                            if let Some(clean) = sanitize_selection_text(
                                                &text,
                                                min_length,
                                                max_length,
                                            ) {
                                                if dedup.accept(&clean, Instant::now()) {
                                                    let _ = tx.send(SelectionEvent::Selected {
                                                        text: clean,
                                                        pos,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    pending = None;
                                }
                            }
                        }
                        x11rb::protocol::Event::PropertyNotify(ev) => {
                            if ev.window == dummy_window && ev.state == xproto::Property::NEW_VALUE
                            {
                                let matches_incr = pending.as_ref().is_some_and(|req| {
                                    req.property == ev.atom && req.incr.is_some()
                                });
                                if matches_incr {
                                    let prop = ev.atom;
                                    if let Some(reply) = conn
                                        .get_property(
                                            true,
                                            dummy_window,
                                            prop,
                                            AtomEnum::ANY,
                                            0,
                                            max_bytes.div_ceil(4) as u32,
                                        )
                                        .ok()
                                        .and_then(|c| c.reply().ok())
                                    {
                                        let step = pending
                                            .as_mut()
                                            .and_then(|req| req.incr.as_mut())
                                            .map(|incr| {
                                                incr.push_chunk(&reply.value, reply.bytes_after)
                                            });
                                        match step {
                                            Some(IncrStep::Pending) => {}
                                            Some(IncrStep::TooLong) | None => {
                                                pending = None;
                                            }
                                            Some(IncrStep::Complete(bytes)) => {
                                                let pos =
                                                    pending.take().map(|r| r.pos).unwrap_or((0, 0));
                                                let text = String::from_utf8_lossy(&bytes);
                                                if let Some(clean) = sanitize_selection_text(
                                                    &text,
                                                    min_length,
                                                    max_length,
                                                ) {
                                                    if dedup.accept(&clean, Instant::now()) {
                                                        let _ = tx.send(SelectionEvent::Selected {
                                                            text: clean,
                                                            pos,
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        pending = None;
                                    }
                                }
                            }
                        }
                        x11rb::protocol::Event::XinputRawButtonPress(ev) => {
                            if matches!(ev.detail, 1..=3) {
                                if let Some(pos) = xproto::query_pointer(&conn, root)
                                    .ok()
                                    .and_then(|c| c.reply().ok())
                                    .map(|p| (p.root_x as i32, p.root_y as i32))
                                {
                                    last_button_press = Some((ev.detail, pos));
                                }
                            }
                        }
                        x11rb::protocol::Event::XinputRawButtonRelease(ev) => {
                            if matches!(ev.detail, 1..=3) {
                                if let Some(pos) = xproto::query_pointer(&conn, root)
                                    .ok()
                                    .and_then(|c| c.reply().ok())
                                    .map(|p| (p.root_x as i32, p.root_y as i32))
                                {
                                    let is_click = match last_button_press.take() {
                                        Some((btn, down)) if btn == ev.detail => {
                                            (pos.0 - down.0).abs() < 6
                                                && (pos.1 - down.1).abs() < 6
                                        }
                                        _ => true,
                                    };
                                    if is_click {
                                        let _ = tx.send(SelectionEvent::OutsideClick { pos });
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let _ = conn.destroy_window(dummy_window);
                let _ = conn.flush();
                is_running.store(false, Ordering::SeqCst);
            })
            .inspect_err(|_| {
                self.is_running.store(false, Ordering::SeqCst);
            })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incr_receiver_assembles_chunks_and_terminates_on_zero_length() {
        let mut incr = IncrReceiver::new(64, Instant::now() + Duration::from_secs(5));
        assert_eq!(incr.push_chunk(b"Hello, ", 0), IncrStep::Pending);
        assert_eq!(incr.push_chunk("世界!".as_bytes(), 0), IncrStep::Pending);
        let assembled = match incr.push_chunk(&[], 0) {
            IncrStep::Complete(bytes) => bytes,
            other => panic!("expected Complete, got {other:?}"),
        };
        assert_eq!(decode_selection_bytes(assembled, true).unwrap(), "Hello, 世界!");
    }

    #[test]
    fn incr_receiver_enforces_byte_limit_and_bytes_after() {
        let mut incr = IncrReceiver::new(8, Instant::now() + Duration::from_secs(5));
        assert_eq!(incr.push_chunk(b"12345", 0), IncrStep::Pending);
        assert_eq!(incr.push_chunk(b"6789", 0), IncrStep::TooLong);

        let mut incr2 = IncrReceiver::new(64, Instant::now() + Duration::from_secs(5));
        assert_eq!(incr2.push_chunk(b"1234", 4), IncrStep::TooLong);
    }

    #[test]
    fn selection_notify_rejects_stale_property_slot_mismatch() {
        let pending = PendingSelectionRequest {
            _generation: 2,
            _owner: 200,
            property: 902,
            pos: (300, 400),
            incr: None,
        };
        let stale_notify = xproto::SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: 0,
            requestor: 10,
            selection: 1,
            target: 2,
            property: 901,
        };
        assert!(!should_accept_selection_notify(&pending, &stale_notify, 10, 1, 2));

        let current_notify = xproto::SelectionNotifyEvent {
            property: 902,
            ..stale_notify
        };
        assert!(should_accept_selection_notify(&pending, &current_notify, 10, 1, 2));
    }

    #[test]
    #[ignore = "requires the synthetic PRIMARY owner from verify_desktop.py"]
    fn reads_synthetic_primary_fixture() {
        let started = Instant::now();
        assert_eq!(
            get_current_selection(),
            SelectionCapture::Selected("Hello world".into())
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
