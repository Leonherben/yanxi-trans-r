use std::path::Path;

#[cfg(any(target_os = "linux", test))]
fn quote_desktop_exec_arg(arg: &str) -> String {
    // Escape Exec field-code markers (`%` -> `%%`) before argument quoting.
    let field_escaped = arg.replace('%', "%%");
    let needs_quotes = field_escaped.is_empty()
        || field_escaped.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '\\' | '$' | '`' | '>' | '<' | '~' | '|' | '&' | ';' | '*' | '?' | '#' | '(' | ')' | '='
                )
        });
    if !needs_quotes {
        return field_escaped;
    }
    let mut out = String::with_capacity(field_escaped.len() + 4);
    out.push('"');
    for ch in field_escaped.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "linux", test))]
fn escape_desktop_string_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn escape_desktop_exec_arg(arg: &str) -> String {
    escape_desktop_string_value(&quote_desktop_exec_arg(arg))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn format_desktop_entry(exe_path: &Path) -> String {
    let escaped_exe = escape_desktop_exec_arg(&exe_path.to_string_lossy());
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=言蹊翻译\n\
         Comment=超轻量跨平台划词翻译工具\n\
         Exec={escaped_exe} --hidden\n\
         Terminal=false\n\
         Categories=Utility;\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(any(windows, test))]
pub(crate) fn format_windows_run_command(exe_path: &Path) -> String {
    format!("\"{}\" --hidden", exe_path.to_string_lossy())
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};

    use super::format_desktop_entry;

    const DESKTOP_FILE_NAME: &str = "yanxi-trans.desktop";

    pub(crate) fn desktop_entry_path_from(config_dir: Option<&Path>) -> Option<PathBuf> {
        config_dir.map(|dir| dir.join("autostart").join(DESKTOP_FILE_NAME))
    }

    fn current_desktop_entry_path() -> Option<PathBuf> {
        let dir = dirs::config_dir()?;
        desktop_entry_path_from(Some(&dir))
    }

    pub(crate) fn is_desktop_entry_enabled(path: &Path) -> bool {
        let Ok(content) = fs::read_to_string(path) else {
            return false;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.eq_ignore_ascii_case("Hidden=true")
                || trimmed.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
            {
                return false;
            }
        }
        true
    }

    pub(crate) fn set_enabled_at(path: &Path, exe: &Path, enabled: bool) -> Result<(), String> {
        if enabled {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建自启目录失败: {e}"))?;
            }
            let content = format_desktop_entry(exe);
            fs::write(path, content).map_err(|e| format!("写入自启配置失败: {e}"))?;
        } else if let Err(e) = fs::remove_file(path) {
            if e.kind() != ErrorKind::NotFound {
                return Err(format!("移除自启配置失败: {e}"));
            }
        }
        Ok(())
    }

    pub(crate) fn is_enabled() -> bool {
        current_desktop_entry_path()
            .as_deref()
            .is_some_and(is_desktop_entry_enabled)
    }

    pub(crate) fn set_enabled(enabled: bool) -> Result<(), String> {
        let path = current_desktop_entry_path()
            .ok_or_else(|| "无法定位用户配置目录，无法设置开机自启".to_string())?;
        let exe = std::env::current_exe().map_err(|e| format!("无法读取当前程序路径: {e}"))?;
        set_enabled_at(&path, &exe, enabled)
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    use super::format_windows_run_command;

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE_NAME: &str = "YanxiTrans";

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    pub(crate) fn is_enabled() -> bool {
        let subkey = HSTRING::from(RUN_SUBKEY);
        let value = HSTRING::from(VALUE_NAME);
        let mut hkey = HKEY::default();
        let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, Some(0), KEY_QUERY_VALUE, &mut hkey) };
        if err != ERROR_SUCCESS {
            return false;
        }
        let guard = RegKeyGuard(hkey);
        let mut size = 0u32;
        let query_err = unsafe {
            RegQueryValueExW(guard.0, &value, None, None, None, Some(&mut size))
        };
        query_err == ERROR_SUCCESS && size > 2
    }

    pub(crate) fn set_enabled(enabled: bool) -> Result<(), String> {
        let subkey = HSTRING::from(RUN_SUBKEY);
        let value = HSTRING::from(VALUE_NAME);
        if enabled {
            let exe =
                std::env::current_exe().map_err(|e| format!("无法读取当前程序路径: {e}"))?;
            let cmd = format_windows_run_command(&exe);
            let bytes: Vec<u8> = cmd
                .encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect();

            let mut hkey = HKEY::default();
            let open_err = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &subkey,
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if open_err != ERROR_SUCCESS {
                return Err(format!("打开开机自启注册表失败: {}", open_err.0));
            }
            let guard = RegKeyGuard(hkey);
            let set_err = unsafe { RegSetValueExW(guard.0, &value, None, REG_SZ, Some(&bytes)) };
            if set_err != ERROR_SUCCESS {
                return Err(format!("写入开机自启注册表失败: {}", set_err.0));
            }
            Ok(())
        } else {
            let mut hkey = HKEY::default();
            let open_err =
                unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, Some(0), KEY_SET_VALUE, &mut hkey) };
            if open_err == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if open_err != ERROR_SUCCESS {
                return Err(format!("打开开机自启注册表失败: {}", open_err.0));
            }
            let guard = RegKeyGuard(hkey);
            let del_err = unsafe { RegDeleteValueW(guard.0, &value) };
            if del_err != ERROR_SUCCESS && del_err != ERROR_FILE_NOT_FOUND {
                return Err(format!("删除开机自启注册表失败: {}", del_err.0));
            }
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub(crate) fn is_enabled() -> bool {
        false
    }

    pub(crate) fn set_enabled(_enabled: bool) -> Result<(), String> {
        Err("当前平台暂不支持开机自启".into())
    }
}

