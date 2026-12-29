use std::{
    cell::RefCell,
    ffi::c_void,
    mem::{size_of, size_of_val},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Factory},
            DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory},
            Dwm::{
                DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
                DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromPoint, MonitorFromWindow, PAINTSTRUCT,
            },
        },
        System::RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification,
        },
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{
                GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DELETE,
                VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
            },
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, GWLP_USERDATA, GetClientRect, GetCursorPos, GetWindowLongPtrW,
                HCURSOR, HICON, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_NO,
                IsWindowVisible, KillTimer, LoadCursorW, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
                PostMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
                SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE,
                WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION, WM_KEYDOWN, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_POWERBROADCAST,
                WM_QUERYENDSESSION, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_TIMER,
                WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_POPUP, WTS_SESSION_UNLOCK,
            },
        },
    },
    core::{BOOL, PCWSTR, Result as WinResult, w},
};

use crate::{
    config::{self, AppConfig, PauseBehavior, Secret, StatusDisplayMode, TrackLinkMode},
    model::{AppEvent, PlaybackState, UiNotifier, UiStatusSnapshot},
    platform::{
        branding::{FLYOUT_WINDOW_CLASS, FLYOUT_WINDOW_TITLE},
        clipboard, diagnostics,
    },
    ui::{
        layout::{
            ControlId, CursorKind, DropdownKind, HEIGHT, TextInputKind, WIDTH,
            compute_clamped_dpi_rect, compute_flyout_position, content_scale,
            cursor_kind_for_control, flyout_pixel_size, hit_test, is_point_in_tray_rect,
            next_focus_control,
        },
        state::{
            CountryInputStateMachine, FlyoutState, ShowFlyoutAt, TextInputState, ToggleAnimations,
            WindowAction,
        },
        theme::{CachedGeometries, TextFormats},
    },
};

/// Character that Windows sends with `WM_CHAR` for Ctrl+V.
const CTRL_V: char = '\x16';
pub(crate) const WM_APP_TRAY_CLICK: u32 = WM_APP + 1;
pub(crate) const WM_APP_STATE_CHANGED: u32 = WM_APP + 2;
pub(crate) const WM_APP_THEME_CHANGED: u32 = WM_APP + 3;
pub(crate) const D2DERR_RECREATE_TARGET_CODE: i32 = 0x8899_000C_u32 as i32;
pub(crate) const TIMER_ID_ANIM: usize = 1001;
const TIMER_ID_CURSOR: usize = 1002;
const TIMER_ID_PROGRESS: usize = 1003;
const PROGRESS_TICK_MS: u32 = 50;

static TRAY_RECT: OnceLock<Mutex<(i32, i32, i32, i32)>> = OnceLock::new();

fn tray_rect_lock() -> &'static Mutex<(i32, i32, i32, i32)> {
    TRAY_RECT.get_or_init(|| Mutex::new((0, 0, 0, 0)))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Win32UiNotifier {
    hwnd_raw: isize,
}

impl Win32UiNotifier {
    pub(crate) const fn new(hwnd_raw: isize) -> Self {
        Self { hwnd_raw }
    }
}

impl UiNotifier for Win32UiNotifier {
    fn notify_state_changed(&self) {
        notify_state_changed(self.hwnd_raw);
    }
}

pub(crate) fn notify_state_changed(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_STATE_CHANGED, WPARAM(0), LPARAM(0));
    }
}

