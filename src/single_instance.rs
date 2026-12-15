use std::io::Read;
use std::time::Duration;

const MAX_IPC_LINE_BYTES: usize = 256;
const IPC_READ_TIMEOUT: Duration = Duration::from_millis(1000);
#[cfg(unix)]
const IPC_WRITE_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcCommand {
    Activate,
    Toggle,
    TranslateSelection,
    TranslateClipboard,
    ShowHistory,
}

impl IpcCommand {
    pub fn as_wire(self) -> &'static [u8] {
        match self {
            Self::Activate => b"ACTIVATE\n",
            Self::Toggle => b"TOGGLE\n",
            Self::TranslateSelection => b"TRANSLATE_SELECTION\n",
            Self::TranslateClipboard => b"TRANSLATE_CLIPBOARD\n",
            Self::ShowHistory => b"SHOW_HISTORY\n",
        }
    }

    pub fn from_wire(bytes: &[u8]) -> Option<Self> {
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() {
            return None;
        }
        match trimmed {
            b"ACTIVATE" => Some(Self::Activate),
            b"TOGGLE" => Some(Self::Toggle),
            b"TRANSLATE_SELECTION" => Some(Self::TranslateSelection),
            b"TRANSLATE_CLIPBOARD" => Some(Self::TranslateClipboard),
            b"SHOW_HISTORY" => Some(Self::ShowHistory),
            _ => Some(Self::Activate),
        }
    }
}