pub(crate) fn is_enabled() -> bool {
    imp::is_enabled()
}

pub(crate) fn set_enabled(enabled: bool) -> Result<(), String> {
    imp::set_enabled(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn formats_desktop_entry_and_escapes_spaces_and_quotes() {
        let exe = PathBuf::from("/opt/My Apps/yanxi\"bin");
        let entry = format_desktop_entry(&exe);
        assert!(entry.contains("Type=Application"));
        assert!(entry.contains("Name=言蹊翻译"));
        assert!(entry.contains(r#"Exec="/opt/My Apps/yanxi\\"bin" --hidden"#));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true"));
    }

    #[test]
    fn escapes_desktop_exec_two_layer_field_codes_backslashes_and_quotes() {
        assert_eq!(escape_desktop_exec_arg("/usr/bin/yanxi"), "/usr/bin/yanxi");
        assert_eq!(
            escape_desktop_exec_arg("/opt/100%dir/yanxi %f"),
            r#""/opt/100%%dir/yanxi %%f""#
        );
        assert_eq!(
            escape_desktop_exec_arg(r#"/tmp/a\b"c$d/yanxi"#),
            r#""/tmp/a\\\\b\\"c\\$d/yanxi""#
        );
    }

    #[test]
    fn formats_windows_run_command_with_quotes_and_hidden_flag() {
        let exe = PathBuf::from(r"C:\Program Files\Yanxi\yanxi.exe");
        assert_eq!(
            format_windows_run_command(&exe),
            r#""C:\Program Files\Yanxi\yanxi.exe" --hidden"#
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_autostart_enable_check_and_disable_in_temp_dir() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_cfg = std::env::temp_dir().join(format!("yanxi-autostart-test-{stamp}"));
        let entry_path = imp::desktop_entry_path_from(Some(&temp_cfg)).unwrap();
        let fake_exe = PathBuf::from("/tmp/yanxi test/yanxi");

        assert!(!imp::is_desktop_entry_enabled(&entry_path));
        imp::set_enabled_at(&entry_path, &fake_exe, true).unwrap();
        assert!(imp::is_desktop_entry_enabled(&entry_path));

        let raw = std::fs::read_to_string(&entry_path).unwrap();
        assert!(raw.contains(r#"Exec="/tmp/yanxi test/yanxi" --hidden"#));

        imp::set_enabled_at(&entry_path, &fake_exe, false).unwrap();
        assert!(!imp::is_desktop_entry_enabled(&entry_path));
        imp::set_enabled_at(&entry_path, &fake_exe, false).unwrap();

        let _ = std::fs::remove_dir_all(&temp_cfg);
    }
}
