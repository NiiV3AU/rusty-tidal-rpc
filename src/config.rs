use std::{mem::size_of, os::windows::ffi::OsStrExt};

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

#[derive(Debug)]
struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn is_autostart_enabled_in(subkey: PCWSTR, value_name: PCWSTR) -> bool {
    let mut raw_hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            KEY_QUERY_VALUE,
            &raw mut raw_hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let hkey = RegKey(raw_hkey);

    let mut val_type = REG_VALUE_TYPE::default();
    let mut data_len = 0u32;
    let query_status = unsafe {
        RegQueryValueExW(
            hkey.0,
            value_name,
            None,
            Some(&raw mut val_type),
            None,
            Some(&raw mut data_len),
        )
    };
    query_status == ERROR_SUCCESS && val_type == REG_SZ && data_len > (size_of::<u16>() as u32)
}

fn set_autostart_in(subkey: PCWSTR, value_name: PCWSTR, enabled: bool) -> Result<()> {
    let wide = if enabled {
        let current_exe = std::env::current_exe()?;
        let mut wide = Vec::new();
        wide.push(u16::from(b'"'));
        wide.extend(current_exe.as_os_str().encode_wide());
        wide.push(u16::from(b'"'));
        wide.push(0);
        Some(wide)
    } else {
        None
    };

    let mut raw_hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &raw mut raw_hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("Failed to create/open registry key: {status:?}");
    }
    let hkey = RegKey(raw_hkey);

    let result = if let Some(wide) = wide {
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>())
        };
        unsafe { RegSetValueExW(hkey.0, value_name, None, REG_SZ, Some(bytes)) }
    } else {
        let del_status = unsafe { RegDeleteValueW(hkey.0, value_name) };
        if del_status == ERROR_FILE_NOT_FOUND {
            ERROR_SUCCESS
        } else {
            del_status
        }
    };

    if result != ERROR_SUCCESS {
        anyhow::bail!("Failed to set autostart registry value: {result:?}");
    }
    Ok(())
}

fn load_presence_enabled_in(subkey: PCWSTR, value_name: PCWSTR) -> bool {
    let mut raw_hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            KEY_QUERY_VALUE,
            &raw mut raw_hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return true; // Default to enabled
    }
    let hkey = RegKey(raw_hkey);

    let mut val = 0u32;
    let mut val_len = size_of::<u32>() as u32;
    let mut val_type = REG_VALUE_TYPE::default();
    let query_status = unsafe {
        RegQueryValueExW(
            hkey.0,
            value_name,
            None,
            Some(&raw mut val_type),
            Some((&raw mut val).cast::<u8>()),
            Some(&raw mut val_len),
        )
    };

    if query_status == ERROR_SUCCESS && val_type == REG_DWORD {
        val != 0
    } else {
        true
    }
}

fn save_presence_enabled_in(subkey: PCWSTR, value_name: PCWSTR, enabled: bool) -> Result<()> {
    let mut raw_hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &raw mut raw_hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("Failed to create/open app registry key: {status:?}");
    }
    let hkey = RegKey(raw_hkey);

    let val: u32 = u32::from(enabled);
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts((&raw const val).cast::<u8>(), size_of::<u32>()) };
    let set_status = unsafe { RegSetValueExW(hkey.0, value_name, None, REG_DWORD, Some(bytes)) };

    if set_status != ERROR_SUCCESS {
        anyhow::bail!("Failed to save presence enabled state: {set_status:?}");
    }
    Ok(())
}

pub(crate) fn is_autostart_enabled() -> bool {
    is_autostart_enabled_in(RUN_KEY, APP_NAME)
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    set_autostart_in(RUN_KEY, APP_NAME, enabled)
}

pub(crate) fn load_presence_enabled() -> bool {
    load_presence_enabled_in(APP_KEY, PRESENCE_ENABLED_VAL)
}

pub(crate) fn save_presence_enabled(enabled: bool) -> Result<()> {
    save_presence_enabled_in(APP_KEY, PRESENCE_ENABLED_VAL, enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::RegDeleteKeyW;

    const TEST_PARENT_KEY: PCWSTR = w!(r"Software\tidal-discord-rpc\Tests");
    const AUTOSTART_TEST_KEY: PCWSTR = w!(r"Software\tidal-discord-rpc\Tests\Autostart");
    const PRESENCE_TEST_KEY: PCWSTR = w!(r"Software\tidal-discord-rpc\Tests\Presence");
    const AUTOSTART_TEST_VAL: PCWSTR = w!("AutostartTestVal");
    const PRESENCE_TEST_VAL: PCWSTR = w!("PresenceEnabledTestVal");

    fn cleanup_test_key(subkey: PCWSTR, value_name: PCWSTR) {
        let mut raw_hkey = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                None,
                KEY_SET_VALUE,
                &raw mut raw_hkey,
            )
        } == ERROR_SUCCESS
        {
            let hkey = RegKey(raw_hkey);
            unsafe {
                let _ = RegDeleteValueW(hkey.0, value_name);
            }
        }
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, subkey);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, TEST_PARENT_KEY);
        }
    }

    #[test]
    fn autostart_toggle_roundtrip() {
        cleanup_test_key(AUTOSTART_TEST_KEY, AUTOSTART_TEST_VAL);

        assert!(!is_autostart_enabled_in(
            AUTOSTART_TEST_KEY,
            AUTOSTART_TEST_VAL
        ));
        assert!(set_autostart_in(AUTOSTART_TEST_KEY, AUTOSTART_TEST_VAL, true).is_ok());
        assert!(is_autostart_enabled_in(
            AUTOSTART_TEST_KEY,
            AUTOSTART_TEST_VAL
        ));
        assert!(set_autostart_in(AUTOSTART_TEST_KEY, AUTOSTART_TEST_VAL, false).is_ok());
        assert!(!is_autostart_enabled_in(
            AUTOSTART_TEST_KEY,
            AUTOSTART_TEST_VAL
        ));

        cleanup_test_key(AUTOSTART_TEST_KEY, AUTOSTART_TEST_VAL);
    }

    #[test]
    fn presence_enabled_persistence_roundtrip() {
        cleanup_test_key(PRESENCE_TEST_KEY, PRESENCE_TEST_VAL);

        assert!(load_presence_enabled_in(
            PRESENCE_TEST_KEY,
            PRESENCE_TEST_VAL
        ));
        assert!(save_presence_enabled_in(PRESENCE_TEST_KEY, PRESENCE_TEST_VAL, false).is_ok());
        assert!(!load_presence_enabled_in(
            PRESENCE_TEST_KEY,
            PRESENCE_TEST_VAL
        ));
        assert!(save_presence_enabled_in(PRESENCE_TEST_KEY, PRESENCE_TEST_VAL, true).is_ok());
        assert!(load_presence_enabled_in(
            PRESENCE_TEST_KEY,
            PRESENCE_TEST_VAL
        ));

        cleanup_test_key(PRESENCE_TEST_KEY, PRESENCE_TEST_VAL);
    }
}