/// Reads a single `\n`-delimited IPC command from `reader`, looping across short reads.
///
/// Preserves backward compatibility for complete legacy commands terminated by EOF without `\n`,
/// and rejects oversized frames exceeding `MAX_IPC_LINE_BYTES`.
pub(crate) fn read_framed_command<R: Read>(reader: &mut R) -> std::io::Result<Option<IpcCommand>> {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];

    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                // EOF reached before '\n': allow complete legacy commands without trailing newline.
                return Ok(IpcCommand::from_wire(&buf));
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    return Ok(IpcCommand::from_wire(&buf));
                }
                if buf.len() >= MAX_IPC_LINE_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "IPC command exceeded maximum frame size",
                    ));
                }
                buf.push(byte[0]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::{IPC_READ_TIMEOUT, IPC_WRITE_TIMEOUT, IpcCommand, read_framed_command};

    const LOCK_EX: std::ffi::c_int = 2;
    const LOCK_NB: std::ffi::c_int = 4;
    const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

    unsafe extern "C" {
        fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
    }

    fn try_flock_exclusive(file: &std::fs::File) -> std::io::Result<bool> {
        loop {
            // SAFETY: `file.as_raw_fd()` is a valid open file descriptor for the duration of the call.
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc == 0 {
                return Ok(true);
            }
            let err = std::io::Error::last_os_error();
            match err.kind() {
                std::io::ErrorKind::WouldBlock => return Ok(false),
                std::io::ErrorKind::Interrupted => continue,
                _ => return Err(err),
            }
        }
    }

    fn send_command_to_socket(
        socket_path: &Path,
        cmd: Option<IpcCommand>,
    ) -> std::io::Result<bool> {
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket_path) else {
            return Ok(false);
        };
        if let Some(cmd) = cmd {
            stream.set_write_timeout(Some(IPC_WRITE_TIMEOUT))?;
            stream.write_all(cmd.as_wire())?;
            stream.flush()?;
        }
        Ok(true)
    }

    pub struct SingleInstance {
        socket_path: PathBuf,
        _lock_file: Option<std::fs::File>,
        owns_socket: bool,
        _listener: Option<std::os::unix::net::UnixListener>,
    }

    pub enum InstanceCheck {
        Primary(SingleInstance),
        AlreadyRunning,
    }

    impl SingleInstance {
        pub fn check(
            app_name: &str,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            Self::check_with_command(app_name, IpcCommand::Activate)
        }

        pub fn check_with_command(
            app_name: &str,
            cmd: IpcCommand,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            Self::check_or_send(app_name, Some(cmd))
        }

        pub fn check_or_send(
            app_name: &str,
            cmd: Option<IpcCommand>,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    dirs::data_local_dir()
                        .unwrap_or_else(|| PathBuf::from("/tmp"))
                        .join("yanxi")
                });
            Self::check_or_send_in_dir(&runtime_dir, app_name, cmd)
        }

        pub(crate) fn check_or_send_in_dir(
            runtime_dir: &Path,
            app_name: &str,
            cmd: Option<IpcCommand>,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            let _ = std::fs::create_dir_all(runtime_dir);
            let socket_path = runtime_dir.join(format!("{app_name}.sock"));
            let lock_path = runtime_dir.join(format!("{app_name}.lock"));
            let deadline = Instant::now() + LOCK_WAIT_TIMEOUT;

            loop {
                let lock_file = std::fs::OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .open(&lock_path)?;

                if try_flock_exclusive(&lock_file)? {
                    if send_command_to_socket(&socket_path, cmd)? {
                        return Ok(InstanceCheck::AlreadyRunning);
                    }
                    let _ = std::fs::remove_file(&socket_path);
                    let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
                    listener.set_nonblocking(true)?;

                    return Ok(InstanceCheck::Primary(Self {
                        socket_path,
                        _lock_file: Some(lock_file),
                        owns_socket: true,
                        _listener: Some(listener),
                    }));
                }

                drop(lock_file);
                if send_command_to_socket(&socket_path, cmd)? {
                    return Ok(InstanceCheck::AlreadyRunning);
                }
                if Instant::now() >= deadline {
                    return Err("Timed out waiting for primary single-instance lock".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        pub fn listen_activations<F>(&mut self, on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
            self.listen_commands(move |_| on_activate());
        }

        pub fn listen_commands<F>(&mut self, on_command: F)
        where
            F: Fn(IpcCommand) + Send + 'static,
        {
            if let Some(listener) = self._listener.take() {
                std::thread::Builder::new()
                    .name("yanxi-ipc-listener".into())
                    .spawn(move || {
                        // 设置阻塞模式用于工作线程
                        let _ = listener.set_nonblocking(false);
                        for mut s in listener.incoming().flatten() {
                            let _ = s.set_read_timeout(Some(IPC_READ_TIMEOUT));
                            if let Ok(Some(cmd)) = read_framed_command(&mut s) {
                                on_command(cmd);
                            }
                        }
                    })
                    .expect("Failed to spawn IPC listener thread");
            }
        }
    }

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            if self.owns_socket {
                let _ = std::fs::remove_file(&self.socket_path);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::io::Read;
    use std::time::Instant;

    use sha2::{Digest, Sha256};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND,
        ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, ResetEvent, WaitForSingleObject,
    };
    use windows::core::{HSTRING, HRESULT};

    use super::{IPC_READ_TIMEOUT, IpcCommand, read_framed_command};

    struct OwnedHandle(HANDLE);

    // SAFETY: The wrapped Win32 handle is owned uniquely and moved to at most one listener thread.
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    pub struct SingleInstance {
        _mutex: OwnedHandle,
        pipe: Option<OwnedHandle>,
    }

    pub enum InstanceCheck {
        Primary(SingleInstance),
        AlreadyRunning,
    }

    fn scope_digest() -> String {
        let scope = std::env::var_os("XDG_RUNTIME_DIR")
            .or_else(|| dirs::data_local_dir().map(|p| p.into_os_string()))
            .or_else(|| std::env::var_os("USERNAME"))
            .unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(scope.to_string_lossy().as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        digest[..12].to_string()
    }

    fn scoped_pipe_name(app_name: &str) -> String {
        format!(r"\\.\pipe\yanxi-{app_name}-{}", scope_digest())
    }

    fn scoped_mutex_name(app_name: &str) -> String {
        format!(r"Local\yanxi-{app_name}-mutex-{}", scope_digest())
    }

    fn is_disconnect_hresult(code: HRESULT) -> bool {
        code == HRESULT::from_win32(ERROR_NO_DATA.0)
            || code == HRESULT::from_win32(ERROR_PIPE_NOT_CONNECTED.0)
            || code == HRESULT::from_win32(ERROR_BROKEN_PIPE.0)
    }

    fn try_send_pipe(pipe_wide: &HSTRING, cmd: Option<IpcCommand>) -> Result<(), String> {
        let access = FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0;
        let open = || unsafe {
            CreateFileW(
                pipe_wide,
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };

        let mut handle = None;
        for attempt in 0..5 {
            match open() {
                Ok(h) => {
                    handle = Some(h);
                    break;
                }
                Err(err) if err.code() == HRESULT::from_win32(ERROR_PIPE_BUSY.0) => {
                    unsafe {
                        let _ = WaitNamedPipeW(pipe_wide, 500);
                    }
                }
                Err(err)
                    if err.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
                        && attempt < 4 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(err) => {
                    return Err(format!("连接已运行实例命名管道失败: {err}"));
                }
            }
        }

        let guard = OwnedHandle(
            handle.ok_or_else(|| "连接已运行实例命名管道超时".to_string())?,
        );
        if let Some(cmd) = cmd {
            let wire = cmd.as_wire();
            let mut written = 0u32;
            unsafe {
                WriteFile(guard.0, Some(wire), Some(&mut written), None)
                    .map_err(|e| format!("写入 IPC 指令失败: {e}"))?;
                if written as usize != wire.len() {
                    return Err(format!(
                        "写入 IPC 指令不完整: 期望 {} 字节，实际写入 {} 字节",
                        wire.len(),
                        written
                    ));
                }
                let _ = FlushFileBuffers(guard.0);
            }
        }
        Ok(())
    }

    struct Win32PipeReader {
        pipe: HANDLE,
        event: HANDLE,
        deadline: Instant,
    }

    impl Read for Win32PipeReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(remaining) = self.deadline.checked_duration_since(Instant::now()) else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "IPC pipe read timed out",
                ));
            };
            let timeout_ms = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;

            unsafe {
                let _ = ResetEvent(self.event);
            }
            let mut ov = OVERLAPPED {
                hEvent: self.event,
                ..Default::default()
            };
            let mut read = 0u32;
            let res = unsafe { ReadFile(self.pipe, Some(buf), Some(&mut read), Some(&mut ov)) };
            match res {
                Ok(()) => Ok(read as usize),
                Err(err)
                    if err.code() == HRESULT::from_win32(ERROR_HANDLE_EOF.0)
                        || err.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0) =>
                {
                    Ok(0)
                }
                Err(err) if err.code() == HRESULT::from_win32(ERROR_IO_PENDING.0) => {
                    let wait = unsafe { WaitForSingleObject(self.event, timeout_ms) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        match unsafe { GetOverlappedResult(self.pipe, &ov, &mut transferred, false) }
                        {
                            Ok(()) => Ok(transferred as usize),
                            Err(ov_err)
                                if ov_err.code() == HRESULT::from_win32(ERROR_HANDLE_EOF.0)
                                    || ov_err.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0) =>
                            {
                                Ok(0)
                            }
                            Err(ov_err) => Err(std::io::Error::other(ov_err.to_string())),
                        }
                    } else {
                        unsafe {
                            let _ = CancelIoEx(self.pipe, Some(&ov));
                            let mut cancelled_bytes = 0u32;
                            let _ = GetOverlappedResult(self.pipe, &ov, &mut cancelled_bytes, true);
                        }
                        Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "IPC pipe read timed out",
                        ))
                    }
                }
                Err(err) => Err(std::io::Error::other(err.to_string())),
            }
        }
    }

    impl SingleInstance {
        pub fn check(
            app_name: &str,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            Self::check_with_command(app_name, IpcCommand::Activate)
        }

        pub fn check_with_command(
            app_name: &str,
            cmd: IpcCommand,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            Self::check_or_send(app_name, Some(cmd))
        }

        pub fn check_or_send(
            app_name: &str,
            cmd: Option<IpcCommand>,
        ) -> Result<InstanceCheck, Box<dyn std::error::Error + Send + Sync>> {
            let mutex_wide = HSTRING::from(scoped_mutex_name(app_name));
            let mutex_handle = unsafe { CreateMutexW(None, false, &mutex_wide) }
                .map_err(|e| format!("创建单实例互斥锁失败: {e}"))?;
            let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            let mutex_guard = OwnedHandle(mutex_handle);

            let pipe_wide = HSTRING::from(scoped_pipe_name(app_name));
            if already_exists {
                try_send_pipe(&pipe_wide, cmd)?;
                return Ok(InstanceCheck::AlreadyRunning);
            }

            let handle = unsafe {
                CreateNamedPipeW(
                    &pipe_wide,
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    1024,
                    1024,
                    0,
                    None,
                )
            };

            if handle.is_invalid() {
                let err = unsafe { GetLastError() };
                return Err(format!("创建 Windows 命名管道失败: {err:?}").into());
            }

            Ok(InstanceCheck::Primary(Self {
                _mutex: mutex_guard,
                pipe: Some(OwnedHandle(handle)),
            }))
        }

        pub fn listen_activations<F>(&mut self, on_activate: F)
        where
            F: Fn() + Send + 'static,
        {
            self.listen_commands(move |_| on_activate());
        }

        pub fn listen_commands<F>(&mut self, on_command: F)
        where
            F: Fn(IpcCommand) + Send + 'static,
        {
            if let Some(pipe) = self.pipe.take() {
                std::thread::Builder::new()
                    .name("yanxi-ipc-listener".into())
                    .spawn(move || {
                        let pipe = pipe;
                        let Ok(event_raw) = (unsafe { CreateEventW(None, true, false, None) }) else {
                            return;
                        };
                        let event = OwnedHandle(event_raw);

                        loop {
                            unsafe {
                                let _ = ResetEvent(event.0);
                            }
                            let mut ov = OVERLAPPED {
                                hEvent: event.0,
                                ..Default::default()
                            };
                            let connected = unsafe { ConnectNamedPipe(pipe.0, Some(&mut ov)) };
                            let is_connected = match connected {
                                Ok(()) => true,
                                Err(err)
                                    if err.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) =>
                                {
                                    true
                                }
                                Err(err) if err.code() == HRESULT::from_win32(ERROR_IO_PENDING.0) => {
                                    let wait = unsafe { WaitForSingleObject(event.0, INFINITE) };
                                    if wait != WAIT_OBJECT_0 {
                                        false
                                    } else {
                                        let mut bytes = 0u32;
                                        match unsafe {
                                            GetOverlappedResult(pipe.0, &ov, &mut bytes, false)
                                        } {
                                            Ok(()) => true,
                                            Err(ov_err) if is_disconnect_hresult(ov_err.code()) => {
                                                unsafe {
                                                    let _ = DisconnectNamedPipe(pipe.0);
                                                }
                                                continue;
                                            }
                                            Err(_) => false,
                                        }
                                    }
                                }
                                Err(err) if is_disconnect_hresult(err.code()) => {
                                    unsafe {
                                        let _ = DisconnectNamedPipe(pipe.0);
                                    }
                                    continue;
                                }
                                Err(_) => false,
                            };

                            if !is_connected {
                                break;
                            }

                            let mut reader = Win32PipeReader {
                                pipe: pipe.0,
                                event: event.0,
                                deadline: Instant::now() + IPC_READ_TIMEOUT,
                            };
                            if let Ok(Some(cmd)) = read_framed_command(&mut reader) {
                                on_command(cmd);
                            }

                            unsafe {
                                let _ = DisconnectNamedPipe(pipe.0);
                            }
                        }
                    })
                    .expect("Failed to spawn IPC listener thread");
            }
        }
    }
}

