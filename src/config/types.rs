use serde::{Deserialize, Serialize};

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

pub(crate) const DEFAULT_PAUSE_CLEAR_DELAY_SECS: u16 = 300;
const MIN_PAUSE_CLEAR_DELAY_SECS: u16 = 30;
const MAX_PAUSE_CLEAR_DELAY_SECS: u16 = 3_600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PauseBehavior {
    #[default]
    ShowPausedTimestamp,
    ClearAfterDelay(u16),
    ClearOnPause,
}

impl PauseBehavior {
    #[cfg(test)]
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::ShowPausedTimestamp => Self::ClearAfterDelay(DEFAULT_PAUSE_CLEAR_DELAY_SECS),
            Self::ClearAfterDelay(_) => Self::ClearOnPause,
            Self::ClearOnPause => Self::ShowPausedTimestamp,
        }
    }

    pub(crate) fn variants(current: Self) -> [Self; 3] {
        let delay_variant = match current.sanitized() {
            Self::ClearAfterDelay(secs) => Self::ClearAfterDelay(secs),
            Self::ShowPausedTimestamp | Self::ClearOnPause => {
                Self::ClearAfterDelay(DEFAULT_PAUSE_CLEAR_DELAY_SECS)
            }
        };
        [Self::ShowPausedTimestamp, delay_variant, Self::ClearOnPause]
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::ShowPausedTimestamp => "Keep Paused".to_owned(),
            Self::ClearAfterDelay(secs) => {
                if secs.is_multiple_of(60) {
                    format!("Clear ({}m)", secs / 60)
                } else {
                    format!("Clear ({secs}s)")
                }
            }
            Self::ClearOnPause => "Clear Now".to_owned(),
        }
    }

    pub(crate) fn sanitized(self) -> Self {
        match self {
            Self::ClearAfterDelay(secs) => Self::ClearAfterDelay(
                secs.clamp(MIN_PAUSE_CLEAR_DELAY_SECS, MAX_PAUSE_CLEAR_DELAY_SECS),
            ),
            other => other,
        }
    }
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
    pub(crate) const ALL: [Self; 3] = [Self::TrackTitle, Self::ArtistName, Self::AppName];

    #[cfg(test)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum TrackLinkMode {
    ButtonAndLinks,
    #[default]
    ButtonOnly,
    LinksOnly,
    None,
}

impl TrackLinkMode {
    pub(crate) const ALL: [Self; 4] = [
        Self::ButtonAndLinks,
        Self::ButtonOnly,
        Self::LinksOnly,
        Self::None,
    ];

    pub(crate) const fn from_flags(show_listen_button: bool, link_track_metadata: bool) -> Self {
        match (show_listen_button, link_track_metadata) {
            (true, true) => Self::ButtonAndLinks,
            (true, false) => Self::ButtonOnly,
            (false, true) => Self::LinksOnly,
            (false, false) => Self::None,
        }
    }

    pub(crate) const fn flags(self) -> (bool, bool) {
        match self {
            Self::ButtonAndLinks => (true, true),
            Self::ButtonOnly => (true, false),
            Self::LinksOnly => (false, true),
            Self::None => (false, false),
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::ButtonAndLinks => "Button + Links",
            Self::ButtonOnly => "Button Only",
            Self::LinksOnly => "Links Only",
            Self::None => "None",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent user preferences serialized cleanly as JSON booleans"
)]
#[serde(default)]
pub(crate) struct AppConfig {
    pub(crate) presence_enabled: bool,
    pub(crate) custom_country_code: Option<String>,
    pub(crate) artwork_providers: [ProviderRule; 3],
    pub(crate) pause_behavior: PauseBehavior,
    pub(crate) status_display: StatusDisplayMode,
    pub(crate) show_listen_button: bool,
    pub(crate) link_track_metadata: bool,
    pub(crate) show_timestamps: bool,
    pub(crate) discord_app_id: Option<String>,
    pub(crate) diagnostic_logging: bool,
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
            link_track_metadata: false,
            show_timestamps: true,
            discord_app_id: None,
            diagnostic_logging: false,
        }
    }
}

pub(crate) fn is_valid_country_code(code: &str) -> bool {
    code.len() == 2
        && code.chars().all(|c| c.is_ascii_alphabetic())
        && !code.eq_ignore_ascii_case("ZZ")
}

pub(crate) fn is_valid_discord_app_id(id: &str) -> bool {
    let trimmed = id.trim();
    (17..=20).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_digit())
}

