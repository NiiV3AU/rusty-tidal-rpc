use std::mem::size_of;

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey,
            RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    core::{PCWSTR, w},
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APP_NAME: PCWSTR = w!("TidalDiscordRpc");

pub(crate) fn is_autostart_enabled() -> bool {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            KEY_QUERY_VALUE,
            &raw mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }

    let mut data_len = 0u32;
    let query_status =
        unsafe { RegQueryValueExW(hkey, APP_NAME, None, None, None, Some(&raw mut data_len)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    query_status == ERROR_SUCCESS && data_len > 0
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            KEY_SET_VALUE,
            &raw mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("Failed to open Run registry key: {status:?}");
    }

    let result = if enabled {
        let current_exe = std::env::current_exe()?;
        let exe_str = current_exe.to_string_lossy();
        let quoted_cmd = format!("\"{exe_str}\"");
        let wide: Vec<u16> = quoted_cmd
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>())
        };
        unsafe { RegSetValueExW(hkey, APP_NAME, None, REG_SZ, Some(bytes)) }
    } else {
        let del_status = unsafe { RegDeleteValueW(hkey, APP_NAME) };
        if del_status == ERROR_FILE_NOT_FOUND {
            ERROR_SUCCESS
        } else {
            del_status
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if result != ERROR_SUCCESS {
        anyhow::bail!("Failed to set autostart registry value: {result:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_toggle_roundtrip() {
        let initial = is_autostart_enabled();
        assert!(set_autostart(!initial).is_ok());
        assert_eq!(is_autostart_enabled(), !initial);
        assert!(set_autostart(initial).is_ok());
        assert_eq!(is_autostart_enabled(), initial);
    }
}