pub use platform::{InstanceCheck, SingleInstance};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct ChunkedReader<'a> {
        chunks: &'a [&'a [u8]],
        index: usize,
        offset: usize,
    }

    impl<'a> Read for ChunkedReader<'a> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while self.index < self.chunks.len() {
                let chunk = self.chunks[self.index];
                if self.offset < chunk.len() {
                    let n = buf.len().min(chunk.len() - self.offset);
                    buf[..n].copy_from_slice(&chunk[self.offset..self.offset + n]);
                    self.offset += n;
                    return Ok(n);
                }
                self.index += 1;
                self.offset = 0;
            }
            Ok(0)
        }
    }

    #[test]
    fn ipc_command_round_trips_wire_protocol() {
        for cmd in [
            IpcCommand::Activate,
            IpcCommand::Toggle,
            IpcCommand::TranslateSelection,
            IpcCommand::TranslateClipboard,
            IpcCommand::ShowHistory,
        ] {
            assert_eq!(IpcCommand::from_wire(cmd.as_wire()), Some(cmd));
        }
        assert_eq!(
            IpcCommand::from_wire(b"  TOGGLE\r\n "),
            Some(IpcCommand::Toggle)
        );
        assert_eq!(
            IpcCommand::from_wire(b"UNKNOWN_LEGACY_MSG\n"),
            Some(IpcCommand::Activate)
        );
        assert_eq!(IpcCommand::from_wire(b""), None);
        assert_eq!(IpcCommand::from_wire(b" \r\n "), None);
    }

    #[test]
    fn read_framed_command_handles_short_reads_and_legacy_eof() {
        let mut short_reader = ChunkedReader {
            chunks: &[b"TRANS", b"LATE_", b"SELEC", b"TION\n"],
            index: 0,
            offset: 0,
        };
        assert_eq!(
            read_framed_command(&mut short_reader).unwrap(),
            Some(IpcCommand::TranslateSelection)
        );

        let mut legacy_no_newline = Cursor::new(b"TOGGLE");
        assert_eq!(
            read_framed_command(&mut legacy_no_newline).unwrap(),
            Some(IpcCommand::Toggle)
        );

        let mut empty = Cursor::new(b"");
        assert_eq!(read_framed_command(&mut empty).unwrap(), None);

        let oversized = vec![b'A'; MAX_IPC_LINE_BYTES + 8];
        let mut oversized_reader = Cursor::new(oversized);
        assert!(read_framed_command(&mut oversized_reader).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_single_instance_serializes_concurrent_primary_race() {
        let dir = std::env::temp_dir().join(format!(
            "yanxi-single-instance-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let dir_c = dir.clone();
            let barrier_c = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier_c.wait();
                SingleInstance::check_or_send_in_dir(&dir_c, "yanxi-race", Some(IpcCommand::Toggle))
                    .unwrap()
            }));
        }

        let mut primaries = Vec::new();
        let mut already_running = 0usize;
        for h in handles {
            match h.join().unwrap() {
                InstanceCheck::Primary(inst) => primaries.push(inst),
                InstanceCheck::AlreadyRunning => already_running += 1,
            }
        }
        assert_eq!(primaries.len(), 1);
        assert_eq!(already_running, 5);
        assert!(dir.join("yanxi-race.sock").exists());

        drop(primaries);
        assert!(!dir.join("yanxi-race.sock").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
