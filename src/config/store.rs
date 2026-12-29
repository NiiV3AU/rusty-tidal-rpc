use std::{
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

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

use crate::{
    config::types::AppConfig,
    platform::branding::{
        LEGACY_REG_APP_KEYS, LEGACY_REG_AUTOSTART_VALS, REG_APP_KEY, REG_AUTOSTART_VAL,
    },
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const PRESENCE_ENABLED_VAL: PCWSTR = w!("PresenceEnabled");
const CONFIG_JSON_VAL: PCWSTR = w!("ConfigJson");
const PERSONALIZE_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
const SYSTEM_USES_LIGHT_THEME_VAL: PCWSTR = w!("SystemUsesLightTheme");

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

pub(crate) trait ConfigStore {
    fn load_config(&self) -> AppConfig;
    fn save_config(&self, config: &AppConfig) -> Result<()>;
    fn is_autostart_enabled(&self) -> bool;
    fn set_autostart(&self, enabled: bool) -> Result<()>;
    fn is_system_light_theme(&self) -> bool;
}

pub(crate) struct Win32RegistryStore;

impl ConfigStore for Win32RegistryStore {
    fn load_config(&self) -> AppConfig {
        if let Some(cfg) = try_load_config_in(REG_APP_KEY, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL) {
            return cfg;
        }
        for legacy_key in LEGACY_REG_APP_KEYS {
            if let Some(cfg) = try_load_config_in(legacy_key, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL)
            {
                return cfg;
            }
        }
        AppConfig::default()
    }

    fn save_config(&self, config: &AppConfig) -> Result<()> {
        save_config_in(REG_APP_KEY, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL, config)
    }

    fn is_autostart_enabled(&self) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        is_autostart_enabled_in(RUN_KEY, REG_AUTOSTART_VAL, &exe)
    }

    fn set_autostart(&self, enabled: bool) -> Result<()> {
        let exe = std::env::current_exe()?;
        let res = set_autostart_in(RUN_KEY, REG_AUTOSTART_VAL, &exe, enabled);
        if res.is_ok() {
            for legacy_val in LEGACY_REG_AUTOSTART_VALS {
                let _ = delete_reg_value_in(RUN_KEY, legacy_val);
            }
        }
        res
    }

    fn is_system_light_theme(&self) -> bool {
        is_system_light_theme_in(PERSONALIZE_KEY, SYSTEM_USES_LIGHT_THEME_VAL)
    }
}

fn normalize_autostart_command(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix('"')
        && let Some(end_quote) = after_open.find('"')
    {
        return PathBuf::from(&after_open[..end_quote]);
    }
    PathBuf::from(trimmed)
}

fn autostart_matches_exe(stored_raw: &str, current_exe: &Path) -> bool {
    let stored = normalize_autostart_command(stored_raw);
    stored
        .to_string_lossy()
        .eq_ignore_ascii_case(&current_exe.to_string_lossy())
}

/// Points an existing autostart entry at the running executable, which keeps autostart working
/// after an update changed the file name or folder. Returns whether the entry was changed.
fn repoint_autostart_in(subkey: PCWSTR, value_name: PCWSTR, current_exe: &Path) -> Result<bool> {
    let Some(stored) = read_reg_sz_in(subkey, value_name) else {
        return Ok(false);
    };
    if autostart_matches_exe(&stored, current_exe) {
        return Ok(false);
    }
    set_autostart_in(subkey, value_name, current_exe, true)?;
    Ok(true)
}

fn read_reg_sz_in(subkey: PCWSTR, value_name: PCWSTR) -> Option<String> {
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
        return None;
    }
    let hkey = RegKey(raw_hkey);
    read_reg_sz(hkey.0, value_name)
}

fn is_autostart_enabled_in(subkey: PCWSTR, value_name: PCWSTR, current_exe: &Path) -> bool {
    read_reg_sz_in(subkey, value_name)
        .is_some_and(|stored| autostart_matches_exe(&stored, current_exe))
}

fn delete_reg_value_in(subkey: PCWSTR, value_name: PCWSTR) -> Result<()> {
    let mut raw_hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            KEY_SET_VALUE,
            &raw mut raw_hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Ok(());
    }
    let hkey = RegKey(raw_hkey);
    let del_status = unsafe { RegDeleteValueW(hkey.0, value_name) };
    if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        anyhow::bail!("Failed to delete registry value: {del_status:?}");
    }
}

