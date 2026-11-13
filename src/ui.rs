use std::{
    cell::RefCell,
    ffi::c_void,
    mem::{size_of, size_of_val},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::Sender,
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
                    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
                },
                D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP,
                D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
                D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
                D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1Brush,
                ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush,
                ID2D1StrokeStyle,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
                DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
                DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
                IDWriteInlineObject, IDWriteTextFormat,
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
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, GWLP_USERDATA, GetClientRect, GetCursorPos, GetWindowLongPtrW,
                HCURSOR, HICON, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM,
                IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
                RegisterClassExW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
                ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_DPICHANGED,
                WM_ENDSESSION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY,
                WM_PAINT, WM_QUERYENDSESSION, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER,
                WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{BOOL, PCWSTR, Result as WinResult, w},
};
use windows_numerics::{Matrix3x2, Vector2};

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
    if (202.0..=328.0).contains(&x) && (17.0..=37.0).contains(&y) {
        return Some(ControlId::StatusCapsule);
    }

    if (296.0..=336.0).contains(&x) {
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
            if (296.0..=336.0).contains(&x) {
                return Some(ControlId::ProviderToggle(idx));
            }
        }
    }

    if (270.0..=338.0).contains(&x) && (418.0..=466.0).contains(&y) {
        return Some(ControlId::ExitButton);
    }

    None
}

const fn tooltip_for_control(control: Option<ControlId>) -> PCWSTR {
    match control {
        Some(ControlId::StatusCapsule) => {
            w!("Live status: TIDAL playback state and Discord Rich Presence IPC connection.")
        }
        Some(ControlId::TogglePresence) => w!("Enables or disables Discord Rich Presence sharing."),
        Some(ControlId::ToggleAutostart) => {
            w!("Starts TIDAL Discord RPC automatically on Windows logon.")
        }
        Some(ControlId::TogglePauseBehavior) => {
            w!("Keeps timestamp visible when paused (On) or clears presence (Off).")
        }
        Some(ControlId::ToggleListenButton) => {
            w!("Shows or hides the 'Listen on TIDAL' button in Discord.")
        }
        Some(ControlId::CycleStatusDisplay) => {
            w!("Cycles Discord state line: Song Title, Artist Name, or App Name.")
        }
        Some(ControlId::CountryInput) => {
            w!("ISO 3166-1 alpha-2 country code (e.g. DE, US) or empty for Auto.")
        }
        Some(ControlId::ProviderUp(_)) => w!("Increases provider lookup priority."),
        Some(ControlId::ProviderDown(_)) => w!("Decreases provider lookup priority."),
        Some(ControlId::ProviderToggle(_)) => {
            w!("Enables or disables this artwork metadata provider.")
        }
        Some(ControlId::ExitButton) => w!("Exits TIDAL Discord RPC and disconnects from Discord."),
        None => w!("Hover any setting for details • Click outside to close"),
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
    capsule: IDWriteTextFormat,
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
        let create_fmt = |size: f32,
                          weight,
                          text_align,
                          para_align,
                          wrap,
                          ellipsis: bool|
         -> WinResult<IDWriteTextFormat> {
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
                if ellipsis {
                    let sign: IDWriteInlineObject = dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    fmt.SetTrimming(&raw const trimming, &sign)?;
                }
                Ok(fmt)
            }
        };

        let header = create_fmt(
            13.5,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let capsule = create_fmt(
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let track_title = create_fmt(
            13.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let track_subtitle = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let section_title = create_fmt(
            10.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let label = create_fmt(
            11.5,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let button = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            true,
        )?;
        let input = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            false,
        )?;
        let tooltip = create_fmt(
            10.5,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            DWRITE_WORD_WRAPPING_WRAP,
            false,
        )?;

        Ok(Self {
            header,
            capsule,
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

struct CachedGeometries {
    diamond: ID2D1PathGeometry,
    chevron_up: ID2D1PathGeometry,
    chevron_down: ID2D1PathGeometry,
}

impl CachedGeometries {
    fn new(factory: &ID2D1Factory) -> WinResult<Self> {
        let diamond = unsafe {
            let geom = factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            let r = 2.5;
            sink.BeginFigure(Vector2::new(0.0, -r), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2::new(r, 0.0));
            sink.AddLine(Vector2::new(0.0, r));
            sink.AddLine(Vector2::new(-r, 0.0));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            geom
        };

        let make_chevron = |y_outer: f32, y_tip: f32| -> WinResult<ID2D1PathGeometry> {
            unsafe {
                let geom = factory.CreatePathGeometry()?;
                let sink = geom.Open()?;
                sink.BeginFigure(Vector2::new(-3.8, y_outer), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLine(Vector2::new(0.0, y_tip));
                sink.AddLine(Vector2::new(3.8, y_outer));
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                Ok(geom)
            }
        };

        Ok(Self {
            diamond,
            chevron_up: make_chevron(2.0, -2.2)?,
            chevron_down: make_chevron(-2.0, 2.2)?,
        })
    }
}

struct RenderResources {
    target: ID2D1HwndRenderTarget,
    pixel_size: D2D_SIZE_U,
    dpi: f32,
    brush_card: ID2D1SolidColorBrush,
    brush_card_border: ID2D1SolidColorBrush,
    brush_text_white: ID2D1SolidColorBrush,
    brush_text_muted: ID2D1SolidColorBrush,
    brush_text_dim: ID2D1SolidColorBrush,
    brush_turquoise: ID2D1SolidColorBrush,
    brush_amber: ID2D1SolidColorBrush,
    brush_red: ID2D1SolidColorBrush,
    brush_switch_dyn: ID2D1SolidColorBrush,
    brush_switch_knob: ID2D1SolidColorBrush,
    brush_exit_bg: ID2D1SolidColorBrush,
    brush_exit_hover: ID2D1SolidColorBrush,
    brush_badge_bg: ID2D1SolidColorBrush,
    brush_badge_hover: ID2D1SolidColorBrush,
    brush_input_bg: ID2D1SolidColorBrush,
    brush_input_focus: ID2D1SolidColorBrush,
    brush_logo_bg: ID2D1SolidColorBrush,
    stroke_style: ID2D1StrokeStyle,
}

impl RenderResources {
    fn new(
        target: ID2D1HwndRenderTarget,
        factory: &ID2D1Factory,
        pixel_size: D2D_SIZE_U,
        dpi: f32,
    ) -> WinResult<Self> {
        unsafe {
            let brush_card = target.CreateSolidColorBrush(&rgba(24, 24, 27, 1.0), None)?;
            let brush_card_border =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)?;
            let brush_text_white = target.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let brush_text_muted =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.55), None)?;
            let brush_text_dim = target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.35), None)?;
            let brush_turquoise = target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)?;
            let brush_amber = target.CreateSolidColorBrush(&rgba(255, 159, 64, 1.0), None)?;
            let brush_red = target.CreateSolidColorBrush(&rgba(204, 0, 35, 1.0), None)?;
            let brush_switch_dyn = target.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let brush_switch_knob = target.CreateSolidColorBrush(&rgba(12, 12, 14, 1.0), None)?;
            let brush_exit_bg = target.CreateSolidColorBrush(&rgba(102, 5, 37, 0.60), None)?;
            let brush_exit_hover = target.CreateSolidColorBrush(&rgba(204, 0, 35, 0.85), None)?;
            let brush_badge_bg = target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)?;
            let brush_badge_hover =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.15), None)?;
            let brush_input_bg = target.CreateSolidColorBrush(&rgba(20, 20, 20, 1.0), None)?;
            let brush_input_focus = target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)?;
            let brush_logo_bg = target.CreateSolidColorBrush(&rgba(16, 15, 13, 1.0), None)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 1.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let stroke_style = factory.CreateStrokeStyle(&stroke_props, None)?;

            Ok(Self {
                target,
                pixel_size,
                dpi,
                brush_card,
                brush_card_border,
                brush_text_white,
                brush_text_muted,
                brush_text_dim,
                brush_turquoise,
                brush_amber,
                brush_red,
                brush_switch_dyn,
                brush_switch_knob,
                brush_exit_bg,
                brush_exit_hover,
                brush_badge_bg,
                brush_badge_hover,
                brush_input_bg,
                brush_input_focus,
                brush_logo_bg,
                stroke_style,
            })
        }
    }
}

