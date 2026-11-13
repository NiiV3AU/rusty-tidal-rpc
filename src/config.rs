use std::{mem::size_of, os::windows::ffi::OsStrExt};

use anyhow::Result;
use serde::{Deserialize, Serialize};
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
const CONFIG_JSON_VAL: PCWSTR = w!("ConfigJson");
const PERSONALIZE_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
const SYSTEM_USES_LIGHT_THEME_VAL: PCWSTR = w!("SystemUsesLightTheme");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ArtworkProvider {
    Tidal,
    Deezer,
    Itunes,
}

impl ArtworkProvider {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Tidal => "TIDAL Catalog",
            Self::Deezer => "Deezer API",
            Self::Itunes => "Apple Music",
        }
    }

    #[allow(dead_code)]
    pub(crate) const fn short_badge(self) -> &'static str {
        match self {
            Self::Tidal => "TIDAL",
            Self::Deezer => "Deezer",
            Self::Itunes => "Apple Music",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProviderRule {
    pub(crate) provider: ArtworkProvider,
    pub(crate) enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PauseBehavior {
    #[default]
    ShowPausedTimestamp,
    ClearOnPause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StatusDisplayMode {
    #[default]
    TrackTitle,
    ArtistName,
    AppName,
}

impl StatusDisplayMode {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::TrackTitle => Self::ArtistName,
            Self::ArtistName => Self::AppName,
            Self::AppName => Self::TrackTitle,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::TrackTitle => "Song Title",
            Self::ArtistName => "Artist Name",
            Self::AppName => "App Name (TIDAL)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppConfig {
    pub(crate) presence_enabled: bool,
    pub(crate) custom_country_code: Option<String>,
    pub(crate) artwork_providers: [ProviderRule; 3],
    pub(crate) pause_behavior: PauseBehavior,
    pub(crate) status_display: StatusDisplayMode,
    pub(crate) show_listen_button: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            presence_enabled: true,
            custom_country_code: None,
            artwork_providers: [
                ProviderRule {
                    provider: ArtworkProvider::Tidal,
                    enabled: true,
                },
                ProviderRule {
                    provider: ArtworkProvider::Deezer,
                    enabled: true,
                },
                ProviderRule {
                    provider: ArtworkProvider::Itunes,
                    enabled: true,
                },
            ],
            pause_behavior: PauseBehavior::ShowPausedTimestamp,
            status_display: StatusDisplayMode::TrackTitle,
            show_listen_button: true,
        }
    }
}

pub(crate) fn is_valid_country_code(code: &str) -> bool {
    code.len() == 2
        && code.chars().all(|c| c.is_ascii_alphabetic())
        && !code.eq_ignore_ascii_case("ZZ")
}

impl AppConfig {
    pub(crate) fn sanitized(mut self) -> Self {
        self.custom_country_code = self
            .custom_country_code
            .map(|code| code.trim().to_ascii_uppercase())
            .filter(|upper| is_valid_country_code(upper));

        let has_tidal = self
            .artwork_providers
            .iter()
            .any(|r| r.provider == ArtworkProvider::Tidal);
        let has_deezer = self
            .artwork_providers
            .iter()
            .any(|r| r.provider == ArtworkProvider::Deezer);
        let has_itunes = self
            .artwork_providers
            .iter()
            .any(|r| r.provider == ArtworkProvider::Itunes);
        if !(has_tidal && has_deezer && has_itunes) {
            self.artwork_providers = Self::default().artwork_providers;
        }

        self
    }

    pub(crate) fn enabled_providers(&self) -> Vec<ArtworkProvider> {
        self.artwork_providers
            .iter()
            .filter(|rule| rule.enabled)
            .map(|rule| rule.provider)
            .collect()
    }

    pub(crate) const fn swap_providers(&mut self, idx_a: usize, idx_b: usize) {
        if idx_a < 3 && idx_b < 3 {
            self.artwork_providers.swap(idx_a, idx_b);
        }
    }
}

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

fn write_reg_dword(hkey: HKEY, value_name: PCWSTR, val: u32) -> Result<()> {
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts((&raw const val).cast::<u8>(), size_of::<u32>()) };
    let set_status = unsafe { RegSetValueExW(hkey, value_name, None, REG_DWORD, Some(bytes)) };
    if set_status != ERROR_SUCCESS {
        anyhow::bail!("Failed to save registry DWORD: {set_status:?}");
    }
    Ok(())
}

#[cfg(test)]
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
    write_reg_dword(hkey.0, value_name, u32::from(enabled))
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

fn load_config_in(subkey: PCWSTR, json_val_name: PCWSTR, legacy_enabled_val: PCWSTR) -> AppConfig {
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
            && let Ok(cfg) = serde_json::from_str::<AppConfig>(&json_str)
        {
            return cfg.sanitized();
        }
    }

    AppConfig {
        presence_enabled: load_presence_enabled_in(subkey, legacy_enabled_val),
        ..AppConfig::default()
    }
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
    is_system_light_theme_in(PERSONALIZE_KEY, SYSTEM_USES_LIGHT_THEME_VAL)
}