fn set_autostart_in(
    subkey: PCWSTR,
    value_name: PCWSTR,
    current_exe: &Path,
    enabled: bool,
) -> Result<()> {
    let wide = if enabled {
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

fn try_load_presence_enabled_in(subkey: PCWSTR, value_name: PCWSTR) -> Option<bool> {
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
        return None;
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
        Some(val != 0)
    } else {
        None
    }
}

fn write_reg_dword(hkey: HKEY, value_name: PCWSTR, val: u32) -> Result<()> {
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts((&raw const val).cast::<u8>(), size_of::<u32>()) };
    let set_status = unsafe { RegSetValueExW(hkey, value_name, None, REG_DWORD, Some(bytes)) };
    if set_status != ERROR_SUCCESS {
        anyhow::bail!("Failed to save registry DWORD: {set_status:?}");
    }
    Ok(())
}

fn decode_reg_sz_u16(raw_u16: &[u16], byte_len: u32) -> Option<String> {
    if !byte_len.is_multiple_of(size_of::<u16>() as u32) {
        return None;
    }
    let count = (byte_len as usize) / size_of::<u16>();
    let mut slice = raw_u16.get(..count)?;
    while let Some((&0, rest)) = slice.split_last() {
        slice = rest;
    }
    String::from_utf16(slice).ok()
}

fn read_reg_sz(hkey: HKEY, value_name: PCWSTR) -> Option<String> {
    const MAX_CONFIG_BYTES: u32 = 64 * 1024;
    let mut val_type = REG_VALUE_TYPE::default();
    let mut data_len = 0u32;
    let query_len_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&raw mut val_type),
            None,
            Some(&raw mut data_len),
        )
    };
    if query_len_status != ERROR_SUCCESS
        || val_type != REG_SZ
        || data_len < size_of::<u16>() as u32
        || data_len > MAX_CONFIG_BYTES
        || !data_len.is_multiple_of(size_of::<u16>() as u32)
    {
        return None;
    }

    let u16_count = (data_len as usize).div_ceil(size_of::<u16>());
    let mut u16_buf = vec![0u16; u16_count];
    let mut buf_bytes = (u16_buf.len() * size_of::<u16>()) as u32;
    let query_data_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&raw mut val_type),
            Some(u16_buf.as_mut_ptr().cast::<u8>()),
            Some(&raw mut buf_bytes),
        )
    };
    if query_data_status != ERROR_SUCCESS || val_type != REG_SZ {
        return None;
    }

    decode_reg_sz_u16(&u16_buf, buf_bytes)
}

fn try_load_config_in(
    subkey: PCWSTR,
    json_val_name: PCWSTR,
    legacy_enabled_val: PCWSTR,
) -> Option<AppConfig> {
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
    if status == ERROR_SUCCESS {
        let hkey = RegKey(raw_hkey);
        if let Some(json_str) = read_reg_sz(hkey.0, json_val_name)
            && let Some(config) = AppConfig::from_json(&json_str)
        {
            return Some(config);
        }
    }

    try_load_presence_enabled_in(subkey, legacy_enabled_val).map(|presence_enabled| AppConfig {
        presence_enabled,
        ..AppConfig::default()
    })
}

fn save_config_in(
    subkey: PCWSTR,
    json_val_name: PCWSTR,
    legacy_enabled_val: PCWSTR,
    config: &AppConfig,
) -> Result<()> {
    let sanitized = config.clone().sanitized();
    let json = serde_json::to_string(&sanitized)?;
    let mut wide: Vec<u16> = json.encode_utf16().collect();
    wide.push(0);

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

    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>())
    };
    let set_status = unsafe { RegSetValueExW(hkey.0, json_val_name, None, REG_SZ, Some(bytes)) };
    if set_status != ERROR_SUCCESS {
        anyhow::bail!("Failed to save config JSON: {set_status:?}");
    }

    write_reg_dword(
        hkey.0,
        legacy_enabled_val,
        u32::from(sanitized.presence_enabled),
    )?;

    Ok(())
}

fn is_system_light_theme_in(subkey: PCWSTR, value_name: PCWSTR) -> bool {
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

    query_status == ERROR_SUCCESS && val_type == REG_DWORD && val != 0
}

pub(crate) fn is_system_light_theme() -> bool {
    Win32RegistryStore.is_system_light_theme()
}