const TIMER_ID_ANIM: usize = 1001;
const TIMER_ID_CURSOR: usize = 1002;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorKind {
    Arrow,
    Hand,
    IBeam,
}

const fn cursor_kind_for_control(control: Option<ControlId>) -> CursorKind {
    match control {
        Some(ControlId::CountryInput) => CursorKind::IBeam,
        Some(
            ControlId::TogglePresence
            | ControlId::ToggleAutostart
            | ControlId::TogglePauseBehavior
            | ControlId::ToggleListenButton
            | ControlId::CycleStatusDisplay
            | ControlId::ProviderUp(_)
            | ControlId::ProviderDown(_)
            | ControlId::ProviderToggle(_)
            | ControlId::ExitButton,
        ) => CursorKind::Hand,
        None | Some(ControlId::StatusCapsule) => CursorKind::Arrow,
    }
}

#[derive(Clone, Copy, Debug)]
struct FloatAnim {
    current: f32,
    target: f32,
    start_val: f32,
    start_time: Instant,
}

impl FloatAnim {
    fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            start_val: value,
            start_time: Instant::now(),
        }
    }

    fn new_bool(is_on: bool) -> Self {
        Self::new(if is_on { 1.0 } else { 0.0 })
    }

    fn set_immediate(&mut self, value: f32) {
        self.current = value;
        self.target = value;
        self.start_val = value;
        self.start_time = Instant::now();
    }

    fn set_immediate_bool(&mut self, is_on: bool) {
        self.set_immediate(if is_on { 1.0 } else { 0.0 });
    }

    fn toggle(&mut self, next_on: bool) {
        self.animate_to(if next_on { 1.0 } else { 0.0 });
    }

    fn animate_to(&mut self, next_target: f32) {
        if (self.target - next_target).abs() > 0.01 {
            self.start_val = self.current;
            self.target = next_target;
            self.start_time = Instant::now();
        }
    }

    fn offset_to_zero(&mut self, delta: f32) {
        self.current += delta;
        self.start_val = self.current;
        self.target = 0.0;
        self.start_time = Instant::now();
    }

    fn update(&mut self, now: Instant) -> bool {
        const DURATION_MS: f32 = 180.0;

        if (self.current - self.target).abs() < 0.001 {
            self.current = self.target;
            return false;
        }

        let elapsed = now.duration_since(self.start_time).as_secs_f32() * 1000.0;
        let t = (elapsed / DURATION_MS).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        self.current = (self.target - self.start_val).mul_add(eased, self.start_val);

        if t >= 1.0 {
            self.current = self.target;
            false
        } else {
            true
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ToggleAnimations {
    presence: FloatAnim,
    autostart: FloatAnim,
    pause: FloatAnim,
    listen_btn: FloatAnim,
    providers: [FloatAnim; 3],
    provider_y_offsets: [FloatAnim; 3],
}

impl ToggleAnimations {
    fn new(config: &AppConfig, autostart: bool) -> Self {
        Self {
            presence: FloatAnim::new_bool(config.presence_enabled),
            autostart: FloatAnim::new_bool(autostart),
            pause: FloatAnim::new_bool(matches!(
                config.pause_behavior,
                PauseBehavior::ShowPausedTimestamp
            )),
            listen_btn: FloatAnim::new_bool(config.show_listen_button),
            providers: [
                FloatAnim::new_bool(config.artwork_providers.first().is_some_and(|r| r.enabled)),
                FloatAnim::new_bool(config.artwork_providers.get(1).is_some_and(|r| r.enabled)),
                FloatAnim::new_bool(config.artwork_providers.get(2).is_some_and(|r| r.enabled)),
            ],
            provider_y_offsets: [FloatAnim::new(0.0); 3],
        }
    }

    fn sync_immediate(&mut self, config: &AppConfig, autostart: bool) {
        self.presence.set_immediate_bool(config.presence_enabled);
        self.autostart.set_immediate_bool(autostart);
        self.pause.set_immediate_bool(matches!(
            config.pause_behavior,
            PauseBehavior::ShowPausedTimestamp
        ));
        self.listen_btn
            .set_immediate_bool(config.show_listen_button);
        for (idx, p) in self.providers.iter_mut().enumerate() {
            p.set_immediate_bool(config.artwork_providers.get(idx).is_some_and(|r| r.enabled));
        }
        for offset in &mut self.provider_y_offsets {
            offset.set_immediate(0.0);
        }
    }

    fn swap_providers(&mut self, a: usize, b: usize) {
        const PROVIDER_ROW_STRIDE: f32 = 30.0;
        if a >= 3 || b >= 3 || a == b {
            return;
        }
        self.providers.swap(a, b);
        self.provider_y_offsets.swap(a, b);
        let delta = (b as f32 - a as f32) * PROVIDER_ROW_STRIDE;
        self.provider_y_offsets[a].offset_to_zero(delta);
        self.provider_y_offsets[b].offset_to_zero(-delta);
    }

    fn update_all(&mut self, now: Instant) -> bool {
        let mut animating = false;
        animating |= self.presence.update(now);
        animating |= self.autostart.update(now);
        animating |= self.pause.update(now);
        animating |= self.listen_btn.update(now);
        for p in &mut self.providers {
            animating |= p.update(now);
        }
        for offset in &mut self.provider_y_offsets {
            animating |= offset.update(now);
        }
        animating
    }
}

#[derive(Default)]
struct ShowFlyoutAt {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    invalidate: bool,
    bring_to_front: bool,
}

#[derive(Default)]
struct WindowAction {
    lresult: Option<LRESULT>,
    hide_window: bool,
    show_at: Option<ShowFlyoutAt>,
    focus_window: bool,
    quit_code: Option<i32>,
}

struct FlyoutState {
    hwnd: HWND,
    d2d_factory: ID2D1Factory,
    geometries: CachedGeometries,
    formats: TextFormats,
    render_resources: Option<RenderResources>,
    config: AppConfig,
    autostart_enabled: bool,
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    event_tx: Sender<AppEvent>,
    running: Arc<AtomicBool>,
    hovered_control: Option<ControlId>,
    country_state: CountryInputStateMachine,
    cursor_blink_start: Instant,
    anims: ToggleAnimations,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
    cursor_ibeam: HCURSOR,
    suppressed_tray_reopen_until: Option<Instant>,
}

impl FlyoutState {
    const fn cursor_for_control(&self, control: Option<ControlId>) -> HCURSOR {
        match cursor_kind_for_control(control) {
            CursorKind::Arrow => self.cursor_arrow,
            CursorKind::Hand => self.cursor_hand,
            CursorKind::IBeam => self.cursor_ibeam,
        }
    }
    fn start_animation_timer(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ID_ANIM, 16, None);
            }
        }
    }

    fn save_and_broadcast_config(&mut self) {
        self.config = self.config.clone().sanitized();
        if let Err(err) = config::save_config(&self.config) {
            eprintln!("Failed to save config: {err:#}");
        }
        let _ = self
            .event_tx
            .send(AppEvent::ConfigUpdated(self.config.clone()));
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
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &raw mut rect);
        }
        let pixel_size = D2D_SIZE_U {
            width: (rect.right - rect.left).max(1) as u32,
            height: (rect.bottom - rect.top).max(1) as u32,
        };
        let dpi_u32 = unsafe { GetDpiForWindow(self.hwnd) };
        let dpi_f = if dpi_u32 == 0 { 96.0 } else { dpi_u32 as f32 };

        if let Some(ref mut res) = self.render_resources {
            if (res.dpi - dpi_f).abs() > f32::EPSILON {
                unsafe {
                    res.target.SetDpi(dpi_f, dpi_f);
                }
                res.dpi = dpi_f;
            }
            if res.pixel_size.width != pixel_size.width
                || res.pixel_size.height != pixel_size.height
            {
                if unsafe { res.target.Resize(&pixel_size) }.is_ok() {
                    res.pixel_size = pixel_size;
                    return Ok(());
                }
                self.render_resources = None;
            } else {
                return Ok(());
            }
        }

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES::default();
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: pixel_size,
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };

        let target = unsafe {
            self.d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
        }
        .context("failed to create D2D render target")?;

        unsafe {
            target.SetDpi(dpi_f, dpi_f);
        }

        let res = RenderResources::new(target, &self.d2d_factory, pixel_size, dpi_f)
            .context("failed to create render resources")?;
        self.render_resources = Some(res);
        Ok(())
    }

    fn paint(&mut self) {
        if let Err(err) = self.ensure_render_resources() {
            eprintln!("Direct2D resource initialization failed: {err:#}");
            return;
        }

        let snapshot = self.status_snapshot.read().map_or_default(|s| s.clone());

        let Some(ref resources) = self.render_resources else {
            return;
        };
        let target = &resources.target;

        let animating = self.anims.update_all(Instant::now());
        if !animating {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ID_ANIM);
            }
        }

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&rgba(12, 12, 14, 1.0)));
        }

        // Subtle window border
        draw_rounded(
            target,
            D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: 349.5,
                bottom: 479.5,
            },
            8.0,
            &resources.brush_card_border,
            1.0,
        );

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
        draw_rounded(target, logo_rect, 4.0, &resources.brush_card_border, 1.0);

        fill_diamond(
            &self.geometries.diamond,
            target,
            28.5,
            24.5,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.diamond,
            target,
            33.5,
            24.5,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.diamond,
            target,
            28.5,
            29.5,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.diamond,
            target,
            33.5,
            29.5,
            &resources.brush_text_white,
        );

        draw_text_wide(
            target,
            w!("TIDAL Discord RPC"),
            &self.formats.header,
            D2D_RECT_F {
                left: 46.0,
                top: 18.0,
                right: 195.0,
                bottom: 36.0,
            },
            &resources.brush_text_white,
        );

        // Top-Right Dual-Status Capsule (TIDAL Playback | Discord IPC)
        let cap_rect = D2D_RECT_F {
            left: 202.0,
            top: 17.0,
            right: 328.0,
            bottom: 37.0,
        };
        let cap_bg = if self.hovered_control == Some(ControlId::StatusCapsule) {
            &resources.brush_badge_hover
        } else {
            &resources.brush_badge_bg
        };
        fill_rounded(target, cap_rect, 10.0, cap_bg);
        draw_rounded(target, cap_rect, 10.0, &resources.brush_card_border, 1.0);

        // Subtle divider inside capsule
        unsafe {
            target.DrawLine(
                Vector2::new(265.0, 21.0),
                Vector2::new(265.0, 33.0),
                &resources.brush_card_border,
                1.0,
                None,
            );
        }

        // Left partition: TIDAL Playback State (Procedural Dot + Text)
        let (play_dot_brush, play_text, play_text_brush) = match snapshot.state {
            Some(PlaybackState::Playing) => (
                &resources.brush_turquoise,
                w!("Playing"),
                &resources.brush_text_white,
            ),
            Some(PlaybackState::Paused) => {
                (&resources.brush_amber, w!("Paused"), &resources.brush_amber)
            }
            None => (
                &resources.brush_text_dim,
                w!("Idle"),
                &resources.brush_text_dim,
            ),
        };
        fill_circle(target, 211.0, 27.0, 2.75, play_dot_brush);
        draw_text_wide(
            target,
            play_text,
            &self.formats.capsule,
            D2D_RECT_F {
                left: 217.0,
                top: 17.0,
                right: 263.0,
                bottom: 37.0,
            },
            play_text_brush,
        );

        // Right partition: Discord IPC Connection (Procedural Dot + Text)
        let (discord_dot_brush, discord_text_brush) = if snapshot.discord_connected {
            (&resources.brush_turquoise, &resources.brush_text_white)
        } else {
            (&resources.brush_text_dim, &resources.brush_text_dim)
        };
        fill_circle(target, 274.0, 27.0, 2.75, discord_dot_brush);
        draw_text_wide(
            target,
            w!("Discord"),
            &self.formats.capsule,
            D2D_RECT_F {
                left: 280.0,
                top: 17.0,
                right: 324.0,
                bottom: 37.0,
            },
            discord_text_brush,
        );

        // Line 2: Track Title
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

        // Line 3: Artist • Album (Full width!)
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
                top: 62.0,
                right: 326.0,
                bottom: 84.0,
            },
            &resources.brush_text_muted,
        );

        // 2. Section: GENERAL & BEHAVIOR
        draw_text_wide(
            target,
            w!("GENERAL & BEHAVIOR"),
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
        draw_text_wide(
            target,
            w!("Discord Presence"),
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
                left: 298.0,
                top: 125.0,
                right: 334.0,
                bottom: 147.0,
            },
            self.anims.presence.current,
            self.hovered_control == Some(ControlId::TogglePresence),
        );

        // Row 2: Start with Windows
        draw_text_wide(
            target,
            w!("Start with Windows"),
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
                left: 298.0,
                top: 153.0,
                right: 334.0,
                bottom: 175.0,
            },
            self.anims.autostart.current,
            self.hovered_control == Some(ControlId::ToggleAutostart),
        );

        // Row 3: Show Paused Status
        draw_text_wide(
            target,
            w!("Show Paused Status"),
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
                left: 298.0,
                top: 181.0,
                right: 334.0,
                bottom: 203.0,
            },
            self.anims.pause.current,
            self.hovered_control == Some(ControlId::TogglePauseBehavior),
        );

        // Row 4: "Listen on TIDAL" Button
        draw_text_wide(
            target,
            w!("\"Listen on TIDAL\" Button"),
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
                left: 298.0,
                top: 209.0,
                right: 334.0,
                bottom: 231.0,
            },
            self.anims.listen_btn.current,
            self.hovered_control == Some(ControlId::ToggleListenButton),
        );

        // Row 5: Compact Display
        draw_text_wide(
            target,
            w!("Compact Display"),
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
        let cycle_bg = if self.hovered_control == Some(ControlId::CycleStatusDisplay) {
            &resources.brush_badge_hover
        } else {
            &resources.brush_badge_bg
        };
        fill_rounded(target, cycle_rect, 4.0, cycle_bg);
        draw_rounded(target, cycle_rect, 4.0, &resources.brush_card_border, 1.0);
        let cycle_text_rect = D2D_RECT_F {
            left: 210.0,
            top: 237.0,
            right: 314.0,
            bottom: 259.0,
        };
        draw_text_str(
            target,
            self.config.status_display.label(),
            &self.formats.button,
            cycle_text_rect,
            &resources.brush_text_white,
        );
        let cycle_chevron_brush = if self.hovered_control == Some(ControlId::CycleStatusDisplay) {
            &resources.brush_text_white
        } else {
            &resources.brush_text_muted
        };
        draw_chevron(
            &self.geometries.chevron_down,
            target,
            323.0,
            248.0,
            cycle_chevron_brush,
            &resources.stroke_style,
        );

        // Row 6: Catalog Region (ISO)
        draw_text_wide(
            target,
            w!("Catalog Region (ISO)"),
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
        fill_rounded(target, input_rect, 4.0, &resources.brush_input_bg);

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
        draw_rounded(target, input_rect, 4.0, border_brush, 1.0);

        if self.country_state.focused {
            if !self.country_state.text.is_empty() {
                draw_text_str(
                    target,
                    &self.country_state.text,
                    &self.formats.input,
                    input_rect,
                    &resources.brush_text_white,
                );
            }

            // Blinking cursor: centered if empty, after text if characters entered
            let blink_visible =
                (self.cursor_blink_start.elapsed().as_millis() / 530).is_multiple_of(2);
            if blink_visible {
                let cursor_x = match self.country_state.text.len() {
                    0 => 286.0,
                    1 => 292.0,
                    _ => 297.0,
                };
                unsafe {
                    target.DrawLine(
                        Vector2::new(cursor_x, 270.0),
                        Vector2::new(cursor_x, 282.0),
                        &resources.brush_turquoise,
                        1.5,
                        Some(&resources.stroke_style),
                    );
                }
            }
        } else if self.country_state.text.is_empty() {
            let auto_label = format!("Auto ({})", artwork::system_country_code());
            draw_text_str(
                target,
                &auto_label,
                &self.formats.input,
                input_rect,
                &resources.brush_text_dim,
            );
        } else {
            draw_text_str(
                target,
                &self.country_state.text,
                &self.formats.input,
                input_rect,
                &resources.brush_text_white,
            );
        }

        // 3. Section: ARTWORK PROVIDERS
        draw_text_wide(
            target,
            w!("ARTWORK PROVIDERS (PRIORITY ORDER)"),
            &self.formats.section_title,
            D2D_RECT_F {
                left: 16.0,
                top: 298.0,
                right: 334.0,
                bottom: 314.0,
            },
            &resources.brush_text_dim,
        );

        for idx in 0..3 {
            const PRIORITY_LABELS: [PCWSTR; 3] = [w!("#1"), w!("#2"), w!("#3")];
            let base_top = (idx as f32).mul_add(30.0, 318.0);
            let num_rect = D2D_RECT_F {
                left: 16.0,
                top: base_top + 1.0,
                right: 38.0,
                bottom: base_top + 23.0,
            };
            fill_rounded(target, num_rect, 4.0, &resources.brush_badge_bg);
            draw_rounded(target, num_rect, 4.0, &resources.brush_card_border, 1.0);
            if let Some(&badge_label) = PRIORITY_LABELS.get(idx) {
                draw_text_wide(
                    target,
                    badge_label,
                    &self.formats.button,
                    num_rect,
                    &resources.brush_text_muted,
                );
            }
        }

        let mut draw_order = [0usize, 1, 2];
        draw_order.sort_by_key(|&i| {
            let y = self.anims.provider_y_offsets[i].current;
            if y > 0.1 { 2 } else { i32::from(y < -0.1) }
        });

        for idx in draw_order {
            let Some(rule) = self.config.artwork_providers.get(idx) else {
                continue;
            };
            let y_offset = self.anims.provider_y_offsets[idx].current;
            let row_settled = y_offset.abs() < 1.0;
            let row_top = (idx as f32).mul_add(30.0, 318.0) + y_offset;
            let row_bottom = row_top + 24.0;

            if y_offset.abs() > 0.1 {
                fill_rounded(
                    target,
                    D2D_RECT_F {
                        left: 42.0,
                        top: row_top - 1.0,
                        right: 336.0,
                        bottom: row_bottom + 1.0,
                    },
                    4.0,
                    &resources.brush_switch_knob,
                );
            }

            // Provider label & Active indicator
            let is_active = snapshot.artwork_provider == Some(rule.provider);
            let text_brush = if is_active {
                &resources.brush_turquoise
            } else if rule.enabled {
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
                    right: 170.0,
                    bottom: row_bottom,
                },
                text_brush,
            );

            if is_active {
                fill_circle(
                    target,
                    178.0,
                    row_top + 12.0,
                    2.5,
                    &resources.brush_turquoise,
                );
                draw_text_wide(
                    target,
                    w!("Active"),
                    &self.formats.capsule,
                    D2D_RECT_F {
                        left: 184.0,
                        top: row_top,
                        right: 232.0,
                        bottom: row_bottom,
                    },
                    &resources.brush_turquoise,
                );
            }

            // Up button
            let up_rect = D2D_RECT_F {
                left: 236.0,
                top: row_top + 1.0,
                right: 258.0,
                bottom: row_bottom - 1.0,
            };
            let up_active = idx > 0;
            let up_hovered =
                row_settled && self.hovered_control == Some(ControlId::ProviderUp(idx));
            let up_bg = if up_active && up_hovered {
                &resources.brush_badge_hover
            } else if up_active {
                &resources.brush_badge_bg
            } else {
                &resources.brush_input_bg
            };
            fill_rounded(target, up_rect, 4.0, up_bg);
            draw_rounded(target, up_rect, 4.0, &resources.brush_card_border, 1.0);
            let up_brush = if up_active && up_hovered {
                &resources.brush_text_white
            } else if up_active {
                &resources.brush_text_muted
            } else {
                &resources.brush_text_dim
            };
            draw_chevron(
                &self.geometries.chevron_up,
                target,
                247.0,
                row_top + 12.0,
                up_brush,
                &resources.stroke_style,
            );

            // Down button
            let down_rect = D2D_RECT_F {
                left: 262.0,
                top: row_top + 1.0,
                right: 284.0,
                bottom: row_bottom - 1.0,
            };
            let down_active = idx < 2;
            let down_hovered =
                row_settled && self.hovered_control == Some(ControlId::ProviderDown(idx));
            let down_bg = if down_active && down_hovered {
                &resources.brush_badge_hover
            } else if down_active {
                &resources.brush_badge_bg
            } else {
                &resources.brush_input_bg
            };
            fill_rounded(target, down_rect, 4.0, down_bg);
            draw_rounded(target, down_rect, 4.0, &resources.brush_card_border, 1.0);
            let down_brush = if down_active && down_hovered {
                &resources.brush_text_white
            } else if down_active {
                &resources.brush_text_muted
            } else {
                &resources.brush_text_dim
            };
            draw_chevron(
                &self.geometries.chevron_down,
                target,
                273.0,
                row_top + 12.0,
                down_brush,
                &resources.stroke_style,
            );

            // Toggle switch
            draw_pill_toggle(
                target,
                resources,
                D2D_RECT_F {
                    left: 298.0,
                    top: row_top + 1.0,
                    right: 334.0,
                    bottom: row_bottom - 1.0,
                },
                self.anims.providers[idx].current,
                row_settled && self.hovered_control == Some(ControlId::ProviderToggle(idx)),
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
        draw_text_wide(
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
        draw_text_wide(
            target,
            w!("Exit"),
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

    fn handle_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> WindowAction {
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
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_TIMER => {
                if wparam.0 == TIMER_ID_ANIM {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if wparam.0 == TIMER_ID_CURSOR {
                    if self.country_state.focused {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                        }
                    }
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_ACTIVATE => {
                let active = (wparam.0 & 0xFFFF) as u32;
                if active == WA_INACTIVE {
                    if self.country_state.focused {
                        self.finalize_country_input();
                    }
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                        let _ = KillTimer(Some(hwnd), TIMER_ID_ANIM);
                    }
                    let mut cursor = POINT::default();
                    let on_tray = unsafe { GetCursorPos(&raw mut cursor).is_ok() }
                        && is_point_in_tray_rect(cursor.x, cursor.y, get_tray_rect());
                    self.suppressed_tray_reopen_until =
                        on_tray.then(|| Instant::now() + Duration::from_millis(1_000));
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        hide_window: true,
                        ..Default::default()
                    };
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_APP_TRAY_CLICK => {
                if unsafe { IsWindowVisible(hwnd).as_bool() } {
                    self.suppressed_tray_reopen_until = None;
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        hide_window: true,
                        ..Default::default()
                    };
                }

                if self
                    .suppressed_tray_reopen_until
                    .take()
                    .is_some_and(|until| Instant::now() < until)
                {
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }

                self.autostart_enabled = config::is_autostart_enabled();
                self.country_state.focused = false;
                self.country_state.text =
                    self.config.custom_country_code.clone().unwrap_or_default();
                self.anims
                    .sync_immediate(&self.config, self.autostart_enabled);

                let (tray_x, tray_y, tray_w, tray_h) = get_tray_rect();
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

                let mut dpi_x: u32 = 96;
                let mut dpi_y: u32 = 96;
                if unsafe {
                    GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y)
                }
                .is_err()
                    || dpi_x == 0
                {
                    let win_dpi = unsafe { GetDpiForWindow(hwnd) };
                    dpi_x = if win_dpi == 0 { 96 } else { win_dpi };
                }
                let scale = dpi_x as f32 / 96.0;
                let win_w = (WIDTH * scale).round() as i32;
                let win_h = (HEIGHT * scale).round() as i32;

                let (win_x, win_y) = compute_flyout_position(
                    (tray_x, tray_y, tray_w, tray_h),
                    (win_w, win_h),
                    mi.rcWork,
                );

                WindowAction {
                    lresult: Some(LRESULT(0)),
                    show_at: Some(ShowFlyoutAt {
                        x: win_x,
                        y: win_y,
                        w: win_w,
                        h: win_h,
                        invalidate: true,
                        bring_to_front: true,
                    }),
                    ..Default::default()
                }
            }
            WM_DPICHANGED => {
                let rect = unsafe { &*(lparam.0 as *const RECT) };
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    show_at: Some(ShowFlyoutAt {
                        x: rect.left,
                        y: rect.top,
                        w: rect.right - rect.left,
                        h: rect.bottom - rect.top,
                        invalidate: true,
                        bring_to_front: false,
                    }),
                    ..Default::default()
                }
            }
            WM_APP_STATE_CHANGED | WM_APP_THEME_CHANGED => {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_SETTINGCHANGE => {
                let is_theme_change = lparam.0 == 0
                    || unsafe {
                        PCWSTR(lparam.0 as *const u16).as_wide()
                            == w!("ImmersiveColorSet").as_wide()
                    };
                if is_theme_change {
                    unsafe {
                        let _ =
                            PostMessageW(Some(hwnd), WM_APP_THEME_CHANGED, WPARAM(0), LPARAM(0));
                    }
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_QUERYENDSESSION => WindowAction {
                lresult: Some(LRESULT(1)),
                ..Default::default()
            },
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    self.running.store(false, Ordering::SeqCst);
                    let _ = self.event_tx.send(AppEvent::Shutdown);
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        quit_code: Some(0),
                        ..Default::default()
                    };
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_SETCURSOR => {
                let hit_code = (lparam.0 & 0xFFFF) as u32;
                if hit_code == HTCLIENT {
                    let cursor = self.cursor_for_control(self.hovered_control);
                    unsafe {
                        let _ = SetCursor(Some(cursor));
                    }
                    return WindowAction {
                        lresult: Some(LRESULT(1)),
                        ..Default::default()
                    };
                }
                WindowAction::default()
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
                    let cursor = self.cursor_for_control(new_hover);
                    unsafe {
                        let _ = SetCursor(Some(cursor));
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
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_MOUSELEAVE => {
                if self.hovered_control.is_some() {
                    self.hovered_control = None;
                    unsafe {
                        let _ = SetCursor(Some(self.cursor_arrow));
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_LBUTTONDOWN => {
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let dpi = if dpi == 0 { 96 } else { dpi };
                let scale = dpi as f32 / 96.0;
                let dip_x = f32::from((lparam.0 & 0xFFFF) as i16) / scale;
                let dip_y = f32::from(((lparam.0 >> 16) & 0xFFFF) as i16) / scale;

                let clicked = hit_test(dip_x, dip_y);
                if clicked == Some(ControlId::CountryInput) {
                    let focus_window = if self.country_state.focused {
                        false
                    } else {
                        self.country_state.focused = true;
                        self.cursor_blink_start = Instant::now();
                        unsafe {
                            let _ = SetTimer(Some(hwnd), TIMER_ID_CURSOR, 530, None);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        true
                    };
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        focus_window,
                        ..Default::default()
                    };
                }

                if self.country_state.focused {
                    self.finalize_country_input();
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                    }
                }

                match clicked {
                    Some(ControlId::TogglePresence) => {
                        self.config.presence_enabled = !self.config.presence_enabled;
                        self.anims.presence.toggle(self.config.presence_enabled);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ToggleAutostart) => {
                        let next = !self.autostart_enabled;
                        if config::set_autostart(next).is_ok() {
                            self.autostart_enabled = next;
                            self.anims.autostart.toggle(next);
                            self.start_animation_timer();
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    Some(ControlId::TogglePauseBehavior) => {
                        let next_is_show =
                            matches!(self.config.pause_behavior, PauseBehavior::ClearOnPause);
                        self.config.pause_behavior = if next_is_show {
                            PauseBehavior::ShowPausedTimestamp
                        } else {
                            PauseBehavior::ClearOnPause
                        };
                        self.anims.pause.toggle(next_is_show);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ToggleListenButton) => {
                        self.config.show_listen_button = !self.config.show_listen_button;
                        self.anims.listen_btn.toggle(self.config.show_listen_button);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::CycleStatusDisplay) => {
                        self.config.status_display = self.config.status_display.next();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderUp(idx)) if idx > 0 => {
                        self.config.swap_providers(idx, idx - 1);
                        self.anims.swap_providers(idx, idx - 1);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderDown(idx)) if idx < 2 => {
                        self.config.swap_providers(idx, idx + 1);
                        self.anims.swap_providers(idx, idx + 1);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ProviderToggle(idx)) if idx < 3 => {
                        let next = !self.config.artwork_providers[idx].enabled;
                        self.config.artwork_providers[idx].enabled = next;
                        self.anims.providers[idx].toggle(next);
                        self.start_animation_timer();
                        self.save_and_broadcast_config();
                    }
                    Some(ControlId::ExitButton) => {
                        self.running.store(false, Ordering::SeqCst);
                        let _ = self.event_tx.send(AppEvent::Shutdown);
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            quit_code: Some(0),
                            ..Default::default()
                        };
                    }
                    _ => {}
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_CHAR => {
                if !self.country_state.focused {
                    return WindowAction::default();
                }

                let ch = char::from_u32(wparam.0 as u32);
                match ch {
                    Some('\x08') => {
                        self.cursor_blink_start = Instant::now();
                        let _ = self.country_state.on_backspace();
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    Some('\r') => {
                        self.finalize_country_input();
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                        }
                    }
                    Some('\x1b') => {
                        self.country_state
                            .on_escape(self.config.custom_country_code.as_deref());
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    Some(c) if c.is_ascii_alphabetic() => {
                        self.cursor_blink_start = Instant::now();
                        let _ = self.country_state.on_char(c);
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    _ => {}
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_KEYDOWN => {
                if self.country_state.focused && wparam.0 == 0x2E {
                    // VK_DELETE
                    self.country_state.text.clear();
                    self.cursor_blink_start = Instant::now();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }
                if wparam.0 == 0x1B {
                    // VK_ESCAPE
                    if self.country_state.focused {
                        self.country_state
                            .on_escape(self.config.custom_country_code.as_deref());
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_ID_CURSOR);
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        hide_window: true,
                        ..Default::default()
                    };
                }
                WindowAction::default()
            }
            _ => WindowAction::default(),
        }
    }
}

fn draw_text_utf16(
    target: &ID2D1HwndRenderTarget,
    utf16: &[u16],
    format: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        target.DrawText(
            utf16,
            format,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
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
    draw_text_utf16(target, &utf16, format, rect, brush);
}

fn draw_text_wide(
    target: &ID2D1HwndRenderTarget,
    text: PCWSTR,
    format: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16 = unsafe { text.as_wide() };
    draw_text_utf16(target, utf16, format, rect, brush);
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

fn fill_circle(
    target: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    radius: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let rect = D2D_RECT_F {
        left: cx - radius,
        top: cy - radius,
        right: cx + radius,
        bottom: cy + radius,
    };
    fill_rounded(target, rect, radius, brush);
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
    geometry: &ID2D1PathGeometry,
    target: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        target.SetTransform(&Matrix3x2::translation(cx, cy));
        target.FillGeometry(geometry, brush, None::<&ID2D1Brush>);
        target.SetTransform(&Matrix3x2::identity());
    }
}

fn draw_chevron(
    geometry: &ID2D1PathGeometry,
    target: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    brush: &ID2D1SolidColorBrush,
    stroke_style: &ID2D1StrokeStyle,
) {
    unsafe {
        target.SetTransform(&Matrix3x2::translation(cx, cy));
        target.DrawGeometry(geometry, brush, 1.5, Some(stroke_style));
        target.SetTransform(&Matrix3x2::identity());
    }
}

fn draw_pill_toggle(
    target: &ID2D1HwndRenderTarget,
    resources: &RenderResources,
    rect: D2D_RECT_F,
    anim_t: f32,
    hovered: bool,
) {
    let radius = (rect.bottom - rect.top) / 2.0;

    // Track background interpolation
    // Inactive: dark grey (rgb 38, 38, 41), Active: pure white (rgb 255, 255, 255)
    let base_r: f32 = if hovered && anim_t < 0.5 { 52.0 } else { 38.0 };
    let base_g: f32 = if hovered && anim_t < 0.5 { 52.0 } else { 38.0 };
    let base_b: f32 = if hovered && anim_t < 0.5 { 58.0 } else { 41.0 };

    let r = (255.0 - base_r).mul_add(anim_t, base_r);
    let g = (255.0 - base_g).mul_add(anim_t, base_g);
    let b = (255.0 - base_b).mul_add(anim_t, base_b);
    let track_color = rgba(r as u8, g as u8, b as u8, 1.0);

    unsafe {
        resources.brush_switch_dyn.SetColor(&track_color);
    }
    fill_rounded(target, rect, radius, &resources.brush_switch_dyn);

    // Subtle dark hairline border when inactive for crisp contrast against card
    if anim_t < 0.95 {
        let border_alpha = (1.0 - anim_t) * 0.15;
        let border_color = rgba(255, 255, 255, border_alpha);
        unsafe {
            resources.brush_switch_dyn.SetColor(&border_color);
        }
        draw_rounded(target, rect, radius, &resources.brush_switch_dyn, 1.0);
    }

    // Knob geometry (solid dark knob)
    let thumb_radius = radius - 2.5;
    let off_x = rect.left + radius;
    let on_x = rect.right - radius;
    let thumb_center_x = (on_x - off_x).mul_add(anim_t, off_x);
    let thumb_center_y = f32::midpoint(rect.top, rect.bottom);

    let thumb_rect = D2D_RECT_F {
        left: thumb_center_x - thumb_radius,
        top: thumb_center_y - thumb_radius,
        right: thumb_center_x + thumb_radius,
        bottom: thumb_center_y + thumb_radius,
    };
    fill_rounded(
        target,
        thumb_rect,
        thumb_radius,
        &resources.brush_switch_knob,
    );
}

fn apply_window_action(
    hwnd: HWND,
    action: WindowAction,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if action.hide_window {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    if let Some(pos) = action.show_at {
        unsafe {
            if pos.bring_to_front {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    pos.x,
                    pos.y,
                    pos.w,
                    pos.h,
                    SWP_SHOWWINDOW,
                );
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                if pos.invalidate {
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            } else {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    pos.x,
                    pos.y,
                    pos.w,
                    pos.h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if pos.invalidate {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }
    if action.focus_window {
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    }
    if let Some(code) = action.quit_code {
        unsafe {
            PostQuitMessage(code);
        }
    }
    action
        .lresult
        .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

unsafe extern "system" fn flyout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr = cs.lpCreateParams.cast::<RefCell<FlyoutState>>();
        if let Some(cell) = unsafe { ptr.as_ref() }
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            state.hwnd = hwnd;
        }
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }

    if msg == WM_NCDESTROY {
        let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<FlyoutState> };
        if !ptr.is_null() {
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let result = catch_unwind(AssertUnwindSafe(|| {
        let state_ptr =
            unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<FlyoutState> };
        if let Some(cell) = unsafe { state_ptr.as_ref() }
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            let action = state.handle_message(hwnd, msg, wparam, lparam);
            drop(state);
            return apply_window_action(hwnd, action, msg, wparam, lparam);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }));

    result.unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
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
        event_tx: Sender<AppEvent>,
        running: Arc<AtomicBool>,
    ) -> Result<Self> {
        register_window_class().context("failed to register flyout window class")?;

        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .context("failed to create Direct2D factory")?;

        let geometries = CachedGeometries::new(&d2d_factory)
            .context("failed to create cached D2D geometries")?;

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .context("failed to create DirectWrite factory")?;

        let formats = TextFormats::new(&dwrite_factory).context("failed to create text formats")?;

        let autostart_enabled = config::is_autostart_enabled();
        let country_initial = initial_config.custom_country_code.clone();
        let country_state = CountryInputStateMachine::new(country_initial.as_deref());
        let anims = ToggleAnimations::new(&initial_config, autostart_enabled);
        let cursor_blink_start = Instant::now();
        let cursor_arrow = unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() };
        let cursor_hand = unsafe { LoadCursorW(None, IDC_HAND).unwrap_or(cursor_arrow) };
        let cursor_ibeam = unsafe { LoadCursorW(None, IDC_IBEAM).unwrap_or(cursor_arrow) };

        let state = Box::new(RefCell::new(FlyoutState {
            hwnd: HWND::default(),
            d2d_factory,
            geometries,
            formats,
            render_resources: None,
            config: initial_config,
            autostart_enabled,
            status_snapshot,
            event_tx,
            running,
            hovered_control: None,
            country_state,
            cursor_blink_start,
            anims,
            cursor_arrow,
            cursor_hand,
            cursor_ibeam,
            suppressed_tray_reopen_until: None,
        }));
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
        assert_eq!(hit_test(265.0, 27.0), Some(ControlId::StatusCapsule));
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
    fn cursor_kind_uses_arrow_for_non_interactive_status_capsule() {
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
            cursor_kind_for_control(Some(ControlId::TogglePresence)),
            CursorKind::Hand
        );
        assert_eq!(
            cursor_kind_for_control(Some(ControlId::ProviderToggle(1))),
            CursorKind::Hand
        );
    }

    #[test]
    fn toggle_animations_swap_providers_preserves_states_and_slides() {
        let mut config = AppConfig::default();
        config.artwork_providers[0].enabled = false;
        config.artwork_providers[1].enabled = true;
        config.artwork_providers[2].enabled = false;

        let mut anims = ToggleAnimations::new(&config, true);
        assert!((anims.providers[0].current - 0.0).abs() < f32::EPSILON);
        assert!((anims.providers[1].current - 1.0).abs() < f32::EPSILON);

        config.swap_providers(1, 0);
        anims.swap_providers(1, 0);

        // Toggle visual values must follow their swapped providers
        assert!((anims.providers[0].current - 1.0).abs() < f32::EPSILON);
        assert!((anims.providers[1].current - 0.0).abs() < f32::EPSILON);

        // Row Y-offsets start at the previous slot position and glide toward 0.0
        assert!((anims.provider_y_offsets[0].current - 30.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[1].current + 30.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[2].current - 0.0).abs() < f32::EPSILON);

        // After animation completes, both Y-offsets settle to 0.0
        let end = Instant::now() + Duration::from_millis(250);
        assert!(!anims.update_all(end));
        assert!((anims.provider_y_offsets[0].current - 0.0).abs() < f32::EPSILON);
        assert!((anims.provider_y_offsets[1].current - 0.0).abs() < f32::EPSILON);
    }
}
