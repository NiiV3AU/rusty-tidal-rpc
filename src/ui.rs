use std::{
    ffi::c_void,
    mem::{size_of, size_of_val},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
                    D2D1_FIGURE_END_CLOSED,
                },
                D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Brush,
                ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory,
                IDWriteFactory, IDWriteTextFormat,
            },
            Dwm::{
                DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromPoint, PAINTSTRUCT,
            },
        },
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HCURSOR, HICON,
                HWND_TOPMOST, IDC_ARROW, IsWindowVisible, LoadCursorW, PostMessageW,
                PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW, SWP_SHOWWINDOW,
                SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_INACTIVE,
                WM_ACTIVATE, WM_APP, WM_CHAR, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE,
                WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETTINGCHANGE, WNDCLASSEXW,
                WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{BOOL, PCWSTR, Result as WinResult, w},
};
use windows_numerics::Vector2;

use crate::{
    AppEvent, artwork,
    config::{self, AppConfig, ArtworkProvider, PauseBehavior},
    media::PlaybackState,
};

pub(crate) const WIDTH: f32 = 350.0;
pub(crate) const HEIGHT: f32 = 480.0;

pub(crate) const WM_APP_TRAY_CLICK: u32 = WM_APP + 1;
pub(crate) const WM_APP_STATE_CHANGED: u32 = WM_APP + 2;
pub(crate) const WM_APP_THEME_CHANGED: u32 = WM_APP + 3;
const D2DERR_RECREATE_TARGET_CODE: i32 = 0x8899_000C_u32 as i32;

static TRAY_X: AtomicI32 = AtomicI32::new(0);
static TRAY_Y: AtomicI32 = AtomicI32::new(0);
static TRAY_W: AtomicI32 = AtomicI32::new(0);
static TRAY_H: AtomicI32 = AtomicI32::new(0);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UiStatusSnapshot {
    pub(crate) track_title: Option<String>,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) state: Option<PlaybackState>,
    pub(crate) artwork_provider: Option<ArtworkProvider>,
    pub(crate) discord_connected: bool,
}

