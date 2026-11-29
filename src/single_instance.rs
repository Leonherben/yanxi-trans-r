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

#[cfg(unix)]
mod platform {
    use std::path::PathBuf;

    use super::IpcCommand;

    pub struct SingleInstance {
        socket_path: PathBuf,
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

            let _ = std::fs::create_dir_all(&runtime_dir);
            let socket_path = runtime_dir.join(format!("{app_name}.sock"));

            // 1. 尝试连接已存在的 Socket
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&socket_path) {
                if let Some(cmd) = cmd {
                    use std::io::Write;
                    let _ = stream.write_all(cmd.as_wire());
                }
                return Ok(InstanceCheck::AlreadyRunning);
            }

            // 2. 若连接失败，可能残留了旧文件的死锁，清理后绑定
            let _ = std::fs::remove_file(&socket_path);
            let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
            listener.set_nonblocking(true)?;

            Ok(InstanceCheck::Primary(Self {
                socket_path,
                _listener: Some(listener),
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
            if let Some(listener) = self._listener.take() {
                std::thread::Builder::new()
                    .name("yanxi-ipc-listener".into())
                    .spawn(move || {
                        use std::io::Read;
                        // 设置阻塞模式用于工作线程
                        let _ = listener.set_nonblocking(false);
                        for mut s in listener.incoming().flatten() {
                            let mut buf = [0u8; 128];
                            if let Ok(n) = s.read(&mut buf) {
                                if let Some(cmd) = IpcCommand::from_wire(&buf[..n]) {
                                    on_command(cmd);
                                }
                            }
                        }
                    })
                    .expect("Failed to spawn IPC listener thread");
            }
        }
    }

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

#[cfg(windows)]
mod platform {
    use sha2::{Digest, Sha256};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::core::{HSTRING, HRESULT};

    use super::IpcCommand;

    struct PipeHandle(HANDLE);

    // SAFETY: The wrapped Win32 named pipe handle is owned uniquely by SingleInstance
    // and moved to at most one listener thread.
    unsafe impl Send for PipeHandle {}

    impl Drop for PipeHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    pub struct SingleInstance {
        handle: Option<PipeHandle>,
    }

    pub enum InstanceCheck {
        Primary(SingleInstance),
        AlreadyRunning,
    }

    fn scoped_pipe_name(app_name: &str) -> String {
        let scope = std::env::var_os("XDG_RUNTIME_DIR")
            .or_else(|| dirs::data_local_dir().map(|p| p.into_os_string()))
            .or_else(|| std::env::var_os("USERNAME"))
            .unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(scope.to_string_lossy().as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        format!(r"\\.\pipe\yanxi-{app_name}-{}", &digest[..12])
    }

    fn try_send_pipe(pipe_wide: &HSTRING, cmd: Option<IpcCommand>) -> Result<bool, windows::core::Error> {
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

        let handle = match open() {
            Ok(h) => h,
            Err(err) if err.code() == HRESULT::from_win32(ERROR_PIPE_BUSY.0) => {
                unsafe {
                    let _ = WaitNamedPipeW(pipe_wide, 500);
                }
                match open() {
                    Ok(h) => h,
                    Err(retry_err)
                        if retry_err.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) =>
                    {
                        return Ok(false);
                    }
                    Err(retry_err) => return Err(retry_err),
                }
            }
            Err(err) if err.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => {
                return Ok(false);
            }
            Err(err) => return Err(err),
        };

        let guard = PipeHandle(handle);
        if let Some(cmd) = cmd {
            let mut written = 0u32;
            unsafe {
                let _ = WriteFile(guard.0, Some(cmd.as_wire()), Some(&mut written), None);
                let _ = FlushFileBuffers(guard.0);
            }
        }
        Ok(true)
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
            let pipe_wide = HSTRING::from(scoped_pipe_name(app_name));

            if try_send_pipe(&pipe_wide, cmd)? {
                return Ok(InstanceCheck::AlreadyRunning);
            }

            let handle = unsafe {
                CreateNamedPipeW(
                    &pipe_wide,
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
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
                if err == ERROR_ACCESS_DENIED && try_send_pipe(&pipe_wide, cmd)? {
                    return Ok(InstanceCheck::AlreadyRunning);
                }
                return Err(format!("创建 Windows 命名管道失败: {err:?}").into());
            }

            Ok(InstanceCheck::Primary(Self {
                handle: Some(PipeHandle(handle)),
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
            if let Some(handle) = self.handle.take() {
                std::thread::Builder::new()
                    .name("yanxi-ipc-listener".into())
                    .spawn(move || {
                        let pipe = handle;
                        loop {
                            let connected = unsafe { ConnectNamedPipe(pipe.0, None) };
                            match connected {
                                Ok(()) => {}
                                Err(err)
                                    if err.code()
                                        == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => {}
                                Err(_) => break,
                            }

                            let mut buf = [0u8; 128];
                            let mut read = 0u32;
                            let ok = unsafe {
                                ReadFile(pipe.0, Some(&mut buf), Some(&mut read), None).is_ok()
                            };
                            if ok && read > 0 {
                                if let Some(cmd) = IpcCommand::from_wire(&buf[..read as usize]) {
                                    on_command(cmd);
                                }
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
}
