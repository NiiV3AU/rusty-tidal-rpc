use windows::Win32::Foundation::RECT;

pub(crate) const WIDTH: f32 = 350.0;
pub(crate) const HEIGHT: f32 = 642.0;

pub(crate) const CARD_LEFT: f32 = 12.0;
pub(crate) const CARD_TOP: f32 = 12.0;
pub(crate) const CARD_RIGHT: f32 = 338.0;
pub(crate) const CARD_BOTTOM: f32 = 114.0;
pub(crate) const CARD_RADIUS: f32 = 8.0;
pub(crate) const CARD_PAD: f32 = 12.0;
pub(crate) const HEADER_CONTROL_RADIUS: f32 = 4.0;

pub(crate) const CARD_CONTENT_LEFT: f32 = CARD_LEFT + CARD_PAD;
pub(crate) const CARD_CONTENT_RIGHT: f32 = CARD_RIGHT - CARD_PAD;
pub(crate) const CARD_CONTENT_TOP: f32 = CARD_TOP + CARD_PAD;

pub(crate) const STATUS_CAPSULE_LEFT: f32 = 202.0;
pub(crate) const STATUS_CAPSULE_TOP: f32 = CARD_CONTENT_TOP;
pub(crate) const STATUS_CAPSULE_RIGHT: f32 = CARD_CONTENT_RIGHT;
pub(crate) const STATUS_CAPSULE_BOTTOM: f32 = CARD_CONTENT_TOP + 20.0;

pub(crate) const TRACK_TITLE_TOP: f32 = 54.0;
pub(crate) const TRACK_TITLE_BOTTOM: f32 = 72.0;
pub(crate) const TRACK_SUBTITLE_TOP: f32 = 75.0;
pub(crate) const TRACK_SUBTITLE_BOTTOM: f32 = 92.0;
pub(crate) const PROGRESS_BAR_TOP: f32 = 99.0;
pub(crate) const PROGRESS_BAR_BOTTOM: f32 = 102.0;

pub(crate) const GENERAL_TITLE_TOP: f32 = 124.0;
pub(crate) const ROW_HEIGHT: f32 = 24.0;

pub(crate) const ROW_PRESENCE_TOP: f32 = 144.0;
pub(crate) const ROW_AUTOSTART_TOP: f32 = 172.0;
pub(crate) const ROW_PAUSE_BEHAVIOR_TOP: f32 = 200.0;
pub(crate) const ROW_STATUS_DISPLAY_TOP: f32 = 228.0;
pub(crate) const ROW_TRACK_LINKS_TOP: f32 = 256.0;
pub(crate) const ROW_TIMESTAMPS_TOP: f32 = 284.0;
pub(crate) const ROW_COUNTRY_INPUT_TOP: f32 = 312.0;
pub(crate) const ROW_DISCORD_APP_ID_TOP: f32 = 340.0;
pub(crate) const ROW_DIAGNOSTICS_TOP: f32 = 368.0;

pub(crate) const PROVIDERS_TITLE_TOP: f32 = 404.0;
pub(crate) const PROVIDERS_ROW_START_Y: f32 = 424.0;
pub(crate) const PROVIDERS_ROW_STRIDE: f32 = 30.0;

pub(crate) const ROW_TIDAL_CLIENT_ID_TOP: f32 = 518.0;
pub(crate) const ROW_TIDAL_CLIENT_SECRET_TOP: f32 = 546.0;

pub(crate) const FOOTER_TOP: f32 = 582.0;
pub(crate) const FOOTER_BOTTOM: f32 = 630.0;

pub(crate) const TEXT_INPUT_LEFT: f32 = 166.0;
pub(crate) const COUNTRY_INPUT_LEFT: f32 = 238.0;
pub(crate) const CYCLE_BADGE_LEFT: f32 = 194.0;
pub(crate) const CONTROL_RIGHT: f32 = 334.0;

/// A click anywhere between these edges reaches the control of a settings row.
const ROW_HIT_LEFT: f32 = CARD_LEFT;
const ROW_HIT_RIGHT: f32 = 336.0;

/// Distance in pixels between the flyout and the edges of the screen.
const SCREEN_MARGIN: i32 = 8;