pub(crate) fn notify_state_changed(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if unsafe { IsWindowVisible(hwnd).as_bool() } {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_STATE_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) fn notify_tray_click(hwnd_raw: isize, x: i32, y: i32, w: i32, h: i32) {
    TRAY_X.store(x, Ordering::Relaxed);
    TRAY_Y.store(y, Ordering::Relaxed);
    TRAY_W.store(w, Ordering::Relaxed);
    TRAY_H.store(h, Ordering::Relaxed);

    if hwnd_raw != 0 {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_TRAY_CLICK, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) fn get_tray_rect() -> (i32, i32, i32, i32) {
    (
        TRAY_X.load(Ordering::Relaxed),
        TRAY_Y.load(Ordering::Relaxed),
        TRAY_W.load(Ordering::Relaxed),
        TRAY_H.load(Ordering::Relaxed),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlId {
    TogglePresence,
    ToggleAutostart,
    TogglePauseBehavior,
    ToggleListenButton,
    CycleStatusDisplay,
    CountryInput,
    ProviderUp(usize),
    ProviderDown(usize),
    ProviderToggle(usize),
    ExitButton,
}

pub(crate) fn hit_test(x: f32, y: f32) -> Option<ControlId> {
    if (290.0..=334.0).contains(&x) {
        if (124.0..=148.0).contains(&y) {
            return Some(ControlId::TogglePresence);
        }
        if (152.0..=176.0).contains(&y) {
            return Some(ControlId::ToggleAutostart);
        }
        if (180.0..=204.0).contains(&y) {
            return Some(ControlId::TogglePauseBehavior);
        }
        if (208.0..=232.0).contains(&y) {
            return Some(ControlId::ToggleListenButton);
        }
    }

    if (206.0..=334.0).contains(&x) && (236.0..=260.0).contains(&y) {
        return Some(ControlId::CycleStatusDisplay);
    }

    if (238.0..=334.0).contains(&x) && (264.0..=288.0).contains(&y) {
        return Some(ControlId::CountryInput);
    }

    for idx in 0..3 {
        let row_top = (idx as f32).mul_add(30.0, 318.0);
        let row_bottom = row_top + 24.0;
        if (row_top..=row_bottom).contains(&y) {
            if idx > 0 && (236.0..=258.0).contains(&x) {
                return Some(ControlId::ProviderUp(idx));
            }
            if idx < 2 && (262.0..=284.0).contains(&x) {
                return Some(ControlId::ProviderDown(idx));
            }
            if (290.0..=334.0).contains(&x) {
                return Some(ControlId::ProviderToggle(idx));
            }
        }
    }

    if (270.0..=338.0).contains(&x) && (418.0..=466.0).contains(&y) {
        return Some(ControlId::ExitButton);
    }

    None
}

const fn tooltip_for_control(control: Option<ControlId>) -> &'static str {
    match control {
        Some(ControlId::TogglePresence) => "Enables or disables Discord Rich Presence sharing.",
        Some(ControlId::ToggleAutostart) => {
            "Starts TIDAL Discord RPC automatically on Windows logon."
        }
        Some(ControlId::TogglePauseBehavior) => {
            "Keeps timestamp visible when paused (On) or clears presence (Off)."
        }
        Some(ControlId::ToggleListenButton) => {
            "Shows or hides the 'Listen on TIDAL' button in Discord."
        }
        Some(ControlId::CycleStatusDisplay) => {
            "Cycles Discord state line: Song Title, Artist Name, or App Name."
        }
        Some(ControlId::CountryInput) => {
            "ISO 3166-1 alpha-2 country code (e.g. DE, US) or empty for Auto."
        }
        Some(ControlId::ProviderUp(_)) => "Increases provider lookup priority.",
        Some(ControlId::ProviderDown(_)) => "Decreases provider lookup priority.",
        Some(ControlId::ProviderToggle(_)) => "Enables or disables this artwork metadata provider.",
        Some(ControlId::ExitButton) => "Exits TIDAL Discord RPC and disconnects from Discord.",
        None => "Hover any setting for details • Click outside to close",
    }
}

pub(crate) fn compute_flyout_position(
    (tray_x, tray_y, tray_w, tray_h): (i32, i32, i32, i32),
    (win_w, win_h): (i32, i32),
    rc_work: RECT,
) -> (i32, i32) {
    const MARGIN: i32 = 8;

    let tray_center_x = tray_x + (tray_w / 2);
    let tray_center_y = tray_y + (tray_h / 2);

    let (mut x, mut y) = if tray_y >= rc_work.bottom - 20 {
        (tray_center_x - (win_w / 2), rc_work.bottom - win_h - MARGIN)
    } else if tray_y + tray_h <= rc_work.top + 20 {
        (tray_center_x - (win_w / 2), rc_work.top + MARGIN)
    } else if tray_x + tray_w <= rc_work.left + 20 {
        (rc_work.left + MARGIN, tray_center_y - (win_h / 2))
    } else if tray_x >= rc_work.right - 20 {
        (rc_work.right - win_w - MARGIN, tray_center_y - (win_h / 2))
    } else {
        let is_lower_half = tray_center_y > i32::midpoint(rc_work.top, rc_work.bottom);
        let y_pos = if is_lower_half {
            tray_y - win_h - MARGIN
        } else {
            tray_y + tray_h + MARGIN
        };
        (tray_center_x - (win_w / 2), y_pos)
    };

    let min_x = rc_work.left + MARGIN;
    let max_x = (rc_work.right - win_w - MARGIN).max(min_x);
    let min_y = rc_work.top + MARGIN;
    let max_y = (rc_work.bottom - win_h - MARGIN).max(min_y);

    x = x.clamp(min_x, max_x);
    y = y.clamp(min_y, max_y);

    (x, y)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CountryInputStateMachine {
    pub(crate) text: String,
    pub(crate) focused: bool,
}

#[allow(clippy::option_option)]
impl CountryInputStateMachine {
    pub(crate) fn new(initial: Option<&str>) -> Self {
        Self {
            text: initial.unwrap_or_default().to_string(),
            focused: false,
        }
    }

    pub(crate) fn on_char(&mut self, ch: char) -> Option<Option<String>> {
        if !ch.is_ascii_alphabetic() {
            return None;
        }
        let upper = ch.to_ascii_uppercase();
        if self.text.len() >= 2 {
            self.text.clear();
        }
        self.text.push(upper);
        if self.text.len() == 2 {
            if config::is_valid_country_code(&self.text) {
                return Some(Some(self.text.clone()));
            }
            return None;
        }
        None
    }

    pub(crate) fn on_backspace(&mut self) -> Option<Option<String>> {
        if self.text.pop().is_some() && self.text.is_empty() {
            return Some(None);
        }
        None
    }

    pub(crate) fn on_finalize(&mut self, current_config: Option<&str>) -> Option<Option<String>> {
        self.focused = false;
        if self.text.is_empty() {
            Some(None)
        } else if config::is_valid_country_code(&self.text) {
            Some(Some(self.text.to_ascii_uppercase()))
        } else {
            self.text = current_config.unwrap_or_default().to_string();
            None
        }
    }

    pub(crate) fn on_escape(&mut self, current_config: Option<&str>) {
        self.focused = false;
        self.text = current_config.unwrap_or_default().to_string();
    }
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

struct TextFormats {
    header: IDWriteTextFormat,
    status_badge: IDWriteTextFormat,
    track_title: IDWriteTextFormat,
    track_subtitle: IDWriteTextFormat,
    section_title: IDWriteTextFormat,
    label: IDWriteTextFormat,
    button: IDWriteTextFormat,
    input: IDWriteTextFormat,
    tooltip: IDWriteTextFormat,
}

impl TextFormats {
    fn new(dwrite: &IDWriteFactory) -> WinResult<Self> {
        let create_fmt =
            |size: f32, weight, text_align, para_align, wrap| -> WinResult<IDWriteTextFormat> {
                unsafe {
                    let fmt = dwrite.CreateTextFormat(
                        w!("Segoe UI"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )?;
                    fmt.SetTextAlignment(text_align)?;
                    fmt.SetParagraphAlignment(para_align)?;
                    fmt.SetWordWrapping(wrap)?;
                    Ok(fmt)
                }
            };

        let header = create_fmt(
            13.5,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let status_badge = create_fmt(
            10.5,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let track_title = create_fmt(
            13.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let track_subtitle = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let section_title = create_fmt(
            10.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let label = create_fmt(
            11.5,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let button = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let input = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )?;
        let tooltip = create_fmt(
            10.5,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            DWRITE_WORD_WRAPPING_WRAP,
        )?;

        Ok(Self {
            header,
            status_badge,
            track_title,
            track_subtitle,
            section_title,
            label,
            button,
            input,
            tooltip,
        })
    }
}

struct RenderResources {
    target: ID2D1HwndRenderTarget,
    brush_card: ID2D1SolidColorBrush,
    brush_card_border: ID2D1SolidColorBrush,
    brush_text_white: ID2D1SolidColorBrush,
    brush_text_muted: ID2D1SolidColorBrush,
    brush_text_dim: ID2D1SolidColorBrush,
    brush_turquoise: ID2D1SolidColorBrush,
    brush_amber: ID2D1SolidColorBrush,
    brush_red: ID2D1SolidColorBrush,
    brush_switch_off: ID2D1SolidColorBrush,
    brush_switch_thumb_off: ID2D1SolidColorBrush,
    brush_exit_bg: ID2D1SolidColorBrush,
    brush_exit_hover: ID2D1SolidColorBrush,
    brush_badge_bg: ID2D1SolidColorBrush,
    brush_input_bg: ID2D1SolidColorBrush,
    brush_input_focus: ID2D1SolidColorBrush,
    brush_logo_bg: ID2D1SolidColorBrush,
    brush_blurple: ID2D1SolidColorBrush,
}

impl RenderResources {
    fn new(target: ID2D1HwndRenderTarget) -> WinResult<Self> {
        unsafe {
            let brush_card = target.CreateSolidColorBrush(&rgba(26, 29, 36, 1.0), None)?;
            let brush_card_border = target.CreateSolidColorBrush(&rgba(42, 47, 61, 1.0), None)?;
            let brush_text_white = target.CreateSolidColorBrush(&rgba(248, 250, 252, 1.0), None)?;
            let brush_text_muted = target.CreateSolidColorBrush(&rgba(148, 163, 184, 1.0), None)?;
            let brush_text_dim = target.CreateSolidColorBrush(&rgba(100, 116, 139, 1.0), None)?;
            let brush_turquoise = target.CreateSolidColorBrush(&rgba(45, 212, 191, 1.0), None)?;
            let brush_amber = target.CreateSolidColorBrush(&rgba(245, 158, 11, 1.0), None)?;
            let brush_red = target.CreateSolidColorBrush(&rgba(239, 68, 68, 1.0), None)?;
            let brush_switch_off = target.CreateSolidColorBrush(&rgba(51, 65, 85, 1.0), None)?;
            let brush_switch_thumb_off =
                target.CreateSolidColorBrush(&rgba(148, 163, 184, 1.0), None)?;
            let brush_exit_bg = target.CreateSolidColorBrush(&rgba(63, 29, 36, 1.0), None)?;
            let brush_exit_hover = target.CreateSolidColorBrush(&rgba(90, 35, 45, 1.0), None)?;
            let brush_badge_bg = target.CreateSolidColorBrush(&rgba(30, 41, 59, 1.0), None)?;
            let brush_input_bg = target.CreateSolidColorBrush(&rgba(15, 23, 42, 1.0), None)?;
            let brush_input_focus = target.CreateSolidColorBrush(&rgba(56, 189, 248, 1.0), None)?;
            let brush_logo_bg = target.CreateSolidColorBrush(&rgba(16, 15, 13, 1.0), None)?;
            let brush_blurple = target.CreateSolidColorBrush(&rgba(88, 101, 242, 1.0), None)?;

            Ok(Self {
                target,
                brush_card,
                brush_card_border,
                brush_text_white,
                brush_text_muted,
                brush_text_dim,
                brush_turquoise,
                brush_amber,
                brush_red,
                brush_switch_off,
                brush_switch_thumb_off,
                brush_exit_bg,
                brush_exit_hover,
                brush_badge_bg,
                brush_input_bg,
                brush_input_focus,
                brush_logo_bg,
                brush_blurple,
            })
        }
    }
}

struct FlyoutState {
    hwnd: HWND,
    d2d_factory: ID2D1Factory,
    formats: TextFormats,
    render_resources: Option<RenderResources>,
    config: AppConfig,
    autostart_enabled: bool,
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    event_tx: SyncSender<AppEvent>,
    running: Arc<AtomicBool>,
    hovered_control: Option<ControlId>,
    country_state: CountryInputStateMachine,
    last_deactivate: Option<Instant>,
}

impl FlyoutState {
    fn save_and_broadcast_config(&mut self) {
        self.config = self.config.clone().sanitized();
        if let Err(err) = config::save_config(&self.config) {
            eprintln!("Failed to save config: {err:#}");
        }
        let _ = self
            .event_tx
            .try_send(AppEvent::ConfigUpdated(self.config.clone()));
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn finalize_country_input(&mut self) {
        if let Some(new_custom) = self
            .country_state
            .on_finalize(self.config.custom_country_code.as_deref())
            && self.config.custom_country_code != new_custom
        {
            self.config.custom_country_code = new_custom;
            self.save_and_broadcast_config();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_render_resources(&mut self) -> Result<()> {
        if self.render_resources.is_some() {
            return Ok(());
        }

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &raw mut rect);
        }
        let width = (rect.right - rect.left).max(1) as u32;
        let height = (rect.bottom - rect.top).max(1) as u32;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES::default();
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };

        let target = unsafe {
            self.d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
        }
        .context("failed to create D2D render target")?;

        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let dpi_f = if dpi == 0 { 96.0 } else { dpi as f32 };
        unsafe {
            target.SetDpi(dpi_f, dpi_f);
        }

        let res = RenderResources::new(target).context("failed to create render resources")?;
        self.render_resources = Some(res);
        Ok(())
    }

    fn paint(&mut self) {
        if let Err(err) = self.ensure_render_resources() {
            eprintln!("Direct2D resource initialization failed: {err:#}");
            return;
        }

        let snapshot = self
            .status_snapshot
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();

        let Some(ref resources) = self.render_resources else {
            return;
        };
        let target = &resources.target;

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&rgba(17, 19, 24, 1.0)));
        }

        // 1. Live-Status Card
        let card_rect = D2D_RECT_F {
            left: 12.0,
            top: 12.0,
            right: 338.0,
            bottom: 96.0,
        };
        fill_rounded(target, card_rect, 8.0, &resources.brush_card);
        draw_rounded(target, card_rect, 8.0, &resources.brush_card_border, 1.0);

        let logo_rect = D2D_RECT_F {
            left: 22.0,
            top: 18.0,
            right: 40.0,
            bottom: 36.0,
        };
        fill_rounded(target, logo_rect, 4.0, &resources.brush_logo_bg);

        fill_diamond(
            &self.d2d_factory,
            target,
            31.0,
            24.75,
            2.25,
            &resources.brush_blurple,
        );
        fill_diamond(
            &self.d2d_factory,
            target,
            31.0,
            29.25,
            2.25,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.d2d_factory,
            target,
            26.5,
            24.75,
            2.25,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.d2d_factory,
            target,
            35.5,
            24.75,
            2.25,
            &resources.brush_text_white,
        );

        draw_text_str(
            target,
            "TIDAL Discord RPC",
            &self.formats.header,
            D2D_RECT_F {
                left: 46.0,
                top: 18.0,
                right: 220.0,
                bottom: 36.0,
            },
            &resources.brush_text_white,
        );

        let (status_text, status_brush) = match snapshot.state {
            Some(PlaybackState::Playing) => ("● Active", &resources.brush_turquoise),
            Some(PlaybackState::Paused) => ("● Paused", &resources.brush_amber),
            None => ("● Idle", &resources.brush_text_dim),
        };
        draw_text_str(
            target,
            status_text,
            &self.formats.status_badge,
            D2D_RECT_F {
                left: 220.0,
                top: 18.0,
                right: 326.0,
                bottom: 36.0,
            },
            status_brush,
        );

        let title_text = snapshot
            .track_title
            .as_deref()
            .unwrap_or("No active TIDAL playback");
        let title_brush = if snapshot.track_title.is_some() {
            &resources.brush_text_white
        } else {
            &resources.brush_text_muted
        };
        draw_text_str(
            target,
            title_text,
            &self.formats.track_title,
            D2D_RECT_F {
                left: 24.0,
                top: 38.0,
                right: 326.0,
                bottom: 58.0,
            },
            title_brush,
        );

        let sub_text = if !snapshot.artist.is_empty() {
            if !snapshot.album.is_empty() {
                format!("{} • {}", snapshot.artist, snapshot.album)
            } else {
                snapshot.artist.clone()
            }
        } else {
            String::new()
        };
        draw_text_str(
            target,
            &sub_text,
            &self.formats.track_subtitle,
            D2D_RECT_F {
                left: 24.0,
                top: 58.0,
                right: 200.0,
                bottom: 76.0,
            },
            &resources.brush_text_muted,
        );

        let provider_label = snapshot
            .artwork_provider
            .map_or("No Cover", ArtworkProvider::short_badge);
        let prov_rect = D2D_RECT_F {
            left: 194.0,
            top: 66.0,
            right: 260.0,
            bottom: 86.0,
        };
        fill_rounded(target, prov_rect, 4.0, &resources.brush_badge_bg);
        draw_text_str(
            target,
            provider_label,
            &self.formats.button,
            prov_rect,
            &resources.brush_text_muted,
        );

        let (ipc_label, ipc_brush) = if snapshot.discord_connected {
            ("IPC Connected", &resources.brush_turquoise)
        } else {
            ("IPC Waiting", &resources.brush_text_dim)
        };
        let ipc_rect = D2D_RECT_F {
            left: 264.0,
            top: 66.0,
            right: 328.0,
            bottom: 86.0,
        };
        draw_text_str(target, ipc_label, &self.formats.button, ipc_rect, ipc_brush);

        // 2. Section: GENERAL & BEHAVIOR
        draw_text_str(
            target,
            "GENERAL & BEHAVIOR",
            &self.formats.section_title,
            D2D_RECT_F {
                left: 16.0,
                top: 104.0,
                right: 334.0,
                bottom: 120.0,
            },
            &resources.brush_text_dim,
        );

        // Row 1: Discord Presence
        draw_text_str(
            target,
            "Discord Presence",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 124.0,
                right: 280.0,
                bottom: 148.0,
            },
            &resources.brush_text_white,
        );
        draw_pill_toggle(
            target,
            resources,
            D2D_RECT_F {
                left: 290.0,
                top: 125.0,
                right: 334.0,
                bottom: 147.0,
            },
            self.config.presence_enabled,
        );

        // Row 2: Start with Windows
        draw_text_str(
            target,
            "Start with Windows",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 152.0,
                right: 280.0,
                bottom: 176.0,
            },
            &resources.brush_text_white,
        );
        draw_pill_toggle(
            target,
            resources,
            D2D_RECT_F {
                left: 290.0,
                top: 153.0,
                right: 334.0,
                bottom: 175.0,
            },
            self.autostart_enabled,
        );

        // Row 3: Show Paused Status
        draw_text_str(
            target,
            "Show Paused Status",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 180.0,
                right: 280.0,
                bottom: 204.0,
            },
            &resources.brush_text_white,
        );
        draw_pill_toggle(
            target,
            resources,
            D2D_RECT_F {
                left: 290.0,
                top: 181.0,
                right: 334.0,
                bottom: 203.0,
            },
            matches!(
                self.config.pause_behavior,
                PauseBehavior::ShowPausedTimestamp
            ),
        );

        // Row 4: „Listen on TIDAL“ Button
        draw_text_str(
            target,
            "„Listen on TIDAL“ Button",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 208.0,
                right: 280.0,
                bottom: 232.0,
            },
            &resources.brush_text_white,
        );
        draw_pill_toggle(
            target,
            resources,
            D2D_RECT_F {
                left: 290.0,
                top: 209.0,
                right: 334.0,
                bottom: 231.0,
            },
            self.config.show_listen_button,
        );

        // Row 5: Compact Display
        draw_text_str(
            target,
            "Compact Display",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 236.0,
                right: 200.0,
                bottom: 260.0,
            },
            &resources.brush_text_white,
        );
        let cycle_rect = D2D_RECT_F {
            left: 206.0,
            top: 237.0,
            right: 334.0,
            bottom: 259.0,
        };
        fill_rounded(target, cycle_rect, 5.0, &resources.brush_badge_bg);
        draw_rounded(target, cycle_rect, 5.0, &resources.brush_card_border, 1.0);
        draw_text_str(
            target,
            self.config.status_display.label(),
            &self.formats.button,
            cycle_rect,
            &resources.brush_text_white,
        );

        // Row 6: Catalog Region (ISO)
        draw_text_str(
            target,
            "Catalog Region (ISO)",
            &self.formats.label,
            D2D_RECT_F {
                left: 16.0,
                top: 264.0,
                right: 230.0,
                bottom: 288.0,
            },
            &resources.brush_text_white,
        );
        let input_rect = D2D_RECT_F {
            left: 238.0,
            top: 264.0,
            right: 334.0,
            bottom: 288.0,
        };
        fill_rounded(target, input_rect, 5.0, &resources.brush_input_bg);

        let border_brush = if self.country_state.focused {
            if self.country_state.text.is_empty() {
                &resources.brush_input_focus
            } else if config::is_valid_country_code(&self.country_state.text) {
                &resources.brush_turquoise
            } else {
                &resources.brush_amber
            }
        } else if self.country_state.text.is_empty() {
            &resources.brush_card_border
        } else if config::is_valid_country_code(&self.country_state.text) {
            &resources.brush_turquoise
        } else {
            &resources.brush_red
        };
        draw_rounded(target, input_rect, 5.0, border_brush, 1.5);

        if self.country_state.text.is_empty() {
            let auto_label = format!("Auto ({})", artwork::system_country_code());
            let display_str = if self.country_state.focused {
                format!("{auto_label} |")
            } else {
                auto_label
            };
            draw_text_str(
                target,
                &display_str,
                &self.formats.input,
                input_rect,
                &resources.brush_text_dim,
            );
        } else {
            let display_str = if self.country_state.focused {
                format!("{} |", self.country_state.text)
            } else {
                self.country_state.text.clone()
            };
            draw_text_str(
                target,
                &display_str,
                &self.formats.input,
                input_rect,
                &resources.brush_text_white,
            );
        }

        // 3. Section: ARTWORK PROVIDERS
        draw_text_str(
            target,
            "ARTWORK PROVIDERS (PRIORITY ORDER)",
            &self.formats.section_title,
            D2D_RECT_F {
                left: 16.0,
                top: 298.0,
                right: 334.0,
                bottom: 314.0,
            },
            &resources.brush_text_dim,
        );

        for (idx, rule) in self.config.artwork_providers.iter().enumerate() {
            let row_top = (idx as f32).mul_add(30.0, 318.0);
            let row_bottom = row_top + 24.0;

            // Priority badge
            let num_rect = D2D_RECT_F {
                left: 16.0,
                top: row_top + 1.0,
                right: 38.0,
                bottom: row_bottom - 1.0,
            };
            fill_rounded(target, num_rect, 4.0, &resources.brush_badge_bg);
            draw_rounded(target, num_rect, 4.0, &resources.brush_card_border, 1.0);
            let badge_str = format!("#{}", idx + 1);
            draw_text_str(
                target,
                &badge_str,
                &self.formats.button,
                num_rect,
                &resources.brush_text_muted,
            );

            // Provider label
            let text_brush = if rule.enabled {
                &resources.brush_text_white
            } else {
                &resources.brush_text_dim
            };
            draw_text_str(
                target,
                rule.provider.label(),
                &self.formats.label,
                D2D_RECT_F {
                    left: 44.0,
                    top: row_top,
                    right: 230.0,
                    bottom: row_bottom,
                },
                text_brush,
            );

            // Up button
            let up_rect = D2D_RECT_F {
                left: 236.0,
                top: row_top + 1.0,
                right: 258.0,
                bottom: row_bottom - 1.0,
            };
            if idx > 0 {
                fill_rounded(target, up_rect, 4.0, &resources.brush_badge_bg);
                draw_rounded(target, up_rect, 4.0, &resources.brush_card_border, 1.0);
                draw_text_str(
                    target,
                    "▲",
                    &self.formats.button,
                    up_rect,
                    &resources.brush_text_white,
                );
            } else {
                fill_rounded(target, up_rect, 4.0, &resources.brush_input_bg);
                draw_text_str(
                    target,
                    "▲",
                    &self.formats.button,
                    up_rect,
                    &resources.brush_text_dim,
                );
            }

            // Down button
            let down_rect = D2D_RECT_F {
                left: 262.0,
                top: row_top + 1.0,
                right: 284.0,
                bottom: row_bottom - 1.0,
            };
            if idx < 2 {
                fill_rounded(target, down_rect, 4.0, &resources.brush_badge_bg);
                draw_rounded(target, down_rect, 4.0, &resources.brush_card_border, 1.0);
                draw_text_str(
                    target,
                    "▼",
                    &self.formats.button,
                    down_rect,
                    &resources.brush_text_white,
                );
            } else {
                fill_rounded(target, down_rect, 4.0, &resources.brush_input_bg);
                draw_text_str(
                    target,
                    "▼",
                    &self.formats.button,
                    down_rect,
                    &resources.brush_text_dim,
                );
            }

            // Toggle switch
            draw_pill_toggle(
                target,
                resources,
                D2D_RECT_F {
                    left: 290.0,
                    top: row_top + 1.0,
                    right: 334.0,
                    bottom: row_bottom - 1.0,
                },
                rule.enabled,
            );
        }

        // 4. Footer: Tooltip Box & Exit Button
        let tip_rect = D2D_RECT_F {
            left: 12.0,
            top: 418.0,
            right: 262.0,
            bottom: 466.0,
        };
        fill_rounded(target, tip_rect, 6.0, &resources.brush_card);
        draw_rounded(target, tip_rect, 6.0, &resources.brush_card_border, 1.0);

        let tooltip_text = tooltip_for_control(self.hovered_control);
        draw_text_str(
            target,
            tooltip_text,
            &self.formats.tooltip,
            D2D_RECT_F {
                left: 20.0,
                top: 424.0,
                right: 254.0,
                bottom: 460.0,
            },
            &resources.brush_text_muted,
        );

        let exit_rect = D2D_RECT_F {
            left: 270.0,
            top: 418.0,
            right: 338.0,
            bottom: 466.0,
        };
        let exit_bg = if self.hovered_control == Some(ControlId::ExitButton) {
            &resources.brush_exit_hover
        } else {
            &resources.brush_exit_bg
        };
        fill_rounded(target, exit_rect, 6.0, exit_bg);
        draw_rounded(target, exit_rect, 6.0, &resources.brush_red, 1.0);
        draw_text_str(
            target,
            "Exit",
            &self.formats.button,
            exit_rect,
            &resources.brush_text_white,
        );

        let end_res = unsafe { target.EndDraw(None, None) };
        if let Err(err) = end_res
            && err.code().0 == D2DERR_RECREATE_TARGET_CODE
        {
            self.render_resources = None;
        }
    }

    fn handle_message(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &raw mut ps);
                }
                self.paint();
                unsafe {
                    let _ = EndPaint(hwnd, &raw const ps);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let active = (wparam.0 & 0xFFFF) as u32;
                if active == WA_INACTIVE {
                    if self.country_state.focused {
                        self.finalize_country_input();
                    }
                    self.last_deactivate = Some(Instant::now());
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    self.render_resources = None;
                }
                LRESULT(0)
            }
            WM_APP_TRAY_CLICK => {
                if unsafe { IsWindowVisible(hwnd).as_bool() } {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    self.render_resources = None;
                    return LRESULT(0);
                }

                if self
                    .last_deactivate
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
                {
                    return LRESULT(0);
                }

                self.autostart_enabled = config::is_autostart_enabled();
                self.country_state.focused = false;
                self.country_state.text =
                    self.config.custom_country_code.clone().unwrap_or_default();

                let (tray_x, tray_y, tray_w, tray_h) = get_tray_rect();
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let dpi = if dpi == 0 { 96 } else { dpi };
                let scale = dpi as f32 / 96.0;
                let win_w = (WIDTH * scale).round() as i32;
                let win_h = (HEIGHT * scale).round() as i32;

                let pt = POINT {
                    x: tray_x + (tray_w / 2),
                    y: tray_y + (tray_h / 2),
                };
                let hmonitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                unsafe {
                    let _ = GetMonitorInfoW(hmonitor, &raw mut mi);
                }

                let (win_x, win_y) = compute_flyout_position(
                    (tray_x, tray_y, tray_w, tray_h),
                    (win_w, win_h),
                    mi.rcWork,
                );

                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        win_x,
                        win_y,
                        win_w,
                        win_h,
                        SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                LRESULT(0)
            }
            WM_APP_STATE_CHANGED | WM_APP_THEME_CHANGED => {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_THEME_CHANGED, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let dpi = if dpi == 0 { 96 } else { dpi };
                let scale = dpi as f32 / 96.0;
                let dip_x = f32::from((lparam.0 & 0xFFFF) as i16) / scale;
                let dip_y = f32::from(((lparam.0 >> 16) & 0xFFFF) as i16) / scale;

                let new_hover = hit_test(dip_x, dip_y);
                if new_hover != self.hovered_control {
                    self.hovered_control = new_hover;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }

                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&raw mut tme);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if self.hovered_control.is_some() {
                    self.hovered_control = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let dpi = if dpi == 0 { 96 } else { dpi };
                let scale = dpi as f32 / 96.0;
                let dip_x = f32::from((lparam.0 & 0xFFFF) as i16) / scale;
                let dip_y = f32::from(((lparam.0 >> 16) & 0xFFFF) as i16) / scale;

                let clicked = hit_test(dip_x, dip_y);
                if clicked == Some(ControlId::CountryInput) {
                    self.country_state.focused = true;
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }

                if self.country_state.focused {
                    self.finalize_country_input();
                }

                match clicked {
                    Some(ControlId::TogglePresence) => {
                        self.config.presence_enabled = !self.config.presence_enabled;
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ToggleAutostart) => {
                        let next = !self.autostart_enabled;
                        if config::set_autostart(next).is_ok() {
                            self.autostart_enabled = next;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    Some(ControlId::TogglePauseBehavior) => {
                        self.config.pause_behavior = match self.config.pause_behavior {
                            PauseBehavior::ShowPausedTimestamp => PauseBehavior::ClearOnPause,
                            PauseBehavior::ClearOnPause => PauseBehavior::ShowPausedTimestamp,
                        };
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ToggleListenButton) => {
                        self.config.show_listen_button = !self.config.show_listen_button;
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::CycleStatusDisplay) => {
                        self.config.status_display = self.config.status_display.next();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderUp(idx)) if idx > 0 => {
                        self.config.swap_providers(idx, idx - 1);
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderDown(idx)) if idx < 2 => {
                        self.config.swap_providers(idx, idx + 1);
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderToggle(idx)) if idx < 3 => {
                        self.config.artwork_providers[idx].enabled =
                            !self.config.artwork_providers[idx].enabled;
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ExitButton) => {
                        self.running.store(false, Ordering::SeqCst);
                        let _ = self.event_tx.try_send(AppEvent::Shutdown);
                        unsafe {
                            PostQuitMessage(0);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CHAR => {
                if !self.country_state.focused {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }

                let ch = char::from_u32(wparam.0 as u32);
                match ch {
                    Some('\x08') => {
                        if let Some(new_custom) = self.country_state.on_backspace() {
                            self.config.custom_country_code = new_custom;
                            self.save_and_broadcast_config();
                        } else {
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    Some('\r') => {
                        self.finalize_country_input();
                    }
                    Some('\x1b') => {
                        self.country_state
                            .on_escape(self.config.custom_country_code.as_deref());
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    Some(c) if c.is_ascii_alphabetic() => {
                        if let Some(new_custom) = self.country_state.on_char(c) {
                            self.config.custom_country_code = new_custom;
                            self.save_and_broadcast_config();
                        } else {
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if self.country_state.focused {
                    if wparam.0 == 0x2E {
                        // VK_DELETE
                        self.country_state.text.clear();
                        self.config.custom_country_code = None;
                        self.save_and_broadcast_config();
                        return LRESULT(0);
                    }
                    if wparam.0 == 0x1B {
                        // VK_ESCAPE
                        self.country_state
                            .on_escape(self.config.custom_country_code.as_deref());
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return LRESULT(0);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

fn draw_text_str(
    target: &ID2D1HwndRenderTarget,
    text: &str,
    format: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        target.DrawText(
            &utf16,
            format,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn fill_rounded(
    target: &ID2D1HwndRenderTarget,
    rect: D2D_RECT_F,
    radius: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let rrect = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe {
        target.FillRoundedRectangle(&rrect, brush);
    }
}

fn draw_rounded(
    target: &ID2D1HwndRenderTarget,
    rect: D2D_RECT_F,
    radius: f32,
    brush: &ID2D1SolidColorBrush,
    stroke: f32,
) {
    let rrect = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe {
        target.DrawRoundedRectangle(&rrect, brush, stroke, None);
    }
}

fn fill_diamond(
    factory: &ID2D1Factory,
    target: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    r: f32,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        if let Ok(geometry) = factory.CreatePathGeometry()
            && let Ok(sink) = geometry.Open()
        {
            sink.BeginFigure(Vector2::new(cx, cy - r), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2::new(cx + r, cy));
            sink.AddLine(Vector2::new(cx, cy + r));
            sink.AddLine(Vector2::new(cx - r, cy));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            target.FillGeometry(&geometry, brush, None::<&ID2D1Brush>);
        }
    }
}

fn draw_pill_toggle(
    target: &ID2D1HwndRenderTarget,
    resources: &RenderResources,
    rect: D2D_RECT_F,
    checked: bool,
) {
    let radius = (rect.bottom - rect.top) / 2.0;
    let track_brush = if checked {
        &resources.brush_turquoise
    } else {
        &resources.brush_switch_off
    };
    fill_rounded(target, rect, radius, track_brush);

    let thumb_radius = radius - 3.0;
    let thumb_center_x = if checked {
        rect.right - radius
    } else {
        rect.left + radius
    };
    let thumb_center_y = f32::midpoint(rect.top, rect.bottom);

    let thumb_rect = D2D_RECT_F {
        left: thumb_center_x - thumb_radius,
        top: thumb_center_y - thumb_radius,
        right: thumb_center_x + thumb_radius,
        bottom: thumb_center_y + thumb_radius,
    };
    let thumb_brush = if checked {
        &resources.brush_text_white
    } else {
        &resources.brush_switch_thumb_off
    };
    fill_rounded(target, thumb_rect, thumb_radius, thumb_brush);
}

unsafe extern "system" fn flyout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr = cs.lpCreateParams.cast::<FlyoutState>();
        if let Some(state) = unsafe { ptr.as_mut() } {
            state.hwnd = hwnd;
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }

    if msg == WM_NCDESTROY {
        let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut FlyoutState };
        if !ptr.is_null() {
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if let Some(state) = unsafe { state_ptr.as_mut() } {
        return state.handle_message(hwnd, msg, wparam, lparam);
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn register_window_class() -> WinResult<()> {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if REGISTERED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }

    let class_name = w!("TidalDiscordRpcFlyout");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(flyout_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: windows::Win32::Foundation::HINSTANCE::default(),
        hIcon: HICON::default(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_else(|_| HCURSOR::default()) },
        hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: class_name,
        hIconSm: HICON::default(),
    };

    let atom = unsafe { RegisterClassExW(&raw const wc) };
    if atom == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct FlyoutWindow {
    hwnd: HWND,
}

impl FlyoutWindow {
    pub(crate) fn new(
        initial_config: AppConfig,
        status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
        event_tx: SyncSender<AppEvent>,
        running: Arc<AtomicBool>,
    ) -> Result<Self> {
        register_window_class().context("failed to register flyout window class")?;

        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .context("failed to create Direct2D factory")?;

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .context("failed to create DirectWrite factory")?;

        let formats = TextFormats::new(&dwrite_factory).context("failed to create text formats")?;

        let autostart_enabled = config::is_autostart_enabled();
        let country_initial = initial_config.custom_country_code.clone();
        let country_state = CountryInputStateMachine::new(country_initial.as_deref());

        let state = Box::new(FlyoutState {
            hwnd: HWND::default(),
            d2d_factory,
            formats,
            render_resources: None,
            config: initial_config,
            autostart_enabled,
            status_snapshot,
            event_tx,
            running,
            hovered_control: None,
            country_state,
            last_deactivate: None,
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("TidalDiscordRpcFlyout"),
                w!("TIDAL Discord RPC"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                WIDTH as i32,
                HEIGHT as i32,
                None,
                None,
                None,
                Some(state_ptr.cast()),
            )
        };

        let Ok(hwnd) = hwnd else {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            anyhow::bail!("failed to create flyout window");
        };

        let dark_mode = BOOL(1);
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_mode).cast(),
                size_of_val(&dark_mode) as u32,
            )
        };
        let corner = DWMWCP_ROUND;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner).cast(),
                size_of_val(&corner) as u32,
            )
        };
        let backdrop = DWMSBT_MAINWINDOW;
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const backdrop).cast(),
                size_of_val(&backdrop) as u32,
            )
        };

        Ok(Self { hwnd })
    }

    #[allow(dead_code)]
    pub(crate) const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(crate) fn hwnd_raw(&self) -> isize {
        self.hwnd.0 as isize
    }
}

impl Drop for FlyoutWindow {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_maps_controls_accurately() {
        assert_eq!(hit_test(300.0, 136.0), Some(ControlId::TogglePresence));
        assert_eq!(hit_test(300.0, 164.0), Some(ControlId::ToggleAutostart));
        assert_eq!(hit_test(300.0, 192.0), Some(ControlId::TogglePauseBehavior));
        assert_eq!(hit_test(300.0, 220.0), Some(ControlId::ToggleListenButton));
        assert_eq!(hit_test(270.0, 248.0), Some(ControlId::CycleStatusDisplay));
        assert_eq!(hit_test(280.0, 276.0), Some(ControlId::CountryInput));

        // Provider row 0
        assert_eq!(hit_test(247.0, 330.0), None);
        assert_eq!(hit_test(273.0, 330.0), Some(ControlId::ProviderDown(0)));
        assert_eq!(hit_test(300.0, 330.0), Some(ControlId::ProviderToggle(0)));

        // Provider row 1
        assert_eq!(hit_test(247.0, 360.0), Some(ControlId::ProviderUp(1)));
        assert_eq!(hit_test(273.0, 360.0), Some(ControlId::ProviderDown(1)));
        assert_eq!(hit_test(300.0, 360.0), Some(ControlId::ProviderToggle(1)));

        // Provider row 2
        assert_eq!(hit_test(247.0, 390.0), Some(ControlId::ProviderUp(2)));
        assert_eq!(hit_test(273.0, 390.0), None);
        assert_eq!(hit_test(300.0, 390.0), Some(ControlId::ProviderToggle(2)));

        // Exit button
        assert_eq!(hit_test(300.0, 440.0), Some(ControlId::ExitButton));

        // Empty space
        assert_eq!(hit_test(50.0, 50.0), None);
        assert_eq!(hit_test(0.0, 0.0), None);
        assert_eq!(hit_test(350.0, 480.0), None);
    }

    #[test]
    fn compute_flyout_position_stays_strictly_within_work_area() {
        let win = (350, 480);

        // 1. Taskbar Bottom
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

        // 2. Taskbar Top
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

        // 3. Taskbar Left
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

        // 4. Taskbar Right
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

        // 5. Tray in extreme corner clamps cleanly
        let (x_corner, _) = compute_flyout_position((1910, 1040, 24, 24), win, rc_bottom);
        assert_eq!(x_corner, rc_bottom.right - win.0 - 8);

        let (x_left_corner, _) = compute_flyout_position((0, 1040, 24, 24), win, rc_bottom);
        assert_eq!(x_left_corner, rc_bottom.left + 8);
    }

    #[test]
    fn country_input_state_machine_validates_and_reverts() {
        let mut sm = CountryInputStateMachine::new(None);
        assert_eq!(sm.text, "");

        // Typing 'd' then 'e' -> valid "DE"
        assert_eq!(sm.on_char('d'), None);
        assert_eq!(sm.text, "D");
        assert_eq!(sm.on_char('e'), Some(Some("DE".to_string())));
        assert_eq!(sm.text, "DE");

        // Backspace once -> "D"
        assert_eq!(sm.on_backspace(), None);
        assert_eq!(sm.text, "D");

        // Backspace to empty -> Auto (Some(None))
        assert_eq!(sm.on_backspace(), Some(None));
        assert_eq!(sm.text, "");

        // Typing invalid "ZZ"
        assert_eq!(sm.on_char('z'), None);
        assert_eq!(sm.on_char('z'), None);
        assert_eq!(sm.text, "ZZ");

        // Finalize on invalid "ZZ" restores previous valid config ("DE")
        assert_eq!(sm.on_finalize(Some("DE")), None);
        assert_eq!(sm.text, "DE");

        // Typing new code directly overwrites 2-char buffer
        assert_eq!(sm.on_char('u'), None);
        assert_eq!(sm.text, "U");
        assert_eq!(sm.on_char('s'), Some(Some("US".to_string())));
        assert_eq!(sm.text, "US");

        // Escape reverts to previous config
        sm.on_char('x');
        assert_eq!(sm.text, "X");
        sm.on_escape(Some("US"));
        assert_eq!(sm.text, "US");
    }
}
