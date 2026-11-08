use std::mem::size_of;

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
            REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
            RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    core::{PCWSTR, w},
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APP_KEY: PCWSTR = w!(r"Software\tidal-discord-rpc");
const APP_NAME: PCWSTR = w!("TidalDiscordRpc");
const PRESENCE_ENABLED_VAL: PCWSTR = w!("PresenceEnabled");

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

pub(crate) fn load_presence_enabled() -> bool {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            APP_KEY,
            None,
            KEY_QUERY_VALUE,
            &raw mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return true; // Default to enabled
    }

    let mut val = 0u32;
    let mut val_len = size_of::<u32>() as u32;
    let mut val_type = REG_VALUE_TYPE::default();
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            PRESENCE_ENABLED_VAL,
            None,
            Some(&raw mut val_type),
            Some((&raw mut val).cast::<u8>()),
            Some(&raw mut val_len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if query_status == ERROR_SUCCESS && val_type == REG_DWORD {
        val != 0
    } else {
        true
    }
}

pub(crate) fn save_presence_enabled(enabled: bool) -> Result<()> {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            APP_KEY,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &raw mut hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("Failed to create/open app registry key: {status:?}");
    }

    let val: u32 = u32::from(enabled);
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts((&raw const val).cast::<u8>(), size_of::<u32>()) };
    let set_status =
        unsafe { RegSetValueExW(hkey, PRESENCE_ENABLED_VAL, None, REG_DWORD, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if set_status != ERROR_SUCCESS {
        anyhow::bail!("Failed to save presence enabled state: {set_status:?}");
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

    #[test]
    fn presence_enabled_persistence_roundtrip() {
        let original = load_presence_enabled();
        let target = !original;
        assert!(save_presence_enabled(target).is_ok());
        assert_eq!(load_presence_enabled(), target);
        assert!(save_presence_enabled(original).is_ok());
        assert_eq!(load_presence_enabled(), original);
    }
}
