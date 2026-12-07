use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, REG_VALUE_TYPE,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "QuickZhEn";

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

/// Encodes a Rust string as a NUL-terminated UTF-16 buffer for Win32 `*W` APIs.
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Formats an executable path wrapped in double quotes for the Windows Run registry key.
fn format_quoted_exe_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    format!("\"{trimmed}\"")
}

fn read_run_value() -> Option<String> {
    let subkey = to_wide_null(RUN_SUBKEY);
    let value_name = to_wide_null(VALUE_NAME);
    let mut hkey: HKEY = ptr::null_mut();

    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let _guard = RegKey(hkey);

    let mut val_type: REG_VALUE_TYPE = 0;
    let mut byte_len: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null(),
            &mut val_type,
            ptr::null_mut(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS || val_type != REG_SZ || byte_len < 2 {
        return None;
    }

    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = byte_len;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null(),
            &mut val_type,
            buf.as_mut_ptr() as *mut u8,
            &mut actual_bytes,
        )
    };
    if status != ERROR_SUCCESS || val_type != REG_SZ {
        return None;
    }

    let units = (actual_bytes as usize) / 2;
    let slice = &buf[..units.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

/// Returns `true` if `QuickZhEn` is registered under `HKCU\...\Run`.
pub fn is_enabled() -> bool {
    read_run_value().is_some_and(|v| !v.trim().is_empty())
}

/// Enables or disables launching QuickZhEn on Windows sign-in via HKCU Run registry key.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let subkey = to_wide_null(RUN_SUBKEY);
    let value_name = to_wide_null(VALUE_NAME);

    if enabled {
        let exe_path = std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable path: {e}"))?;
        let quoted = format_quoted_exe_path(&exe_path);
        let wide_data = to_wide_null(&quoted);
        let byte_len = std::mem::size_of_val(wide_data.as_slice()) as u32;

        let mut hkey: HKEY = ptr::null_mut();
        let status = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, subkey.as_ptr(), &mut hkey) };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to open/create Run registry key (Win32 error {status})"
            ));
        }
        let _guard = RegKey(hkey);

        let status = unsafe {
            RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide_data.as_ptr() as *const u8,
                byte_len,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to write autostart registry value (Win32 error {status})"
            ));
        }
        Ok(())
    } else {
        let mut hkey: HKEY = ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_WRITE,
                &mut hkey,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to open Run registry key for deletion (Win32 error {status})"
            ));
        }
        let _guard = RegKey(hkey);

        let status = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Failed to delete autostart registry value (Win32 error {status})"
            ));
        }
        Ok(())
    }
}

/// Ensures the HKCU Run registry entry matches `enabled` and points to the current executable.
pub fn sync_with_config(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe_path = std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable path: {e}"))?;
        let expected = format_quoted_exe_path(&exe_path);
        if read_run_value().as_deref() == Some(expected.as_str()) {
            return Ok(());
        }
        set_enabled(true)
    } else if is_enabled() {
        set_enabled(false)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn utf16_encoding_includes_null_terminator_and_unicode() {
        let encoded = to_wide_null("QuickZhEn中文");
        assert_eq!(*encoded.last().unwrap(), 0);
        assert_eq!(
            String::from_utf16(&encoded[..encoded.len() - 1]).unwrap(),
            "QuickZhEn中文"
        );
    }

    #[test]
    fn quotes_executable_paths_with_spaces_cleanly() {
        let path = PathBuf::from(r"C:\Program Files\QuickZhEn\quick-zh-en.exe");
        assert_eq!(
            format_quoted_exe_path(&path),
            r#""C:\Program Files\QuickZhEn\quick-zh-en.exe""#
        );
    }

    #[test]
    fn does_not_double_quote_already_quoted_paths() {
        let path = PathBuf::from(r#""C:\Tools\quick-zh-en.exe""#);
        assert_eq!(
            format_quoted_exe_path(&path),
            r#""C:\Tools\quick-zh-en.exe""#
        );
    }
}