/// Whether this app has stored settings under its own registry key before.
pub(crate) fn has_saved_config() -> bool {
    try_load_config_in(REG_APP_KEY, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL).is_some()
}

pub(crate) fn repoint_autostart() -> Result<bool> {
    repoint_autostart_in(RUN_KEY, REG_AUTOSTART_VAL, &std::env::current_exe()?)
}

pub(crate) fn is_autostart_enabled() -> bool {
    Win32RegistryStore.is_autostart_enabled()
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    Win32RegistryStore.set_autostart(enabled)
}

pub(crate) fn load_config() -> AppConfig {
    Win32RegistryStore.load_config()
}

pub(crate) fn save_config(config: &AppConfig) -> Result<()> {
    Win32RegistryStore.save_config(config)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use windows::Win32::System::Registry::RegDeleteKeyW;

    use super::*;
    use crate::config::types::{ArtworkProvider, PauseBehavior, ProviderRule, StatusDisplayMode};

    struct MemoryConfigStore {
        state: Mutex<MemoryState>,
        exe_path: PathBuf,
    }

    #[derive(Default)]
    struct MemoryState {
        config_json: Option<String>,
        legacy_presence: Option<bool>,
        autostart_cmd: Option<String>,
        light_theme: bool,
    }

    impl MemoryConfigStore {
        fn new(exe_path: PathBuf) -> Self {
            Self {
                state: Mutex::new(MemoryState::default()),
                exe_path,
            }
        }

        fn with_legacy_presence(self, enabled: bool) -> Self {
            self.state.lock().expect("lock").legacy_presence = Some(enabled);
            self
        }

        fn with_light_theme(self, light: bool) -> Self {
            self.state.lock().expect("lock").light_theme = light;
            self
        }
    }

    impl ConfigStore for MemoryConfigStore {
        fn load_config(&self) -> AppConfig {
            let state = self.state.lock().expect("lock");
            let json = state.config_json.clone();
            let legacy = state.legacy_presence;
            drop(state);

            if let Some(json) = json
                && let Some(config) = AppConfig::from_json(&json)
            {
                return config;
            }
            if let Some(presence_enabled) = legacy {
                return AppConfig {
                    presence_enabled,
                    ..AppConfig::default()
                };
            }
            AppConfig::default()
        }

        fn save_config(&self, config: &AppConfig) -> Result<()> {
            let sanitized = config.clone().sanitized();
            let json = serde_json::to_string(&sanitized)?;
            let mut state = self.state.lock().expect("lock");
            state.config_json = Some(json);
            state.legacy_presence = Some(sanitized.presence_enabled);
            drop(state);
            Ok(())
        }

        fn is_autostart_enabled(&self) -> bool {
            let state = self.state.lock().expect("lock");
            state
                .autostart_cmd
                .as_deref()
                .is_some_and(|raw| autostart_matches_exe(raw, &self.exe_path))
        }

        fn set_autostart(&self, enabled: bool) -> Result<()> {
            let cmd = enabled.then(|| format!("\"{}\"", self.exe_path.to_string_lossy()));
            let mut state = self.state.lock().expect("lock");
            state.autostart_cmd = cmd;
            drop(state);
            Ok(())
        }

        fn is_system_light_theme(&self) -> bool {
            self.state.lock().expect("lock").light_theme
        }
    }

    #[test]
    fn autostart_toggle_roundtrip() {
        let store = MemoryConfigStore::new(PathBuf::from(r"C:\Apps\rusty-tidal-rpc.exe"));

        assert!(!store.is_autostart_enabled());
        assert!(store.set_autostart(true).is_ok());
        assert!(store.is_autostart_enabled());
        assert!(store.set_autostart(false).is_ok());
        assert!(!store.is_autostart_enabled());
    }

    #[test]
    fn autostart_rejects_mismatched_executable_path() {
        let exe = Path::new(r"C:\Apps\rusty-tidal-rpc.exe");
        assert!(autostart_matches_exe(
            r#""c:\apps\rusty-tidal-rpc.exe""#,
            exe
        ));
        assert!(autostart_matches_exe(r"C:\Apps\rusty-tidal-rpc.exe", exe));
        assert!(!autostart_matches_exe(
            r#""C:\Old\tidal-rpc-rust.exe""#,
            exe
        ));
        assert!(!autostart_matches_exe("", exe));
    }

    #[test]
    fn autostart_entry_follows_the_running_executable() {
        const TEST_KEY: PCWSTR = w!(r"Software\rusty-tidal-rpc-test-autostart");
        let old_exe = Path::new(r"C:\Downloads\rusty-tidal-rpc-old.exe");
        let new_exe = Path::new(r"C:\Tools\rusty-tidal-rpc.exe");

        assert!(!repoint_autostart_in(TEST_KEY, REG_AUTOSTART_VAL, new_exe).expect("no entry"));
        assert!(!is_autostart_enabled_in(
            TEST_KEY,
            REG_AUTOSTART_VAL,
            new_exe
        ));

        set_autostart_in(TEST_KEY, REG_AUTOSTART_VAL, old_exe, true).expect("enable");
        assert!(repoint_autostart_in(TEST_KEY, REG_AUTOSTART_VAL, new_exe).expect("repoint"));
        assert!(is_autostart_enabled_in(
            TEST_KEY,
            REG_AUTOSTART_VAL,
            new_exe
        ));
        assert!(!repoint_autostart_in(TEST_KEY, REG_AUTOSTART_VAL, new_exe).expect("unchanged"));

        assert_eq!(
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, TEST_KEY) },
            ERROR_SUCCESS
        );
    }

    #[test]
    fn presence_enabled_persistence_roundtrip() {
        let store = MemoryConfigStore::new(PathBuf::from("app.exe")).with_legacy_presence(false);

        assert!(!store.load_config().presence_enabled);
        let updated = AppConfig {
            presence_enabled: true,
            ..AppConfig::default()
        };
        assert!(store.save_config(&updated).is_ok());
        assert!(store.load_config().presence_enabled);
    }

    #[test]
    fn config_json_roundtrip() {
        let store = MemoryConfigStore::new(PathBuf::from("app.exe"));

        let default_loaded = store.load_config();
        assert_eq!(default_loaded, AppConfig::default());

        let custom = AppConfig {
            presence_enabled: false,
            custom_country_code: Some("gb".to_string()),
            artwork_providers: [
                ProviderRule {
                    provider: ArtworkProvider::Deezer,
                    enabled: true,
                },
                ProviderRule {
                    provider: ArtworkProvider::Tidal,
                    enabled: false,
                },
                ProviderRule {
                    provider: ArtworkProvider::Itunes,
                    enabled: true,
                },
            ],
            pause_behavior: PauseBehavior::ClearOnPause,
            status_display: StatusDisplayMode::AppName,
            show_listen_button: false,
            link_track_metadata: true,
            show_timestamps: false,
            discord_app_id: Some("123456789012345678".to_string()),
            tidal_client_id: Some("client-id-1234".to_string()),
            tidal_client_secret: Some(crate::config::Secret::new("top-secret-value")),
            diagnostic_logging: true,
        };

        assert!(store.save_config(&custom).is_ok());

        let loaded = store.load_config();
        assert_eq!(loaded, custom.sanitized());
        assert_eq!(loaded.custom_country_code.as_deref(), Some("GB"));
        assert!(!loaded.presence_enabled);
        assert!(!loaded.show_listen_button);
        assert!(loaded.link_track_metadata);
        assert!(!loaded.show_timestamps);
        assert_eq!(loaded.discord_app_id.as_deref(), Some("123456789012345678"));
        assert!(loaded.diagnostic_logging);
        assert_eq!(
            store.state.lock().expect("lock").legacy_presence,
            Some(false)
        );
    }

    #[test]
    fn system_light_theme_detection_roundtrip() {
        let dark_store = MemoryConfigStore::new(PathBuf::from("app.exe")).with_light_theme(false);
        assert!(!dark_store.is_system_light_theme());

        let light_store = MemoryConfigStore::new(PathBuf::from("app.exe")).with_light_theme(true);
        assert!(light_store.is_system_light_theme());
    }

    #[test]
    fn decode_reg_sz_u16_rejects_odd_byte_length_and_strips_nuls() {
        let encoded: Vec<u16> = "{}\0\0".encode_utf16().collect();
        assert_eq!(decode_reg_sz_u16(&encoded, 8).as_deref(), Some("{}"));
        assert_eq!(decode_reg_sz_u16(&encoded, 5), None);
        assert_eq!(decode_reg_sz_u16(&encoded, 12), None);
    }
}