impl AppConfig {
    pub(crate) fn sanitized(mut self) -> Self {
        self.custom_country_code = self
            .custom_country_code
            .map(|code| code.trim().to_ascii_uppercase())
            .filter(|upper| is_valid_country_code(upper));

        self.discord_app_id = self
            .discord_app_id
            .map(|id| id.trim().to_owned())
            .filter(|id| is_valid_discord_app_id(id));

        self.pause_behavior = self.pause_behavior.sanitized();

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

    pub(crate) const fn track_link_mode(&self) -> TrackLinkMode {
        TrackLinkMode::from_flags(self.show_listen_button, self.link_track_metadata)
    }

    pub(crate) const fn set_track_link_mode(&mut self, mode: TrackLinkMode) {
        (self.show_listen_button, self.link_track_metadata) = mode.flags();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn discord_app_id_validation() {
        assert!(is_valid_discord_app_id("584458858731405315"));
        assert!(is_valid_discord_app_id(" 1234567890123456789 "));
        assert!(!is_valid_discord_app_id(""));
        assert!(!is_valid_discord_app_id("12345"));
        assert!(!is_valid_discord_app_id("58445885873140531a"));
    }

    #[test]
    fn app_config_sanitized() {
        let cfg = AppConfig {
            custom_country_code: Some(" de ".to_string()),
            discord_app_id: Some(" 12345 ".to_string()),
            pause_behavior: PauseBehavior::ClearAfterDelay(5),
            ..AppConfig::default()
        };
        let sanitized = cfg.sanitized();
        assert_eq!(sanitized.custom_country_code.as_deref(), Some("DE"));
        assert_eq!(sanitized.discord_app_id, None);
        assert_eq!(sanitized.pause_behavior, PauseBehavior::ClearAfterDelay(30));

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
    fn app_config_backwards_compat_empty_json_uses_defaults() {
        let parsed: AppConfig = serde_json::from_str("{}").expect("empty json parses");
        assert_eq!(parsed, AppConfig::default());
        assert!(parsed.show_timestamps);
        assert!(parsed.presence_enabled);
        assert!(parsed.show_listen_button);
        assert!(!parsed.link_track_metadata);
        assert_eq!(parsed.track_link_mode(), TrackLinkMode::ButtonOnly);

        let legacy_off: AppConfig =
            serde_json::from_str(r#"{"show_listen_button":false}"#).expect("legacy json parses");
        assert_eq!(legacy_off.track_link_mode(), TrackLinkMode::None);
    }

    #[test]
    fn track_link_mode_roundtrips_all_variants() {
        let mut cfg = AppConfig::default();
        for mode in TrackLinkMode::ALL {
            cfg.set_track_link_mode(mode);
            assert_eq!(cfg.track_link_mode(), mode);
        }
        assert_eq!(TrackLinkMode::ALL.len(), 4);
        assert_eq!(TrackLinkMode::ButtonAndLinks.label(), "Button + Links");
        assert_eq!(TrackLinkMode::ButtonOnly.label(), "Button Only");
        assert_eq!(TrackLinkMode::LinksOnly.label(), "Links Only");
        assert_eq!(TrackLinkMode::None.label(), "None");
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

        assert_eq!(
            PauseBehavior::ShowPausedTimestamp.next(),
            PauseBehavior::ClearAfterDelay(DEFAULT_PAUSE_CLEAR_DELAY_SECS)
        );
        assert_eq!(
            PauseBehavior::ClearAfterDelay(300).next(),
            PauseBehavior::ClearOnPause
        );
        assert_eq!(
            PauseBehavior::ClearOnPause.next(),
            PauseBehavior::ShowPausedTimestamp
        );
        assert_eq!(
            PauseBehavior::variants(PauseBehavior::ShowPausedTimestamp),
            [
                PauseBehavior::ShowPausedTimestamp,
                PauseBehavior::ClearAfterDelay(DEFAULT_PAUSE_CLEAR_DELAY_SECS),
                PauseBehavior::ClearOnPause,
            ]
        );
        assert_eq!(
            PauseBehavior::variants(PauseBehavior::ClearAfterDelay(120)),
            [
                PauseBehavior::ShowPausedTimestamp,
                PauseBehavior::ClearAfterDelay(120),
                PauseBehavior::ClearOnPause,
            ]
        );
        assert_eq!(StatusDisplayMode::ALL.len(), 3);
    }
}