pub(crate) fn is_autostart_enabled() -> bool {
    is_autostart_enabled_in(RUN_KEY, APP_NAME)
}

pub(crate) fn set_autostart(enabled: bool) -> Result<()> {
    set_autostart_in(RUN_KEY, APP_NAME, enabled)
}

pub(crate) fn load_config() -> AppConfig {
    load_config_in(APP_KEY, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL)
}

pub(crate) fn save_config(config: &AppConfig) -> Result<()> {
    save_config_in(APP_KEY, CONFIG_JSON_VAL, PRESENCE_ENABLED_VAL, config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::RegDeleteKeyW;

    const AUTOSTART_TEST_VAL: PCWSTR = w!("AutostartTestVal");
    const PRESENCE_TEST_VAL: PCWSTR = w!("PresenceEnabledTestVal");
    const CONFIG_TEST_JSON_VAL: PCWSTR = w!("ConfigJsonTestVal");
    const CONFIG_TEST_LEGACY_VAL: PCWSTR = w!("PresenceEnabledTestVal");
    const PERSONALIZE_TEST_VAL: PCWSTR = w!("SystemUsesLightThemeTestVal");

    fn pid_subkey(leaf: &str) -> Vec<u16> {
        let mut wide: Vec<u16> = format!(
            r"Software\tidal-discord-rpc\Tests-{}\{}",
            std::process::id(),
            leaf
        )
        .encode_utf16()
        .collect();
        wide.push(0);
        wide
    }

    fn pid_parent_key() -> Vec<u16> {
        let mut wide: Vec<u16> =
            format!(r"Software\tidal-discord-rpc\Tests-{}", std::process::id())
                .encode_utf16()
                .collect();
        wide.push(0);
        wide
    }

    fn cleanup_test_key(subkey: PCWSTR, value_name: PCWSTR) {
        cleanup_test_key_with_values(subkey, &[value_name]);
    }

    fn cleanup_test_key_with_values(subkey: PCWSTR, value_names: &[PCWSTR]) {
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
            for &val in value_names {
                unsafe {
                    let _ = RegDeleteValueW(hkey.0, val);
                }
            }
        }
        let parent = pid_parent_key();
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, subkey);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
        }
    }

    #[test]
    fn autostart_toggle_roundtrip() {
        let key_w = pid_subkey("Autostart");
        let subkey = PCWSTR(key_w.as_ptr());
        cleanup_test_key(subkey, AUTOSTART_TEST_VAL);

        assert!(!is_autostart_enabled_in(subkey, AUTOSTART_TEST_VAL));
        assert!(set_autostart_in(subkey, AUTOSTART_TEST_VAL, true).is_ok());
        assert!(is_autostart_enabled_in(subkey, AUTOSTART_TEST_VAL));
        assert!(set_autostart_in(subkey, AUTOSTART_TEST_VAL, false).is_ok());
        assert!(!is_autostart_enabled_in(subkey, AUTOSTART_TEST_VAL));

        cleanup_test_key(subkey, AUTOSTART_TEST_VAL);
    }

    #[test]
    fn presence_enabled_persistence_roundtrip() {
        let key_w = pid_subkey("Presence");
        let subkey = PCWSTR(key_w.as_ptr());
        cleanup_test_key(subkey, PRESENCE_TEST_VAL);

        assert!(load_presence_enabled_in(subkey, PRESENCE_TEST_VAL));
        assert!(save_presence_enabled_in(subkey, PRESENCE_TEST_VAL, false).is_ok());
        assert!(!load_presence_enabled_in(subkey, PRESENCE_TEST_VAL));
        assert!(save_presence_enabled_in(subkey, PRESENCE_TEST_VAL, true).is_ok());
        assert!(load_presence_enabled_in(subkey, PRESENCE_TEST_VAL));

        cleanup_test_key(subkey, PRESENCE_TEST_VAL);
    }

    #[test]
    fn country_code_validation() {
        assert!(is_valid_country_code("DE"));
        assert!(is_valid_country_code("us"));
        assert!(!is_valid_country_code(""));
        assert!(!is_valid_country_code("D"));
        assert!(!is_valid_country_code("DEU"));
        assert!(!is_valid_country_code("ZZ"));
        assert!(!is_valid_country_code("zz"));
        assert!(!is_valid_country_code("12"));
    }

    #[test]
    fn app_config_sanitized() {
        let cfg = AppConfig {
            custom_country_code: Some(" de ".to_string()),
            ..AppConfig::default()
        };
        let sanitized = cfg.sanitized();
        assert_eq!(sanitized.custom_country_code.as_deref(), Some("DE"));

        let cfg_zz = AppConfig {
            custom_country_code: Some("ZZ".to_string()),
            ..AppConfig::default()
        };
        assert_eq!(cfg_zz.sanitized().custom_country_code, None);

        let cfg_dup = AppConfig {
            artwork_providers: [
                ProviderRule {
                    provider: ArtworkProvider::Tidal,
                    enabled: false,
                },
                ProviderRule {
                    provider: ArtworkProvider::Tidal,
                    enabled: true,
                },
                ProviderRule {
                    provider: ArtworkProvider::Deezer,
                    enabled: true,
                },
            ],
            ..AppConfig::default()
        };
        let fixed = cfg_dup.sanitized();
        assert_eq!(
            fixed.artwork_providers,
            AppConfig::default().artwork_providers
        );
    }

    #[test]
    fn app_config_methods() {
        let mut cfg = AppConfig::default();
        cfg.artwork_providers[0].enabled = false;
        assert_eq!(
            cfg.enabled_providers(),
            vec![ArtworkProvider::Deezer, ArtworkProvider::Itunes]
        );

        cfg.swap_providers(0, 1);
        assert_eq!(cfg.artwork_providers[0].provider, ArtworkProvider::Deezer);
        assert_eq!(cfg.artwork_providers[1].provider, ArtworkProvider::Tidal);

        cfg.swap_providers(0, 5);
        assert_eq!(cfg.artwork_providers[0].provider, ArtworkProvider::Deezer);

        assert_eq!(ArtworkProvider::Tidal.label(), "TIDAL Catalog");
        assert_eq!(ArtworkProvider::Deezer.label(), "Deezer API");
        assert_eq!(ArtworkProvider::Itunes.label(), "Apple Music");
        assert_eq!(ArtworkProvider::Tidal.short_badge(), "TIDAL");
        assert_eq!(ArtworkProvider::Deezer.short_badge(), "Deezer");
        assert_eq!(ArtworkProvider::Itunes.short_badge(), "Apple Music");

        assert_eq!(
            StatusDisplayMode::TrackTitle.next(),
            StatusDisplayMode::ArtistName
        );
        assert_eq!(
            StatusDisplayMode::ArtistName.next(),
            StatusDisplayMode::AppName
        );
        assert_eq!(
            StatusDisplayMode::AppName.next(),
            StatusDisplayMode::TrackTitle
        );
        assert_eq!(StatusDisplayMode::TrackTitle.label(), "Song Title");
        assert_eq!(StatusDisplayMode::ArtistName.label(), "Artist Name");
        assert_eq!(StatusDisplayMode::AppName.label(), "App Name (TIDAL)");
    }

    #[test]
    fn config_json_roundtrip() {
        let key_w = pid_subkey("ConfigJson");
        let subkey = PCWSTR(key_w.as_ptr());
        cleanup_test_key_with_values(subkey, &[CONFIG_TEST_JSON_VAL, CONFIG_TEST_LEGACY_VAL]);

        let default_loaded = load_config_in(subkey, CONFIG_TEST_JSON_VAL, CONFIG_TEST_LEGACY_VAL);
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
        };

        assert!(
            save_config_in(
                subkey,
                CONFIG_TEST_JSON_VAL,
                CONFIG_TEST_LEGACY_VAL,
                &custom
            )
            .is_ok()
        );

        let loaded = load_config_in(subkey, CONFIG_TEST_JSON_VAL, CONFIG_TEST_LEGACY_VAL);
        assert_eq!(loaded, custom.sanitized());
        assert_eq!(loaded.custom_country_code.as_deref(), Some("GB"));
        assert!(!loaded.presence_enabled);
        assert!(!load_presence_enabled_in(subkey, CONFIG_TEST_LEGACY_VAL));

        cleanup_test_key_with_values(subkey, &[CONFIG_TEST_JSON_VAL, CONFIG_TEST_LEGACY_VAL]);
    }

    #[test]
    fn system_light_theme_detection_roundtrip() {
        let key_w = pid_subkey("Personalize");
        let subkey = PCWSTR(key_w.as_ptr());
        cleanup_test_key(subkey, PERSONALIZE_TEST_VAL);

        assert!(!is_system_light_theme_in(subkey, PERSONALIZE_TEST_VAL));
        assert!(save_presence_enabled_in(subkey, PERSONALIZE_TEST_VAL, true).is_ok());
        assert!(is_system_light_theme_in(subkey, PERSONALIZE_TEST_VAL));
        assert!(save_presence_enabled_in(subkey, PERSONALIZE_TEST_VAL, false).is_ok());
        assert!(!is_system_light_theme_in(subkey, PERSONALIZE_TEST_VAL));

        cleanup_test_key(subkey, PERSONALIZE_TEST_VAL);
    }

    #[test]
    fn decode_reg_sz_u16_rejects_odd_byte_length_and_strips_nuls() {
        let encoded: Vec<u16> = "{}\0\0".encode_utf16().collect();
        assert_eq!(decode_reg_sz_u16(&encoded, 8).as_deref(), Some("{}"));
        assert_eq!(decode_reg_sz_u16(&encoded, 5), None);
        assert_eq!(decode_reg_sz_u16(&encoded, 12), None);
    }
}