pub(crate) const DROPDOWN_OPTION_HEIGHT: f32 = 24.0;
pub(crate) const DROPDOWN_PADDING_Y: f32 = 4.0;
pub(crate) const DROPDOWN_GAP_Y: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextInputKind {
    DiscordAppId,
    TidalClientId,
    TidalClientSecret,
}

impl TextInputKind {
    pub(crate) const ALL: [Self; 3] = [
        Self::DiscordAppId,
        Self::TidalClientId,
        Self::TidalClientSecret,
    ];

    pub(crate) const fn row_top(self) -> f32 {
        match self {
            Self::DiscordAppId => ROW_DISCORD_APP_ID_TOP,
            Self::TidalClientId => ROW_TIDAL_CLIENT_ID_TOP,
            Self::TidalClientSecret => ROW_TIDAL_CLIENT_SECRET_TOP,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropdownKind {
    PauseBehavior,
    TrackLinks,
    StatusDisplay,
}

impl DropdownKind {
    pub(crate) const fn row_top(self) -> f32 {
        match self {
            Self::PauseBehavior => ROW_PAUSE_BEHAVIOR_TOP,
            Self::TrackLinks => ROW_TRACK_LINKS_TOP,
            Self::StatusDisplay => ROW_STATUS_DISPLAY_TOP,
        }
    }

    pub(crate) const fn trigger_control(self) -> ControlId {
        match self {
            Self::PauseBehavior => ControlId::DropdownPauseBehavior,
            Self::TrackLinks => ControlId::DropdownTrackLinks,
            Self::StatusDisplay => ControlId::DropdownStatusDisplay,
        }
    }

    pub(crate) const fn option_count(self) -> usize {
        match self {
            Self::PauseBehavior | Self::StatusDisplay => 3,
            Self::TrackLinks => 4,
        }
    }
}

pub(crate) const fn dropdown_trigger_rect(kind: DropdownKind) -> (f32, f32, f32, f32) {
    let top = kind.row_top() + 1.0;
    let bottom = kind.row_top() + ROW_HEIGHT - 1.0;
    (CYCLE_BADGE_LEFT, top, CONTROL_RIGHT, bottom)
}

pub(crate) fn dropdown_menu_rect(kind: DropdownKind, item_count: usize) -> (f32, f32, f32, f32) {
    let (_, _, _, trigger_bottom) = dropdown_trigger_rect(kind);
    let menu_top = trigger_bottom + DROPDOWN_GAP_Y;
    let height = (item_count as f32).mul_add(DROPDOWN_OPTION_HEIGHT, DROPDOWN_PADDING_Y * 2.0);
    (CYCLE_BADGE_LEFT, menu_top, CONTROL_RIGHT, menu_top + height)
}

pub(crate) fn dropdown_option_rect(kind: DropdownKind, index: usize) -> (f32, f32, f32, f32) {
    let (left, menu_top, right, _) = dropdown_menu_rect(kind, kind.option_count());
    let top = (index as f32).mul_add(DROPDOWN_OPTION_HEIGHT, menu_top + DROPDOWN_PADDING_Y);
    (left, top, right, top + DROPDOWN_OPTION_HEIGHT)
}

pub(crate) const fn is_point_in_tray_rect(
    x: i32,
    y: i32,
    (tray_x, tray_y, tray_w, tray_h): (i32, i32, i32, i32),
) -> bool {
    if tray_w <= 0 || tray_h <= 0 {
        return false;
    }
    x >= tray_x
        && x < tray_x.saturating_add(tray_w)
        && y >= tray_y
        && y < tray_y.saturating_add(tray_h)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlId {
    StatusCapsule,
    TogglePresence,
    ToggleAutostart,
    DropdownPauseBehavior,
    DropdownTrackLinks,
    ToggleTimestamps,
    DropdownStatusDisplay,
    CountryInput,
    TextInput(TextInputKind),
    ToggleDiagnostics,
    ProviderUp(usize),
    ProviderDown(usize),
    ProviderToggle(usize),
    DropdownOption(DropdownKind, usize),
    QuitButton,
}

pub(crate) const FOCUSABLE_CONTROLS: [ControlId; 20] = [
    ControlId::StatusCapsule,
    ControlId::TogglePresence,
    ControlId::ToggleAutostart,
    ControlId::DropdownPauseBehavior,
    ControlId::DropdownStatusDisplay,
    ControlId::DropdownTrackLinks,
    ControlId::ToggleTimestamps,
    ControlId::CountryInput,
    ControlId::TextInput(TextInputKind::DiscordAppId),
    ControlId::ToggleDiagnostics,
    ControlId::ProviderDown(0),
    ControlId::ProviderToggle(0),
    ControlId::ProviderUp(1),
    ControlId::ProviderDown(1),
    ControlId::ProviderToggle(1),
    ControlId::ProviderUp(2),
    ControlId::ProviderToggle(2),
    ControlId::TextInput(TextInputKind::TidalClientId),
    ControlId::TextInput(TextInputKind::TidalClientSecret),
    ControlId::QuitButton,
];

pub(crate) fn next_focus_control(current: Option<ControlId>, reverse: bool) -> ControlId {
    let len = FOCUSABLE_CONTROLS.len();
    match current.and_then(|ctrl| FOCUSABLE_CONTROLS.iter().position(|&item| item == ctrl)) {
        Some(idx) => {
            let next_idx = if reverse {
                (idx + len - 1) % len
            } else {
                (idx + 1) % len
            };
            FOCUSABLE_CONTROLS[next_idx]
        }
        None => {
            if reverse {
                FOCUSABLE_CONTROLS[len - 1]
            } else {
                FOCUSABLE_CONTROLS[0]
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorKind {
    Arrow,
    Hand,
    IBeam,
    NotAllowed,
}

pub(crate) const fn cursor_kind_for_control(control: Option<ControlId>) -> CursorKind {
    match control {
        Some(ControlId::CountryInput | ControlId::TextInput(_)) => CursorKind::IBeam,
        Some(ControlId::ProviderUp(0) | ControlId::ProviderDown(2)) => CursorKind::NotAllowed,
        Some(
            ControlId::TogglePresence
            | ControlId::ToggleAutostart
            | ControlId::DropdownPauseBehavior
            | ControlId::DropdownTrackLinks
            | ControlId::ToggleTimestamps
            | ControlId::DropdownStatusDisplay
            | ControlId::ToggleDiagnostics
            | ControlId::ProviderUp(_)
            | ControlId::ProviderDown(_)
            | ControlId::ProviderToggle(_)
            | ControlId::DropdownOption(_, _)
            | ControlId::QuitButton,
        ) => CursorKind::Hand,
        None | Some(ControlId::StatusCapsule) => CursorKind::Arrow,
    }
}

pub(crate) fn hit_test(x: f32, y: f32, open_dropdown: Option<DropdownKind>) -> Option<ControlId> {
    if let Some(kind) = open_dropdown {
        let option_count = kind.option_count();
        let (left, top, right, bottom) = dropdown_menu_rect(kind, option_count);
        if (left..=right).contains(&x) && (top..=bottom).contains(&y) {
            let items_top = top + DROPDOWN_PADDING_Y;
            let items_bottom = (option_count as f32).mul_add(DROPDOWN_OPTION_HEIGHT, items_top);
            if y >= items_top && y < items_bottom {
                let idx = ((y - items_top) / DROPDOWN_OPTION_HEIGHT).floor() as usize;
                if idx < option_count {
                    return Some(ControlId::DropdownOption(kind, idx));
                }
            }
            return None;
        }
    }

    if (STATUS_CAPSULE_LEFT..=STATUS_CAPSULE_RIGHT).contains(&x)
        && (STATUS_CAPSULE_TOP..=STATUS_CAPSULE_BOTTOM).contains(&y)
    {
        return Some(ControlId::StatusCapsule);
    }

    if (ROW_HIT_LEFT..=ROW_HIT_RIGHT).contains(&x) {
        if (ROW_PRESENCE_TOP..=ROW_PRESENCE_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::TogglePresence);
        }
        if (ROW_AUTOSTART_TOP..=ROW_AUTOSTART_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::ToggleAutostart);
        }
        if (ROW_TIMESTAMPS_TOP..=ROW_TIMESTAMPS_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::ToggleTimestamps);
        }
        if (ROW_DIAGNOSTICS_TOP..=ROW_DIAGNOSTICS_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::ToggleDiagnostics);
        }
        if (ROW_PAUSE_BEHAVIOR_TOP..=ROW_PAUSE_BEHAVIOR_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::DropdownPauseBehavior);
        }
        if (ROW_TRACK_LINKS_TOP..=ROW_TRACK_LINKS_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::DropdownTrackLinks);
        }
        if (ROW_STATUS_DISPLAY_TOP..=ROW_STATUS_DISPLAY_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::DropdownStatusDisplay);
        }
        if (ROW_COUNTRY_INPUT_TOP..=ROW_COUNTRY_INPUT_TOP + ROW_HEIGHT).contains(&y) {
            return Some(ControlId::CountryInput);
        }
        if let Some(kind) = TextInputKind::ALL
            .into_iter()
            .find(|kind| (kind.row_top()..=kind.row_top() + ROW_HEIGHT).contains(&y))
        {
            return Some(ControlId::TextInput(kind));
        }
    }

    for idx in 0..3 {
        let row_top = (idx as f32).mul_add(PROVIDERS_ROW_STRIDE, PROVIDERS_ROW_START_Y);
        let row_bottom = row_top + ROW_HEIGHT;
        if (row_top..=row_bottom).contains(&y) {
            if (236.0..=258.0).contains(&x) {
                return Some(ControlId::ProviderUp(idx));
            }
            if (262.0..=284.0).contains(&x) {
                return Some(ControlId::ProviderDown(idx));
            }
            if (ROW_HIT_LEFT..=ROW_HIT_RIGHT).contains(&x) {
                return Some(ControlId::ProviderToggle(idx));
            }
        }
    }

    if (270.0..=338.0).contains(&x) && (FOOTER_TOP..=FOOTER_BOTTOM).contains(&y) {
        return Some(ControlId::QuitButton);
    }

    None
}

pub(crate) const fn tooltip_for_control(control: Option<ControlId>) -> &'static str {
    match control {
        Some(ControlId::StatusCapsule) => {
            "Shows whether TIDAL is playing and Discord is connected."
        }
        Some(ControlId::TogglePresence) => {
            "Shows what you are listening to on your Discord profile."
        }
        Some(ControlId::ToggleAutostart) => {
            "Starts this app automatically when you sign in to Windows."
        }
        Some(ControlId::DropdownPauseBehavior) => "What Discord shows while TIDAL is paused.",
        Some(ControlId::DropdownTrackLinks) => {
            "How others can open the song in TIDAL from your profile."
        }
        Some(ControlId::ToggleTimestamps) => "Shows the progress bar of the song in Discord.",
        Some(ControlId::DropdownStatusDisplay) => {
            "What follows \"Listening to\" below your name in Discord."
        }
        Some(ControlId::CountryInput) => {
            "Two-letter country for cover search, e.g. DE. Empty uses your Windows region."
        }
        Some(ControlId::TextInput(TextInputKind::DiscordAppId)) => {
            "Advanced: ID of your own Discord application. Leave empty for the default."
        }
        Some(ControlId::TextInput(TextInputKind::TidalClientId)) => {
            "Client ID of your app on developer.tidal.com. Needed for TIDAL covers and links."
        }
        Some(ControlId::TextInput(TextInputKind::TidalClientSecret)) => {
            "Client Secret of your TIDAL app, stored encrypted. Ctrl+V pastes, Del removes it."
        }
        Some(ControlId::ToggleDiagnostics) => {
            "Writes a log for troubleshooting to %LOCALAPPDATA%\\rusty-tidal-rpc."
        }
        Some(ControlId::ProviderUp(0)) => "Already searched first.",
        Some(ControlId::ProviderUp(_)) => "Search this source earlier.",
        Some(ControlId::ProviderDown(2)) => "Already searched last.",
        Some(ControlId::ProviderDown(_)) => "Search this source later.",
        Some(ControlId::ProviderToggle(_)) => "Uses this source to find album covers.",
        Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, 0)) => {
            "Keep the song visible and mark it as paused."
        }
        Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, 1)) => {
            "Remove the song from your profile once the pause lasts this long."
        }
        Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, _)) => {
            "Remove the song from your profile as soon as you pause."
        }
        Some(ControlId::DropdownOption(DropdownKind::TrackLinks, 0)) => {
            "Show 'Listen on TIDAL' button (visible to others) & link title + cover."
        }
        Some(ControlId::DropdownOption(DropdownKind::TrackLinks, 1)) => {
            "Show 'Listen on TIDAL' button only (hidden on your own profile by Discord)."
        }
        Some(ControlId::DropdownOption(DropdownKind::TrackLinks, 2)) => {
            "Link song title & album cover to TIDAL without showing a button."
        }
        Some(ControlId::DropdownOption(DropdownKind::TrackLinks, _)) => {
            "Do not add a 'Listen on TIDAL' button or clickable track links in Discord."
        }
        Some(ControlId::DropdownOption(DropdownKind::StatusDisplay, 0)) => {
            "Show the song title in Discord's \"Listening to ...\" status line."
        }
        Some(ControlId::DropdownOption(DropdownKind::StatusDisplay, 1)) => {
            "Show the artist name in Discord's \"Listening to ...\" status line."
        }
        Some(ControlId::DropdownOption(DropdownKind::StatusDisplay, _)) => {
            "Show \"TIDAL\" in Discord's \"Listening to ...\" status line."
        }
        Some(ControlId::QuitButton) => "Quits Rusty TIDAL RPC and disconnects from Discord.",
        None => "Hover any setting or press Tab • Esc or click outside to close",
    }
}