pub(crate) fn notify_tray_click(hwnd_raw: isize, x: i32, y: i32, w: i32, h: i32) {
    if let Ok(mut guard) = tray_rect_lock().lock() {
        *guard = (x, y, w, h);
    }

    if hwnd_raw != 0 {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_TRAY_CLICK, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) fn get_tray_rect() -> (i32, i32, i32, i32) {
    tray_rect_lock().lock().map_or((0, 0, 0, 0), |guard| *guard)
}

fn stored_text(config: &AppConfig, kind: TextInputKind) -> Option<&str> {
    match kind {
        TextInputKind::DiscordAppId => config.discord_app_id.as_deref(),
        TextInputKind::TidalClientId => config.tidal_client_id.as_deref(),
        TextInputKind::TidalClientSecret => config.tidal_client_secret.as_ref().map(Secret::expose),
    }
}

fn text_inputs_for(config: &AppConfig) -> [TextInputState; 3] {
    TextInputKind::ALL.map(|kind| TextInputState::new(kind, stored_text(config, kind)))
}

impl FlyoutState {
    const fn cursor_for_control(&self, control: Option<ControlId>) -> HCURSOR {
        match cursor_kind_for_control(control) {
            CursorKind::Arrow => self.cursor_arrow,
            CursorKind::Hand => self.cursor_hand,
            CursorKind::IBeam => self.cursor_ibeam,
            CursorKind::NotAllowed => self.cursor_not_allowed,
        }
    }

    fn is_text_editing(&self) -> bool {
        self.active_text_input_control().is_some()
    }

    fn active_text_input(&mut self) -> Option<&mut TextInputState> {
        self.text_inputs.iter_mut().find(|input| input.focused)
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn start_animation_timer(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ID_ANIM, 16, None);
            }
        }
    }

    fn start_cursor_blink(&mut self) {
        self.cursor_blink_start = Instant::now();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ID_CURSOR, 530, None);
            }
        }
    }

    fn stop_cursor_blink(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ID_CURSOR);
            }
        }
    }

    fn save_and_broadcast_config(&mut self, source_control: Option<ControlId>) {
        self.config = self.config.clone().sanitized();
        diagnostics::set_file_logging_enabled(self.config.diagnostic_logging);
        match config::save_config(&self.config) {
            Ok(()) => {
                self.last_error_notice = None;
                self.last_error_control = None;
            }
            Err(err) => {
                diagnostics::log_error("ui", &format!("Failed to save config: {err:#}"));
                self.last_error_notice = Some(format!("Failed to save settings: {err}"));
                self.last_error_control = source_control;
            }
        }
        let _ = self
            .event_tx
            .send(AppEvent::ConfigUpdated(self.config.clone()));
        notify_state_changed(self.hwnd.0 as isize);
        self.invalidate();
    }

    fn finalize_country_input(&mut self) {
        if let Some(new_custom) = self
            .country_state
            .on_finalize(self.config.custom_country_code.as_deref())
            && self.config.custom_country_code != new_custom
        {
            self.config.custom_country_code = new_custom;
            self.save_and_broadcast_config(Some(ControlId::CountryInput));
        }
        self.invalidate();
    }

    fn finalize_text_input(&mut self) {
        let config = &mut self.config;
        if let Some(input) = self.text_inputs.iter_mut().find(|input| input.focused) {
            let kind = input.kind;
            let stored = stored_text(config, kind).map(str::to_owned);
            if let Some(value) = input.on_finalize(stored.as_deref())
                && value != stored
            {
                match kind {
                    TextInputKind::DiscordAppId => config.discord_app_id = value,
                    TextInputKind::TidalClientId => config.tidal_client_id = value,
                    TextInputKind::TidalClientSecret => {
                        config.tidal_client_secret = value.map(Secret::new);
                    }
                }
                self.save_and_broadcast_config(Some(ControlId::TextInput(kind)));
            }
        }
        self.invalidate();
    }

    fn finalize_active_inputs(&mut self) {
        if self.country_state.focused {
            self.finalize_country_input();
        }
        self.finalize_text_input();
        self.stop_cursor_blink();
    }

    fn should_tick_progress(&self, visible: bool) -> bool {
        visible
            && self.status_snapshot.read().is_ok_and(|snap| {
                snap.state == Some(PlaybackState::Playing) && snap.duration_ms > 0
            })
    }

    fn sync_progress_timer(&mut self, visible: bool) {
        let want = self.should_tick_progress(visible);
        if want && !self.progress_timer_active {
            if !self.hwnd.is_invalid() {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_ID_PROGRESS, PROGRESS_TICK_MS, None);
                }
                self.progress_timer_active = true;
            }
        } else if !want && self.progress_timer_active {
            self.stop_progress_timer();
        }
    }

    fn stop_progress_timer(&mut self) {
        if self.progress_timer_active {
            if !self.hwnd.is_invalid() {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ID_PROGRESS);
                }
            }
            self.progress_timer_active = false;
        }
    }

    fn selected_dropdown_index(&self, kind: DropdownKind) -> usize {
        match kind {
            DropdownKind::PauseBehavior => match self.config.pause_behavior {
                PauseBehavior::ShowPausedTimestamp => 0,
                PauseBehavior::ClearAfterDelay(_) => 1,
                PauseBehavior::ClearOnPause => 2,
            },
            DropdownKind::TrackLinks => TrackLinkMode::ALL
                .iter()
                .position(|&mode| mode == self.config.track_link_mode())
                .unwrap_or(1),
            DropdownKind::StatusDisplay => StatusDisplayMode::ALL
                .iter()
                .position(|&mode| mode == self.config.status_display)
                .unwrap_or(0),
        }
    }

    const fn dropdown_kind_for_trigger(control: ControlId) -> Option<DropdownKind> {
        match control {
            ControlId::DropdownPauseBehavior => Some(DropdownKind::PauseBehavior),
            ControlId::DropdownTrackLinks => Some(DropdownKind::TrackLinks),
            ControlId::DropdownStatusDisplay => Some(DropdownKind::StatusDisplay),
            _ => None,
        }
    }

    fn toggle_dropdown(&mut self, kind: DropdownKind, keyboard_focus: bool) {
        if self.open_dropdown == Some(kind) {
            self.open_dropdown = None;
            if keyboard_focus {
                self.focused_control = Some(kind.trigger_control());
            }
        } else {
            self.open_dropdown = Some(kind);
            self.dropdown_highlighted = self.selected_dropdown_index(kind);
            if keyboard_focus {
                self.focused_control = Some(kind.trigger_control());
            } else {
                self.focused_control = None;
            }
        }
        self.invalidate();
    }

    fn select_dropdown_option(&mut self, kind: DropdownKind, index: usize, keyboard_focus: bool) {
        match kind {
            DropdownKind::PauseBehavior => {
                let variants = PauseBehavior::variants(self.config.pause_behavior);
                if let Some(&chosen) = variants.get(index) {
                    self.config.pause_behavior = chosen;
                }
            }
            DropdownKind::TrackLinks => {
                if let Some(&chosen) = TrackLinkMode::ALL.get(index) {
                    self.config.set_track_link_mode(chosen);
                }
            }
            DropdownKind::StatusDisplay => {
                if let Some(&chosen) = StatusDisplayMode::ALL.get(index) {
                    self.config.status_display = chosen;
                }
            }
        }
        self.open_dropdown = None;
        self.hovered_control = Some(kind.trigger_control());
        self.focused_control = keyboard_focus.then(|| kind.trigger_control());
        self.save_and_broadcast_config(Some(kind.trigger_control()));
    }

    fn active_text_input_control(&self) -> Option<ControlId> {
        if self.country_state.focused {
            return Some(ControlId::CountryInput);
        }
        self.text_inputs
            .iter()
            .find(|input| input.focused)
            .map(|input| ControlId::TextInput(input.kind))
    }

    fn set_text_input_focus(&mut self, control: ControlId) {
        self.country_state.focused = control == ControlId::CountryInput;
        for input in &mut self.text_inputs {
            input.focused = control == ControlId::TextInput(input.kind);
        }
    }

    fn reset_state_on_hide(&mut self) {
        self.finalize_active_inputs();
        self.open_dropdown = None;
        self.dropdown_highlighted = 0;
        self.hovered_control = None;
        self.pressed_control = None;
        self.focused_control = None;
        self.last_error_notice = None;
        self.last_error_control = None;
        self.stop_progress_timer();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ID_ANIM);
        }
    }

    /// Frees GPU resources while the flyout is hidden.
    ///
    /// The graphics driver keeps its handles and memory for as long as the factory exists, so
    /// dropping only the render target would not release them.
    fn release_graphics(&mut self) {
        if self.render_resources.take().is_none() {
            return;
        }
        match create_d2d_factory() {
            Ok((factory, geometries)) => {
                self.d2d_factory = factory;
                self.geometries = geometries;
            }
            Err(err) => {
                diagnostics::log_warn("ui", &format!("Failed to renew Direct2D factory: {err:#}"));
            }
        }
    }

    fn quit(&self) -> WindowAction {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.event_tx.send(AppEvent::Shutdown);
        WindowAction {
            lresult: Some(LRESULT(0)),
            quit_code: Some(0),
            ..Default::default()
        }
    }

    fn focus_text_input(&mut self, control: ControlId, keyboard_focus: bool) -> bool {
        self.focused_control = keyboard_focus.then_some(control);
        if self.active_text_input_control() == Some(control) {
            return false;
        }
        self.finalize_active_inputs();
        self.set_text_input_focus(control);
        self.start_cursor_blink();
        self.invalidate();
        true
    }

    fn activate_control(
        &mut self,
        control: ControlId,
        from_keyboard: bool,
    ) -> Option<WindowAction> {
        match control {
            ControlId::CountryInput | ControlId::TextInput(_) => {
                let focus_window = self.focus_text_input(control, from_keyboard);
                return Some(WindowAction {
                    lresult: Some(LRESULT(0)),
                    focus_window,
                    ..Default::default()
                });
            }
            ControlId::TogglePresence => {
                self.config.presence_enabled = !self.config.presence_enabled;
                self.anims.presence.toggle(self.config.presence_enabled);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::ToggleAutostart => {
                let next = !self.autostart_enabled;
                match config::set_autostart(next) {
                    Ok(()) => {
                        self.autostart_enabled = next;
                        self.anims.autostart.toggle(next);
                        self.start_animation_timer();
                        self.last_error_notice = None;
                        self.last_error_control = None;
                        notify_state_changed(self.hwnd.0 as isize);
                    }
                    Err(err) => {
                        diagnostics::log_error(
                            "ui",
                            &format!("Failed to update autostart: {err:#}"),
                        );
                        self.last_error_notice = Some(format!("Failed to update autostart: {err}"));
                        self.last_error_control = Some(control);
                    }
                }
                self.invalidate();
            }
            ControlId::DropdownPauseBehavior => {
                self.toggle_dropdown(DropdownKind::PauseBehavior, from_keyboard);
            }
            ControlId::DropdownTrackLinks => {
                self.toggle_dropdown(DropdownKind::TrackLinks, from_keyboard);
            }
            ControlId::ToggleTimestamps => {
                self.config.show_timestamps = !self.config.show_timestamps;
                self.anims.timestamps.toggle(self.config.show_timestamps);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::DropdownStatusDisplay => {
                self.toggle_dropdown(DropdownKind::StatusDisplay, from_keyboard);
            }
            ControlId::DropdownOption(kind, idx) => {
                self.select_dropdown_option(kind, idx, from_keyboard);
            }
            ControlId::ToggleDiagnostics => {
                self.config.diagnostic_logging = !self.config.diagnostic_logging;
                self.anims
                    .diagnostics
                    .toggle(self.config.diagnostic_logging);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::ProviderUp(idx) if idx > 0 && idx < 3 => {
                self.config.swap_providers(idx, idx - 1);
                self.anims.swap_providers(idx, idx - 1);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::ProviderDown(idx) if idx < 2 => {
                self.config.swap_providers(idx, idx + 1);
                self.anims.swap_providers(idx, idx + 1);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::ProviderToggle(idx) if idx < 3 => {
                let next = !self.config.artwork_providers[idx].enabled;
                self.config.artwork_providers[idx].enabled = next;
                self.anims.providers[idx].toggle(next);
                self.start_animation_timer();
                self.save_and_broadcast_config(Some(control));
            }
            ControlId::QuitButton => {
                return Some(self.quit());
            }
            _ => {}
        }
        None
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Win32 WndProc message dispatch table"
    )]
    fn handle_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> WindowAction {
        match msg {
            WM_CREATE => {
                unsafe {
                    let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_DESTROY => {
                unsafe {
                    let _ = WTSUnRegisterSessionNotification(hwnd);
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_POWERBROADCAST => {
                let event_id = wparam.0 as u32;
                if event_id == PBT_APMRESUMEAUTOMATIC || event_id == PBT_APMSUSPEND {
                    let _ = self.event_tx.send(AppEvent::MediaChanged);
                }
                WindowAction {
                    lresult: Some(LRESULT(1)),
                    ..Default::default()
                }
            }
            WM_WTSSESSION_CHANGE => {
                if wparam.0 as u32 == WTS_SESSION_UNLOCK {
                    let _ = self.event_tx.send(AppEvent::MediaChanged);
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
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
                    self.invalidate();
                } else if wparam.0 == TIMER_ID_CURSOR {
                    if self.is_text_editing() {
                        self.invalidate();
                    } else {
                        self.stop_cursor_blink();
                    }
                } else if wparam.0 == TIMER_ID_PROGRESS {
                    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                    if self.should_tick_progress(visible) {
                        self.invalidate();
                    } else {
                        self.stop_progress_timer();
                    }
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_SHOWWINDOW => {
                self.sync_progress_timer(wparam.0 != 0);
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_ACTIVATE => {
                let active = (wparam.0 & 0xFFFF) as u32;
                if active == WA_INACTIVE {
                    self.reset_state_on_hide();
                    let mut cursor = POINT::default();
                    let on_tray = unsafe { GetCursorPos(&raw mut cursor).is_ok() }
                        && is_point_in_tray_rect(cursor.x, cursor.y, get_tray_rect());
                    self.suppressed_tray_reopen_until =
                        on_tray.then(|| Instant::now() + Duration::from_millis(250));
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
                    self.reset_state_on_hide();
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

                self.config = config::load_config();
                self.autostart_enabled = config::is_autostart_enabled();
                self.open_dropdown = None;
                self.dropdown_highlighted = 0;
                self.hovered_control = None;
                self.pressed_control = None;
                self.focused_control = None;
                self.last_error_notice = None;
                self.last_error_control = None;
                self.country_state =
                    CountryInputStateMachine::new(self.config.custom_country_code.as_deref());
                self.text_inputs = text_inputs_for(&self.config);
                self.anims
                    .sync_immediate(&self.config, self.autostart_enabled);
                let _ = self.event_tx.send(AppEvent::MediaChanged);
                self.sync_progress_timer(true);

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
                let (win_w, win_h) = flyout_pixel_size(dpi_x, mi.rcWork);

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
                    focus_window: true,
                    ..Default::default()
                }
            }
            WM_DPICHANGED => {
                let suggested = unsafe { *(lparam.0 as *const RECT) };
                let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let clamped = if unsafe { GetMonitorInfoW(hmonitor, &raw mut mi) }.as_bool() {
                    let (width, height) = flyout_pixel_size((wparam.0 & 0xFFFF) as u32, mi.rcWork);
                    let resized = RECT {
                        right: suggested.left + width,
                        bottom: suggested.top + height,
                        ..suggested
                    };
                    compute_clamped_dpi_rect(resized, mi.rcWork)
                } else {
                    suggested
                };
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    show_at: Some(ShowFlyoutAt {
                        x: clamped.left,
                        y: clamped.top,
                        w: clamped.right - clamped.left,
                        h: clamped.bottom - clamped.top,
                        invalidate: true,
                        bring_to_front: false,
                    }),
                    ..Default::default()
                }
            }
            WM_APP_STATE_CHANGED => {
                let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                self.sync_progress_timer(visible);
                if visible {
                    self.invalidate();
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_APP_THEME_CHANGED => {
                self.invalidate();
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
            WM_CLOSE => {
                // Only other programs, such as `taskkill`, can close the hidden flyout.
                if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                    return self.quit();
                }
                self.reset_state_on_hide();
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    hide_window: true,
                    ..Default::default()
                }
            }
            WM_QUERYENDSESSION => WindowAction {
                lresult: Some(LRESULT(1)),
                ..Default::default()
            },
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    return self.quit();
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
                let (dip_x, dip_y) = dip_coords_from_lparam(hwnd, lparam);
                let new_hover = hit_test(dip_x, dip_y, self.open_dropdown);
                let need_repaint = if let Some(ControlId::DropdownOption(kind, idx)) = new_hover
                    && self.open_dropdown == Some(kind)
                    && self.dropdown_highlighted != idx
                {
                    self.dropdown_highlighted = idx;
                    true
                } else {
                    new_hover != self.hovered_control
                };
                if new_hover != self.hovered_control {
                    self.hovered_control = new_hover;
                    let cursor = self.cursor_for_control(new_hover);
                    unsafe {
                        let _ = SetCursor(Some(cursor));
                    }
                }
                if need_repaint {
                    self.invalidate();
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
                let had_state =
                    self.hovered_control.take().is_some() || self.pressed_control.take().is_some();
                if had_state {
                    unsafe {
                        let _ = SetCursor(Some(self.cursor_arrow));
                    }
                    self.invalidate();
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_LBUTTONDOWN => {
                let (dip_x, dip_y) = dip_coords_from_lparam(hwnd, lparam);
                let clicked = hit_test(dip_x, dip_y, self.open_dropdown);
                let prev_pressed = self.pressed_control;
                self.pressed_control = clicked;
                self.hovered_control = clicked;

                if let Some(open_kind) = self.open_dropdown {
                    self.focused_control = None;
                    if let Some(ControlId::DropdownOption(kind, _)) = clicked
                        && kind == open_kind
                    {
                        if prev_pressed != self.pressed_control {
                            self.invalidate();
                        }
                    } else if let Some(trigger_kind) =
                        clicked.and_then(Self::dropdown_kind_for_trigger)
                    {
                        self.toggle_dropdown(trigger_kind, false);
                    } else {
                        self.open_dropdown = None;
                        self.hovered_control = hit_test(dip_x, dip_y, None);
                        self.pressed_control = self.hovered_control;
                        let cursor = self.cursor_for_control(self.hovered_control);
                        unsafe {
                            let _ = SetCursor(Some(cursor));
                        }
                        self.invalidate();
                    }
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }

                if matches!(
                    clicked,
                    Some(ControlId::CountryInput | ControlId::TextInput(_))
                ) {
                    let cleared_tab_focus = self.focused_control.take().is_some();
                    if let Some(ctrl) = clicked
                        && let Some(action) = self.activate_control(ctrl, false)
                    {
                        if cleared_tab_focus || prev_pressed != self.pressed_control {
                            self.invalidate();
                        }
                        return action;
                    }
                    self.invalidate();
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }

                self.finalize_active_inputs();
                if self.focused_control.is_some() {
                    self.focused_control = None;
                    self.invalidate();
                }

                if let Some(ctrl) = clicked {
                    if let Some(action) = self.activate_control(ctrl, false) {
                        return action;
                    }
                    if prev_pressed != self.pressed_control {
                        self.invalidate();
                    }
                } else if prev_pressed != self.pressed_control {
                    self.invalidate();
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_LBUTTONUP => {
                let prev_pressed = self.pressed_control.take();
                let (dip_x, dip_y) = dip_coords_from_lparam(hwnd, lparam);
                let released_on = hit_test(dip_x, dip_y, self.open_dropdown);

                if let Some(ControlId::DropdownOption(kind, idx)) = prev_pressed
                    && self.open_dropdown == Some(kind)
                {
                    if released_on == Some(ControlId::DropdownOption(kind, idx)) {
                        self.select_dropdown_option(kind, idx, false);
                        self.hovered_control = hit_test(dip_x, dip_y, None);
                    } else {
                        self.invalidate();
                    }
                } else if prev_pressed.is_some() {
                    self.invalidate();
                }

                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_CHAR => {
                if !self.is_text_editing() {
                    return WindowAction::default();
                }

                let ch = char::from_u32(wparam.0 as u32);
                match ch {
                    Some('\x08') => {
                        self.cursor_blink_start = Instant::now();
                        if self.country_state.focused {
                            let _ = self.country_state.on_backspace();
                        } else if let Some(input) = self.active_text_input() {
                            input.on_backspace();
                        }
                        self.invalidate();
                    }
                    Some(c) if self.country_state.focused && c.is_ascii_alphabetic() => {
                        self.cursor_blink_start = Instant::now();
                        let _ = self.country_state.on_char(c);
                        self.invalidate();
                    }
                    Some(c) => {
                        self.cursor_blink_start = Instant::now();
                        if let Some(input) = self.active_text_input() {
                            if c == CTRL_V {
                                if let Some(text) = clipboard::read_text(hwnd) {
                                    input.on_paste(&text);
                                }
                            } else {
                                input.on_char(c);
                            }
                            self.invalidate();
                        }
                    }
                    None => {}
                }
                WindowAction {
                    lresult: Some(LRESULT(0)),
                    ..Default::default()
                }
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_TAB.0 {
                    let active_input = self.active_text_input_control();
                    let current_focus = self.focused_control.or(active_input);
                    self.open_dropdown = None;
                    self.finalize_active_inputs();
                    let shift_down = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                    let next = next_focus_control(current_focus, shift_down);
                    self.focused_control = Some(next);
                    match next {
                        ControlId::CountryInput | ControlId::TextInput(_) => {
                            self.set_text_input_focus(next);
                            self.start_cursor_blink();
                        }
                        _ => {}
                    }
                    self.invalidate();
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }

                if vk == VK_DELETE.0 {
                    if self.country_state.focused {
                        self.country_state.text.clear();
                        self.cursor_blink_start = Instant::now();
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if let Some(input) = self.active_text_input() {
                        input.on_delete();
                        self.cursor_blink_start = Instant::now();
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                }

                if vk == VK_ESCAPE.0 {
                    if self.country_state.focused {
                        self.country_state
                            .on_escape(self.config.custom_country_code.as_deref());
                        self.stop_cursor_blink();
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if let Some(input) = self.text_inputs.iter_mut().find(|input| input.focused) {
                        input.on_escape(stored_text(&self.config, input.kind));
                        self.stop_cursor_blink();
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if let Some(open_kind) = self.open_dropdown.take() {
                        self.focused_control = Some(open_kind.trigger_control());
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    self.reset_state_on_hide();
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        hide_window: true,
                        ..Default::default()
                    };
                }

                if let Some(open_kind) = self.open_dropdown {
                    let option_count = open_kind.option_count();
                    if vk == VK_DOWN.0 {
                        self.dropdown_highlighted = (self.dropdown_highlighted + 1) % option_count;
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if vk == VK_UP.0 {
                        self.dropdown_highlighted =
                            (self.dropdown_highlighted + option_count - 1) % option_count;
                        self.invalidate();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                        let is_repeat = (lparam.0 & (1 << 30)) != 0;
                        if !is_repeat {
                            self.select_dropdown_option(open_kind, self.dropdown_highlighted, true);
                        }
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                }

                if vk == VK_DOWN.0
                    && !self.is_text_editing()
                    && let Some(focused) = self.focused_control
                    && let Some(kind) = Self::dropdown_kind_for_trigger(focused)
                {
                    self.toggle_dropdown(kind, true);
                    return WindowAction {
                        lresult: Some(LRESULT(0)),
                        ..Default::default()
                    };
                }

                if vk == VK_RETURN.0 {
                    if self.country_state.focused {
                        self.finalize_country_input();
                        self.stop_cursor_blink();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                    if self.active_text_input().is_some() {
                        self.finalize_text_input();
                        self.stop_cursor_blink();
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                }

                if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    let is_repeat = (lparam.0 & (1 << 30)) != 0;
                    if !self.is_text_editing()
                        && !is_repeat
                        && let Some(ctrl) = self.focused_control
                    {
                        if let Some(action) = self.activate_control(ctrl, true) {
                            return action;
                        }
                        return WindowAction {
                            lresult: Some(LRESULT(0)),
                            ..Default::default()
                        };
                    }
                }

                WindowAction::default()
            }
            _ => WindowAction::default(),
        }
    }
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
                    SWP_NOACTIVATE,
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
        let pending = cs.lpCreateParams.cast::<PendingFlyoutState>();
        // SAFETY: `FlyoutWindow::new` passes a pointer to its local `PendingFlyoutState`, which
        // outlives the `CreateWindowExW` call that sends this message.
        if let Some(mut state) = unsafe { pending.as_mut() }.and_then(Option::take) {
            state.get_mut().hwnd = hwnd;
            // From here on the window owns the state and frees it on WM_NCDESTROY.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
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
            let hides_window = action.hide_window;
            let result = apply_window_action(hwnd, action, msg, wparam, lparam);
            if hides_window && let Ok(mut state) = cell.try_borrow_mut() {
                state.release_graphics();
            }
            return result;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }));

    result.unwrap_or_else(|_| {
        diagnostics::log_error("ui", &format!("Panic in flyout_wnd_proc (msg={msg:#x})"));
        let state_ptr =
            unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<FlyoutState> };
        if let Some(cell) = unsafe { state_ptr.as_ref() }
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            state.render_resources = None;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    })
}

fn register_window_class() -> WinResult<()> {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if REGISTERED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }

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
        lpszClassName: FLYOUT_WINDOW_CLASS,
        hIconSm: HICON::default(),
    };

    let atom = unsafe { RegisterClassExW(&raw const wc) };
    if atom == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

fn create_d2d_factory() -> Result<(ID2D1Factory, CachedGeometries)> {
    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .context("failed to create Direct2D factory")?;
    let geometries =
        CachedGeometries::new(&factory).context("failed to create cached D2D geometries")?;
    Ok((factory, geometries))
}

/// State handed to `CreateWindowExW`; the window takes it out once `WM_NCCREATE` arrives.
type PendingFlyoutState = Option<Box<RefCell<FlyoutState>>>;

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

        let (d2d_factory, geometries) = create_d2d_factory()?;

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .context("failed to create DirectWrite factory")?;

        let formats = TextFormats::new(&dwrite_factory).context("failed to create text formats")?;

        let autostart_enabled = config::is_autostart_enabled();
        let country_state =
            CountryInputStateMachine::new(initial_config.custom_country_code.as_deref());
        let text_inputs = text_inputs_for(&initial_config);
        let anims = ToggleAnimations::new(&initial_config, autostart_enabled);
        let cursor_blink_start = Instant::now();
        let cursor_arrow = unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() };
        let cursor_hand = unsafe { LoadCursorW(None, IDC_HAND).unwrap_or(cursor_arrow) };
        let cursor_ibeam = unsafe { LoadCursorW(None, IDC_IBEAM).unwrap_or(cursor_arrow) };
        let cursor_not_allowed = unsafe { LoadCursorW(None, IDC_NO).unwrap_or(cursor_arrow) };

        let mut pending_state: PendingFlyoutState = Some(Box::new(RefCell::new(FlyoutState {
            hwnd: HWND::default(),
            d2d_factory,
            dwrite_factory,
            geometries,
            formats,
            render_resources: None,
            config: initial_config,
            autostart_enabled,
            status_snapshot,
            event_tx,
            running,
            hovered_control: None,
            pressed_control: None,
            focused_control: None,
            open_dropdown: None,
            dropdown_highlighted: 0,
            progress_timer_active: false,
            country_state,
            text_inputs,
            cursor_blink_start,
            anims,
            cursor_arrow,
            cursor_hand,
            cursor_ibeam,
            cursor_not_allowed,
            suppressed_tray_reopen_until: None,
            last_error_notice: None,
            last_error_control: None,
        })));

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                FLYOUT_WINDOW_CLASS,
                FLYOUT_WINDOW_TITLE,
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                WIDTH as i32,
                HEIGHT as i32,
                None,
                None,
                None,
                Some((&raw mut pending_state).cast_const().cast()),
            )
        }
        .context("failed to create flyout window")?;

        apply_dwm_window_style(hwnd);

        Ok(Self { hwnd })
    }

    pub(crate) fn hwnd_raw(&self) -> isize {
        self.hwnd.0 as isize
    }
}

pub(crate) fn window_content_scale(hwnd: HWND) -> f32 {
    let mut rect = RECT::default();
    let dpi = unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
        GetDpiForWindow(hwnd)
    };
    content_scale(dpi, rect.bottom - rect.top)
}

fn dip_coords_from_lparam(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let scale = window_content_scale(hwnd);
    let dip_x = f32::from((lparam.0 & 0xFFFF) as i16) / scale;
    let dip_y = f32::from(((lparam.0 >> 16) & 0xFFFF) as i16) / scale;
    (dip_x, dip_y)
}

fn apply_dwm_window_style(hwnd: HWND) {
    fn set_attr<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: &T) {
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attr,
                (&raw const *value).cast(),
                size_of_val(value) as u32,
            )
        };
    }

    set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL(1));
    set_attr(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
    set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW);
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
    use std::sync::mpsc::channel;

    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, SC_CLOSE, SW_SHOWNOACTIVATE, SendMessageW, WM_SYSCOMMAND,
    };

    use super::*;

    fn hidden_flyout(running: &Arc<AtomicBool>) -> FlyoutWindow {
        FlyoutWindow::new(
            AppConfig::default(),
            Arc::new(RwLock::new(UiStatusSnapshot::default())),
            channel().0,
            Arc::clone(running),
        )
        .expect("flyout window")
    }

    fn show_offscreen(flyout: &FlyoutWindow) {
        unsafe {
            SetWindowPos(
                flyout.hwnd,
                None,
                -10_000,
                -10_000,
                WIDTH as i32,
                HEIGHT as i32,
                SWP_NOACTIVATE,
            )
            .expect("move flyout off-screen");
            let _ = ShowWindow(flyout.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    #[test]
    fn closing_the_hidden_flyout_quits_the_app() {
        let running = Arc::new(AtomicBool::new(true));
        let flyout = hidden_flyout(&running);
        unsafe { SendMessageW(flyout.hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0))) };
        assert!(!running.load(Ordering::SeqCst));
    }

    #[test]
    fn closing_the_visible_flyout_only_hides_it() {
        let running = Arc::new(AtomicBool::new(true));
        let flyout = hidden_flyout(&running);
        for (msg, wparam) in [
            (WM_CLOSE, WPARAM(0)),
            (WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize)),
        ] {
            show_offscreen(&flyout);
            unsafe { SendMessageW(flyout.hwnd, msg, Some(wparam), Some(LPARAM(0))) };
            assert!(unsafe { IsWindow(Some(flyout.hwnd)) }.as_bool());
            assert!(!unsafe { IsWindowVisible(flyout.hwnd) }.as_bool());
        }
        assert!(running.load(Ordering::SeqCst));
    }

    #[test]
    fn hiding_releases_graphics_and_the_flyout_can_paint_again() {
        let flyout = hidden_flyout(&Arc::new(AtomicBool::new(true)));
        let state = unsafe {
            &*(GetWindowLongPtrW(flyout.hwnd, GWLP_USERDATA) as *const RefCell<FlyoutState>)
        };
        for _ in 0..2 {
            show_offscreen(&flyout);
            state.borrow_mut().paint();
            assert!(state.borrow().render_resources.is_some());
            unsafe { SendMessageW(flyout.hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0))) };
            assert!(state.borrow().render_resources.is_none());
        }
    }
}