/// Window size in pixels, scaled down when the screen is too small for the regular size.
pub(crate) fn flyout_pixel_size(dpi: u32, rc_work: RECT) -> (i32, i32) {
    let scale = dpi_scale(dpi);
    let available = (rc_work.bottom - rc_work.top - 2 * SCREEN_MARGIN) as f32;
    let scale = if available > 0.0 {
        scale.min(available / HEIGHT)
    } else {
        scale
    };
    (
        (WIDTH * scale).round() as i32,
        (HEIGHT * scale).round() as i32,
    )
}

/// Pixels per layout unit in a window of this height, see [`flyout_pixel_size`].
pub(crate) fn content_scale(dpi: u32, client_height: i32) -> f32 {
    let scale = dpi_scale(dpi);
    let regular_height = (HEIGHT * scale).round() as i32;
    if client_height <= 0 || client_height >= regular_height {
        scale
    } else {
        client_height as f32 / HEIGHT
    }
}

const fn dpi_scale(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

pub(crate) fn compute_flyout_position(
    (tray_x, tray_y, tray_w, tray_h): (i32, i32, i32, i32),
    (win_w, win_h): (i32, i32),
    rc_work: RECT,
) -> (i32, i32) {
    let tray_center_x = tray_x + (tray_w / 2);
    let tray_center_y = tray_y + (tray_h / 2);

    let (mut x, mut y) = if tray_y >= rc_work.bottom - 20 {
        (
            tray_center_x - (win_w / 2),
            rc_work.bottom - win_h - SCREEN_MARGIN,
        )
    } else if tray_y + tray_h <= rc_work.top + 20 {
        (tray_center_x - (win_w / 2), rc_work.top + SCREEN_MARGIN)
    } else if tray_x + tray_w <= rc_work.left + 20 {
        (rc_work.left + SCREEN_MARGIN, tray_center_y - (win_h / 2))
    } else if tray_x >= rc_work.right - 20 {
        (
            rc_work.right - win_w - SCREEN_MARGIN,
            tray_center_y - (win_h / 2),
        )
    } else {
        let is_lower_half = tray_center_y > i32::midpoint(rc_work.top, rc_work.bottom);
        let y_pos = if is_lower_half {
            tray_y - win_h - SCREEN_MARGIN
        } else {
            tray_y + tray_h + SCREEN_MARGIN
        };
        (tray_center_x - (win_w / 2), y_pos)
    };

    let min_x = rc_work.left + SCREEN_MARGIN;
    let max_x = (rc_work.right - win_w - SCREEN_MARGIN).max(min_x);
    let min_y = rc_work.top + SCREEN_MARGIN;
    let max_y = (rc_work.bottom - win_h - SCREEN_MARGIN).max(min_y);

    x = x.clamp(min_x, max_x);
    y = y.clamp(min_y, max_y);

    (x, y)
}

pub(crate) fn compute_clamped_dpi_rect(suggested: RECT, rc_work: RECT) -> RECT {
    let work_w = rc_work.right - rc_work.left;
    let work_h = rc_work.bottom - rc_work.top;
    if work_w <= 0 || work_h <= 0 {
        return suggested;
    }

    let width = (suggested.right - suggested.left).clamp(1, work_w);
    let height = (suggested.bottom - suggested.top).clamp(1, work_h);

    let max_left = (rc_work.right - width).max(rc_work.left);
    let max_top = (rc_work.bottom - height).max(rc_work.top);

    let left = suggested.left.clamp(rc_work.left, max_left);
    let top = suggested.top.clamp(rc_work.top, max_top);

    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_maps_controls_accurately() {
        assert_eq!(hit_test(265.0, 34.0, None), Some(ControlId::StatusCapsule));
        assert_eq!(
            hit_test(300.0, 156.0, None),
            Some(ControlId::TogglePresence)
        );
        assert_eq!(
            hit_test(300.0, 184.0, None),
            Some(ControlId::ToggleAutostart)
        );
        assert_eq!(
            hit_test(270.0, 212.0, None),
            Some(ControlId::DropdownPauseBehavior)
        );
        assert_eq!(
            hit_test(270.0, 240.0, None),
            Some(ControlId::DropdownStatusDisplay)
        );
        assert_eq!(
            hit_test(270.0, 268.0, None),
            Some(ControlId::DropdownTrackLinks)
        );
        assert_eq!(
            hit_test(300.0, 296.0, None),
            Some(ControlId::ToggleTimestamps)
        );
        assert_eq!(hit_test(280.0, 324.0, None), Some(ControlId::CountryInput));
        assert_eq!(
            hit_test(250.0, 352.0, None),
            Some(ControlId::TextInput(TextInputKind::DiscordAppId))
        );
        assert_eq!(
            hit_test(170.0, 352.0, None),
            Some(ControlId::TextInput(TextInputKind::DiscordAppId))
        );
        assert_eq!(
            hit_test(300.0, 380.0, None),
            Some(ControlId::ToggleDiagnostics)
        );

        assert_eq!(hit_test(247.0, 436.0, None), Some(ControlId::ProviderUp(0)));
        assert_eq!(
            hit_test(273.0, 436.0, None),
            Some(ControlId::ProviderDown(0))
        );
        assert_eq!(
            hit_test(300.0, 436.0, None),
            Some(ControlId::ProviderToggle(0))
        );

        assert_eq!(hit_test(247.0, 466.0, None), Some(ControlId::ProviderUp(1)));
        assert_eq!(
            hit_test(273.0, 466.0, None),
            Some(ControlId::ProviderDown(1))
        );
        assert_eq!(
            hit_test(300.0, 466.0, None),
            Some(ControlId::ProviderToggle(1))
        );

        assert_eq!(hit_test(247.0, 496.0, None), Some(ControlId::ProviderUp(2)));
        assert_eq!(
            hit_test(273.0, 496.0, None),
            Some(ControlId::ProviderDown(2))
        );
        assert_eq!(
            hit_test(300.0, 496.0, None),
            Some(ControlId::ProviderToggle(2))
        );

        assert_eq!(
            hit_test(250.0, 530.0, None),
            Some(ControlId::TextInput(TextInputKind::TidalClientId))
        );
        assert_eq!(
            hit_test(250.0, 558.0, None),
            Some(ControlId::TextInput(TextInputKind::TidalClientSecret))
        );
        assert_eq!(hit_test(300.0, 606.0, None), Some(ControlId::QuitButton));

        assert_eq!(hit_test(50.0, 50.0, None), None);
        assert_eq!(hit_test(0.0, 0.0, None), None);
        assert_eq!(hit_test(350.0, HEIGHT, None), None);
    }

    #[test]
    fn hit_test_prioritizes_open_dropdown_options() {
        let open = Some(DropdownKind::PauseBehavior);
        let (_, opt0_top, _, _) = dropdown_option_rect(DropdownKind::PauseBehavior, 0);
        let (_, opt1_top, _, _) = dropdown_option_rect(DropdownKind::PauseBehavior, 1);
        let (_, opt2_top, _, _) = dropdown_option_rect(DropdownKind::PauseBehavior, 2);

        // Even though rows underneath sit at these Y coords, the open dropdown intercepts first.
        assert_eq!(
            hit_test(260.0, opt0_top + 10.0, open),
            Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, 0))
        );
        assert_eq!(
            hit_test(310.0, opt1_top + 10.0, open),
            Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, 1))
        );
        assert_eq!(
            hit_test(260.0, opt2_top + 10.0, open),
            Some(ControlId::DropdownOption(DropdownKind::PauseBehavior, 2))
        );
        // Outside menu falls through cleanly to trigger or other controls.
        assert_eq!(
            hit_test(260.0, 212.0, open),
            Some(ControlId::DropdownPauseBehavior)
        );

        let open_links = Some(DropdownKind::TrackLinks);
        let (_, link_opt3_top, _, _) = dropdown_option_rect(DropdownKind::TrackLinks, 3);
        assert_eq!(
            hit_test(260.0, link_opt3_top + 10.0, open_links),
            Some(ControlId::DropdownOption(DropdownKind::TrackLinks, 3))
        );
    }

    #[test]
    fn compute_flyout_position_stays_strictly_within_work_area() {
        let win = (WIDTH as i32, HEIGHT as i32);

        let rc_bottom = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let (x, y) = compute_flyout_position((1800, 1040, 24, 24), win, rc_bottom);
        assert!(x >= rc_bottom.left + 8);
        assert!(x + win.0 <= rc_bottom.right - 8);
        assert_eq!(y, rc_bottom.bottom - win.1 - 8);

        let rc_top = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let (x, y) = compute_flyout_position((1800, 8, 24, 24), win, rc_top);
        assert!(x >= rc_top.left + 8);
        assert!(x + win.0 <= rc_top.right - 8);
        assert_eq!(y, rc_top.top + 8);

        let rc_left = RECT {
            left: 60,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (x, y) = compute_flyout_position((8, 500, 24, 24), win, rc_left);
        assert_eq!(x, rc_left.left + 8);
        assert!(y >= rc_left.top + 8);
        assert!(y + win.1 <= rc_left.bottom - 8);

        let rc_right = RECT {
            left: 0,
            top: 0,
            right: 1860,
            bottom: 1080,
        };
        let (x, y) = compute_flyout_position((1880, 500, 24, 24), win, rc_right);
        assert_eq!(x, rc_right.right - win.0 - 8);
        assert!(y >= rc_right.top + 8);
        assert!(y + win.1 <= rc_right.bottom - 8);

        let (x_corner, _) = compute_flyout_position((1910, 1040, 24, 24), win, rc_bottom);
        assert_eq!(x_corner, rc_bottom.right - win.0 - 8);

        let (x_left_corner, _) = compute_flyout_position((0, 1040, 24, 24), win, rc_bottom);
        assert_eq!(x_left_corner, rc_bottom.left + 8);
    }

    #[test]
    fn flyout_shrinks_on_screens_that_are_too_small() {
        let work_area = |height| RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: height,
        };
        assert_eq!(flyout_pixel_size(96, work_area(1040)), (350, 642));
        assert_eq!(flyout_pixel_size(120, work_area(1020)), (438, 803));
        assert_eq!(flyout_pixel_size(144, work_area(1008)), (525, 963));
        assert!((content_scale(120, 803) - 1.25).abs() < f32::EPSILON);

        let (width, height) = flyout_pixel_size(168, work_area(996));
        assert_eq!(height, 980);
        assert_eq!(width, 534);
        let scale = content_scale(168, height);
        assert!(HEIGHT.mul_add(scale, -980.0).abs() < 0.01);
        assert!(WIDTH.mul_add(scale, -(width as f32)).abs() < 1.0);
    }

    #[test]
    fn compute_clamped_dpi_rect_keeps_window_inside_work_area() {
        let rc_work = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1032,
        };

        let inside = RECT {
            left: 1400,
            top: 300,
            right: 1838,
            bottom: 1005,
        };
        assert_eq!(compute_clamped_dpi_rect(inside, rc_work), inside);

        let off_bottom_right = RECT {
            left: 1650,
            top: 500,
            right: 2088,
            bottom: 1205,
        };
        let clamped_br = compute_clamped_dpi_rect(off_bottom_right, rc_work);
        assert_eq!(clamped_br.right, 1920);
        assert_eq!(clamped_br.bottom, 1032);
        assert_eq!(clamped_br.right - clamped_br.left, 438);
        assert_eq!(clamped_br.bottom - clamped_br.top, 705);

        let off_top_left = RECT {
            left: -40,
            top: 0,
            right: 398,
            bottom: 705,
        };
        let clamped_tl = compute_clamped_dpi_rect(off_top_left, rc_work);
        assert_eq!(clamped_tl.left, 0);
        assert_eq!(clamped_tl.top, 48);
        assert_eq!(clamped_tl.right, 438);
        assert_eq!(clamped_tl.bottom, 753);

        let tiny_work = RECT {
            left: 10,
            top: 20,
            right: 310,
            bottom: 420,
        };
        let oversized = RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom: 700,
        };
        assert_eq!(compute_clamped_dpi_rect(oversized, tiny_work), tiny_work);
    }

    #[test]
    fn is_point_in_tray_rect_checks_bounds_and_empty_rect() {
        assert!(!is_point_in_tray_rect(100, 100, (0, 0, 0, 0)));
        assert!(!is_point_in_tray_rect(100, 100, (100, 100, -10, 24)));

        let tray = (1800, 1040, 24, 32);
        assert!(is_point_in_tray_rect(1800, 1040, tray));
        assert!(is_point_in_tray_rect(1823, 1071, tray));
        assert!(!is_point_in_tray_rect(1824, 1040, tray));
        assert!(!is_point_in_tray_rect(1800, 1072, tray));
        assert!(!is_point_in_tray_rect(1799, 1040, tray));
    }

    #[test]
    fn cursor_kind_maps_controls_appropriately() {
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::StatusCapsule)),
            CursorKind::Arrow
        );
        assert_eq!(cursor_kind_for_control(None), CursorKind::Arrow);
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::CountryInput)),
            CursorKind::IBeam
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::TextInput(TextInputKind::DiscordAppId))),
            CursorKind::IBeam
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::TogglePresence)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::DropdownPauseBehavior)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::DropdownTrackLinks)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::DropdownOption(
                DropdownKind::PauseBehavior,
                1
            ))),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ToggleTimestamps)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ToggleDiagnostics)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderUp(0))),
            CursorKind::NotAllowed
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderDown(2))),
            CursorKind::NotAllowed
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderUp(1))),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderDown(0))),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderToggle(1))),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::QuitButton)),
            CursorKind::Hand
        );
    }

    #[test]
    fn focus_cycle_wraps_forward_and_reverse() {
        assert_eq!(next_focus_control(None, false), ControlId::StatusCapsule);
        assert_eq!(next_focus_control(None, true), ControlId::QuitButton);
        assert_eq!(
            next_focus_control(Some(ControlId::QuitButton), false),
            ControlId::StatusCapsule
        );
        assert_eq!(
            next_focus_control(Some(ControlId::StatusCapsule), true),
            ControlId::QuitButton
        );
        assert_eq!(
            next_focus_control(Some(ControlId::DropdownPauseBehavior), false),
            ControlId::DropdownStatusDisplay
        );
        assert_eq!(
            next_focus_control(Some(ControlId::DropdownStatusDisplay), false),
            ControlId::DropdownTrackLinks
        );
        assert_eq!(
            next_focus_control(Some(ControlId::DropdownTrackLinks), false),
            ControlId::ToggleTimestamps
        );
        assert_eq!(
            next_focus_control(Some(ControlId::ToggleTimestamps), false),
            ControlId::CountryInput
        );
        assert_eq!(
            next_focus_control(Some(ControlId::CountryInput), false),
            ControlId::TextInput(TextInputKind::DiscordAppId)
        );
        assert_eq!(
            next_focus_control(
                Some(ControlId::TextInput(TextInputKind::DiscordAppId)),
                true
            ),
            ControlId::CountryInput
        );
    }
}
