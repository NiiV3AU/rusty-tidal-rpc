use std::{
    cell::Cell,
    ffi::c_void,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicIsize, Ordering},
    },
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
            RECT, WPARAM,
        },
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
            DeleteObject, HBITMAP, HBRUSH, HGDIOBJ,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NOTIFY_ICON_DATA_FLAGS, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
                Shell_NotifyIconGetRect, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
                DestroyIcon, DestroyMenu, DestroyWindow, GWLP_USERDATA, GetCursorPos,
                GetWindowLongPtrW, HCURSOR, HICON, HMENU, ICONINFO, KillTimer, MF_CHECKED,
                MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassExW, RegisterWindowMessageW,
                SetForegroundWindow, SetMenuDefaultItem, SetTimer, SetWindowLongPtrW,
                TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
                TrackPopupMenuEx, WM_APP, WM_CLOSE, WM_LBUTTONUP, WM_NCDESTROY, WM_RBUTTONUP,
                WM_TIMER, WNDCLASS_STYLES, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, Error as WinError, GUID, PCWSTR, Result as WinResult, w},
};

use crate::platform::{
    branding::TRAY_HOST_WINDOW_CLASS, diagnostics, handover::WM_APP_SHOW_FLYOUT,
};

pub(crate) mod icon_svg;

const LOGO_TRAY_DARK_TASKBAR_SVG: &str = include_str!("../../assets/logo-tray.svg");
const LOGO_TRAY_LIGHT_TASKBAR_SVG: &str = include_str!("../../assets/logo-tray-light.svg");
const TRAY_ICON_SIZE: i32 = 32;
const TRAY_ICON_ID: u32 = 1;
const WM_APP_TRAY_ICON: u32 = WM_APP + 10;
/// Posted after the context menu closes, because its message loop bypasses the main loop.
pub(crate) const WM_APP_TRAY_MENU_CLOSED: u32 = WM_APP + 11;
const TIMER_ID_ADD_ICON: usize = 1;
const ADD_ICON_RETRY_MS: u32 = 2_000;
const MAX_ADD_ICON_RETRIES: u32 = 30;
const TRAY_HOST_WINDOW_TITLE: PCWSTR = w!("RustyTidalRpcTrayHost");

const MENU_CMD_OPEN_SETTINGS: u16 = 1;
const MENU_CMD_TOGGLE_PRESENCE: u16 = 2;
const MENU_CMD_TOGGLE_AUTOSTART: u16 = 3;
const MENU_CMD_QUIT: u16 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TrayStatus {
    #[default]
    Idle,
    Playing,
    Paused,
    Disconnected,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TrayAction {
    OpenFlyout { tray_rect: (i32, i32, i32, i32) },
    TogglePresence,
    ToggleAutostart,
    Quit,
}

#[derive(Clone, Copy, Debug, Default)]
struct TrayMenuState {
    presence_enabled: bool,
    autostart_enabled: bool,
}

struct TrayWindowState {
    taskbar_created_msg: u32,
    remaining_add_retries: Cell<u32>,
    tooltip_utf16: Arc<Mutex<[u16; 128]>>,
    icon_raw: Arc<AtomicIsize>,
    menu_state: Arc<Mutex<TrayMenuState>>,
    on_action: Box<dyn Fn(TrayAction) + Send + 'static>,
}

struct MenuGuard(HMENU);

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ::from(self.0));
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct NativeTray {
    hwnd: HWND,
    icon_raw: Arc<AtomicIsize>,
    menu_state: Arc<Mutex<TrayMenuState>>,
    tooltip_utf16: Arc<Mutex<[u16; 128]>>,
    light_theme: bool,
    status: TrayStatus,
    icon_synced: bool,
}

impl NativeTray {
    pub(crate) fn new<F>(
        tooltip: &str,
        light_theme: bool,
        status: TrayStatus,
        on_action: F,
    ) -> Result<Self>
    where
        F: Fn(TrayAction) + Send + 'static,
    {
        let hinstance = HINSTANCE::from(
            unsafe { GetModuleHandleW(None) }
                .context("GetModuleHandleW failed for tray host window")?,
        );

        register_tray_window_class(hinstance)
            .context("failed to register tray host window class")?;

        let hicon = create_tray_hicon(light_theme, status)?;
        let icon_raw = Arc::new(AtomicIsize::new(hicon.0 as isize));
        let menu_state = Arc::new(Mutex::new(TrayMenuState::default()));
        let encoded_tooltip = encode_tooltip_utf16(tooltip);
        let tooltip_utf16 = Arc::new(Mutex::new(encoded_tooltip));
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                TRAY_HOST_WINDOW_CLASS,
                TRAY_HOST_WINDOW_TITLE,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(hwnd) => hwnd,
            Err(err) => {
                let raw = icon_raw.swap(0, Ordering::AcqRel);
                if raw != 0 {
                    unsafe {
                        let _ = DestroyIcon(HICON(raw as *mut c_void));
                    }
                }
                return Err(err).context("failed to create tray host window");
            }
        };

        let state = Box::new(TrayWindowState {
            taskbar_created_msg,
            remaining_add_retries: Cell::new(MAX_ADD_ICON_RETRIES),
            tooltip_utf16: Arc::clone(&tooltip_utf16),
            icon_raw: Arc::clone(&icon_raw),
            menu_state: Arc::clone(&menu_state),
            on_action: Box::new(on_action),
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        }

        let mut tray = Self {
            hwnd,
            icon_raw,
            menu_state,
            tooltip_utf16,
            light_theme,
            status,
            icon_synced: false,
        };

        tray.icon_synced = register_icon(hwnd, hicon, &encoded_tooltip);
        if !tray.icon_synced {
            diagnostics::log_warn("tray", "Taskbar did not accept the tray icon yet; retrying");
            unsafe {
                SetTimer(Some(hwnd), TIMER_ID_ADD_ICON, ADD_ICON_RETRY_MS, None);
            }
        }
        Ok(tray)
    }

    pub(crate) fn set_theme_and_status(
        &mut self,
        light_theme: bool,
        status: TrayStatus,
    ) -> Result<()> {
        if self.icon_synced && self.light_theme == light_theme && self.status == status {
            return Ok(());
        }

        let new_hicon = create_tray_hicon(light_theme, status)?;
        let prev_icon = self.icon_raw.swap(new_hicon.0 as isize, Ordering::AcqRel);
        if prev_icon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(prev_icon as *mut c_void));
            }
        }

        self.light_theme = light_theme;
        self.status = status;

        let tooltip = current_tooltip(&self.tooltip_utf16);
        let nid = build_notify_icon_data(self.hwnd, NIF_ICON, new_hicon, &tooltip);
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const nid) }.as_bool() {
            self.icon_synced = true;
            return Ok(());
        }

        let add_nid = build_notify_icon_data(
            self.hwnd,
            NIF_MESSAGE | NIF_ICON | NIF_TIP,
            new_hicon,
            &tooltip,
        );
        if unsafe { Shell_NotifyIconW(NIM_ADD, &raw const add_nid) }.as_bool() {
            self.icon_synced = true;
            return Ok(());
        }

        self.icon_synced = false;
        anyhow::bail!("Shell_NotifyIconW(NIM_MODIFY) failed")
    }

    pub(crate) fn set_tooltip(&self, tooltip: &str) {
        let encoded = encode_tooltip_utf16(tooltip);
        {
            let mut stored = self
                .tooltip_utf16
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *stored == encoded {
                return;
            }
            *stored = encoded;
        }
        let nid = build_notify_icon_data(self.hwnd, NIF_TIP, HICON::default(), &encoded);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &raw const nid);
        }
    }

    /// Opens the settings flyout as if the tray icon had been clicked.
    pub(crate) fn request_flyout(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_APP_SHOW_FLYOUT, WPARAM(0), LPARAM(0));
        }
    }

    pub(crate) fn set_menu_state(&self, presence_enabled: bool, autostart_enabled: bool) {
        let mut guard = self
            .menu_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.presence_enabled = presence_enabled;
        guard.autostart_enabled = autostart_enabled;
    }
}

impl Drop for NativeTray {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            let nid = build_notify_icon_data(
                self.hwnd,
                NOTIFY_ICON_DATA_FLAGS::default(),
                HICON::default(),
                &[0_u16; 128],
            );
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &raw const nid);
            }
        }

        let prev_icon = self.icon_raw.swap(0, Ordering::AcqRel);
        if prev_icon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(prev_icon as *mut c_void));
            }
        }

        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

pub(crate) fn render_tray_rgba(light_theme: bool) -> Result<Vec<u8>> {
    let svg = if light_theme {
        LOGO_TRAY_LIGHT_TASKBAR_SVG
    } else {
        LOGO_TRAY_DARK_TASKBAR_SVG
    };
    icon_svg::render_tray_svg_rgba(svg)
}

pub(crate) const fn resolve_tray_rect(
    icon_rect: Option<RECT>,
    cursor_pos: Option<POINT>,
) -> (i32, i32, i32, i32) {
    if let Some(rect) = icon_rect {
        let width = rect.right.saturating_sub(rect.left);
        let height = rect.bottom.saturating_sub(rect.top);
        if width > 0 && height > 0 {
            return (rect.left, rect.top, width, height);
        }
    }
    match cursor_pos {
        Some(pt) => (pt.x.saturating_sub(1), pt.y.saturating_sub(1), 2, 2),
        None => (0, 0, 0, 0),
    }
}

pub(crate) fn rgba_to_hicon(rgba: &[u8], width: i32, height: i32) -> Result<HICON> {
    if width <= 0 || height <= 0 {
        anyhow::bail!("tray icon dimensions must be positive: {width}x{height}");
    }

    let w_usize = usize::try_from(width).context("invalid tray icon width")?;
    let h_usize = usize::try_from(height).context("invalid tray icon height")?;
    let expected_len = w_usize
        .checked_mul(h_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("tray icon dimensions overflow")?;

    if rgba.len() != expected_len {
        anyhow::bail!(
            "expected {expected_len} RGBA bytes for {width}x{height} icon, got {}",
            rgba.len()
        );
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let color_bitmap = unsafe {
        CreateDIBSection(
            None,
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits_ptr,
            None,
            0,
        )
    }
    .context("CreateDIBSection failed for tray icon")?;
    let color_guard = BitmapGuard(color_bitmap);

    if bits_ptr.is_null() {
        anyhow::bail!("CreateDIBSection returned a null pixel buffer");
    }

    let dst = unsafe { slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), expected_len) };
    for (src_px, dst_px) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        dst_px[0] = src_px[2];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[0];
        dst_px[3] = src_px[3];
    }

    let mask_bitmap = unsafe { CreateBitmap(width, height, 1, 1, None) };
    if mask_bitmap.is_invalid() {
        anyhow::bail!("CreateBitmap failed for tray icon mask");
    }
    let mask_guard = BitmapGuard(mask_bitmap);

    let icon_info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bitmap,
        hbmColor: color_bitmap,
    };

    let hicon = unsafe { CreateIconIndirect(&raw const icon_info) }
        .context("CreateIconIndirect failed for tray icon")?;
    drop(mask_guard);
    drop(color_guard);

    if hicon.is_invalid() {
        anyhow::bail!("CreateIconIndirect returned an invalid HICON");
    }

    Ok(hicon)
}

fn create_tray_hicon(light_theme: bool, status: TrayStatus) -> Result<HICON> {
    let mut rgba = render_tray_rgba(light_theme)?;
    icon_svg::apply_status_badge(&mut rgba, status);
    rgba_to_hicon(&rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
}

fn current_tooltip(shared: &Mutex<[u16; 128]>) -> [u16; 128] {
    *shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn encode_tooltip_utf16(tooltip: &str) -> [u16; 128] {
    let mut buf = [0_u16; 128];
    let mut len = 0_usize;
    for unit in tooltip.encode_utf16() {
        if len >= 127 {
            break;
        }
        buf[len] = unit;
        len += 1;
    }
    if len == 127 && (0xD800..=0xDBFF).contains(&buf[126]) {
        buf[126] = 0;
    }
    buf
}

fn build_notify_icon_data(
    hwnd: HWND,
    flags: NOTIFY_ICON_DATA_FLAGS,
    icon: HICON,
    tooltip_utf16: &[u16; 128],
) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: flags,
        uCallbackMessage: WM_APP_TRAY_ICON,
        hIcon: icon,
        szTip: *tooltip_utf16,
        ..Default::default()
    }
}

fn register_icon(hwnd: HWND, icon: HICON, tooltip_utf16: &[u16; 128]) -> bool {
    let flags = if icon.is_invalid() {
        NIF_MESSAGE | NIF_TIP
    } else {
        NIF_MESSAGE | NIF_ICON | NIF_TIP
    };
    let nid = build_notify_icon_data(hwnd, flags, icon, tooltip_utf16);
    unsafe { Shell_NotifyIconW(NIM_ADD, &raw const nid) }.as_bool()
        || unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const nid) }.as_bool()
}

fn retry_register_icon(hwnd: HWND, state: &TrayWindowState) {
    let remaining = state.remaining_add_retries.get().saturating_sub(1);
    state.remaining_add_retries.set(remaining);
    let icon = HICON(state.icon_raw.load(Ordering::Acquire) as *mut c_void);
    let registered = register_icon(hwnd, icon, &current_tooltip(&state.tooltip_utf16));
    if registered {
        diagnostics::log_info("tray", "Tray icon registered after retry");
    } else if remaining == 0 {
        diagnostics::log_error("tray", "Giving up on the tray icon until Explorer restarts");
    }
    if registered || remaining == 0 {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ID_ADD_ICON);
        }
    }
}

fn query_tray_rect(hwnd: HWND, cursor_fallback: Option<POINT>) -> (i32, i32, i32, i32) {
    let identifier = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        guidItem: GUID::zeroed(),
    };
    let icon_rect = unsafe { Shell_NotifyIconGetRect(&raw const identifier) }.ok();
    let cursor_pos = cursor_fallback.or_else(|| {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&raw mut pt) }.ok().map(|()| pt)
    });
    resolve_tray_rect(icon_rect, cursor_pos)
}

fn show_context_menu(hwnd: HWND, state: &TrayWindowState) {
    let (presence_enabled, autostart_enabled) = {
        let guard = state
            .menu_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (guard.presence_enabled, guard.autostart_enabled)
    };

    let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else {
        diagnostics::log_warn("tray", "CreatePopupMenu failed for tray context menu");
        return;
    };
    let menu_guard = MenuGuard(hmenu);

    let presence_flags = if presence_enabled {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let autostart_flags = if autostart_enabled {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };

    let populated = unsafe {
        AppendMenuW(
            hmenu,
            MF_STRING,
            usize::from(MENU_CMD_OPEN_SETTINGS),
            w!("Open Settings"),
        )
        .is_ok()
            && SetMenuDefaultItem(hmenu, u32::from(MENU_CMD_OPEN_SETTINGS), 0).is_ok()
            && AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null()).is_ok()
            && AppendMenuW(
                hmenu,
                presence_flags,
                usize::from(MENU_CMD_TOGGLE_PRESENCE),
                w!("Discord Presence"),
            )
            .is_ok()
            && AppendMenuW(
                hmenu,
                autostart_flags,
                usize::from(MENU_CMD_TOGGLE_AUTOSTART),
                w!("Start with Windows"),
            )
            .is_ok()
            && AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null()).is_ok()
            && AppendMenuW(hmenu, MF_STRING, usize::from(MENU_CMD_QUIT), w!("Quit")).is_ok()
    };
    if !populated {
        diagnostics::log_warn("tray", "Failed to populate tray context menu");
        return;
    }

    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
        return;
    }

    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    let flags =
        (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0;
    let selected = unsafe { TrackPopupMenuEx(hmenu, flags, cursor.x, cursor.y, hwnd, None) };
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_TRAY_MENU_CLOSED, WPARAM(0), LPARAM(0));
    }

    drop(menu_guard);

    let Ok(cmd) = u16::try_from(selected.0) else {
        return;
    };
    let action = match cmd {
        MENU_CMD_OPEN_SETTINGS => TrayAction::OpenFlyout {
            tray_rect: query_tray_rect(hwnd, Some(cursor)),
        },
        MENU_CMD_TOGGLE_PRESENCE => TrayAction::TogglePresence,
        MENU_CMD_TOGGLE_AUTOSTART => TrayAction::ToggleAutostart,
        MENU_CMD_QUIT => TrayAction::Quit,
        _ => return,
    };
    (state.on_action)(action);
}

fn register_tray_window_class(hinstance: HINSTANCE) -> WinResult<()> {
    static REGISTERED: Mutex<bool> = Mutex::new(false);
    let mut guard = REGISTERED.lock().unwrap_or_else(PoisonError::into_inner);
    if *guard {
        return Ok(());
    }

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: WNDCLASS_STYLES::default(),
        lpfnWndProc: Some(tray_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: HICON::default(),
        hCursor: HCURSOR::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: TRAY_HOST_WINDOW_CLASS,
        hIconSm: HICON::default(),
    };

    let atom = unsafe { RegisterClassExW(&raw const wc) };
    if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        return Err(WinError::from_thread());
    }
    *guard = true;
    drop(guard);
    Ok(())
}

fn tray_wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut TrayWindowState;
        if !ptr.is_null() {
            let state = unsafe { Box::from_raw(ptr) };
            let leftover_icon = state.icon_raw.swap(0, Ordering::AcqRel);
            if leftover_icon != 0 {
                unsafe {
                    let _ = DestroyIcon(HICON(leftover_icon as *mut c_void));
                }
            }
            drop(state);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const TrayWindowState;
    let Some(state) = (unsafe { state_ptr.as_ref() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
        let icon = HICON(state.icon_raw.load(Ordering::Acquire) as *mut c_void);
        if !register_icon(hwnd, icon, &current_tooltip(&state.tooltip_utf16)) {
            diagnostics::log_warn(
                "tray",
                "Failed to re-register tray icon on TaskbarCreated broadcast",
            );
        }
        return LRESULT(0);
    }

    if msg == WM_TIMER && wparam.0 == TIMER_ID_ADD_ICON {
        retry_register_icon(hwnd, state);
        return LRESULT(0);
    }

    if msg == WM_APP_SHOW_FLYOUT {
        let tray_rect = query_tray_rect(hwnd, None);
        (state.on_action)(TrayAction::OpenFlyout { tray_rect });
        return LRESULT(0);
    }

    if msg == WM_CLOSE {
        (state.on_action)(TrayAction::Quit);
        return LRESULT(0);
    }

    if msg == WM_APP_TRAY_ICON {
        match lparam.0 as u32 {
            WM_LBUTTONUP => {
                let tray_rect = query_tray_rect(hwnd, None);
                (state.on_action)(TrayAction::OpenFlyout { tray_rect });
            }
            WM_RBUTTONUP => {
                show_context_menu(hwnd, state);
            }
            _ => {}
        }
        return LRESULT(0);
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        tray_wnd_proc_inner(hwnd, msg, wparam, lparam)
    }));
    result.unwrap_or_else(|_| {
        diagnostics::log_error("tray", &format!("Panic in tray_wnd_proc (msg={msg:#x})"));
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

    use super::*;

    const fn get_pixel(rgba: &[u8], x: usize, y: usize) -> [u8; 4] {
        let offset = (y * 32 + x) * 4;
        [
            rgba[offset],
            rgba[offset + 1],
            rgba[offset + 2],
            rgba[offset + 3],
        ]
    }

    #[test]
    fn host_window_answers_requests_from_a_second_start() {
        let hinstance = HINSTANCE::from(unsafe { GetModuleHandleW(None) }.expect("module handle"));
        register_tray_window_class(hinstance).expect("window class");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                TRAY_HOST_WINDOW_CLASS,
                TRAY_HOST_WINDOW_TITLE,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .expect("host window");
        let (action_tx, action_rx) = channel();
        let state = Box::new(TrayWindowState {
            taskbar_created_msg: 0,
            remaining_add_retries: Cell::new(0),
            tooltip_utf16: Arc::new(Mutex::new([0; 128])),
            icon_raw: Arc::default(),
            menu_state: Arc::default(),
            on_action: Box::new(move |action| {
                let _ = action_tx.send(action);
            }),
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize) };

        unsafe { SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0))) };

        assert_eq!(action_rx.try_recv(), Ok(TrayAction::Quit));

        unsafe { SendMessageW(hwnd, WM_APP_SHOW_FLYOUT, Some(WPARAM(0)), Some(LPARAM(0))) };
        assert!(matches!(
            action_rx.try_recv(),
            Ok(TrayAction::OpenFlyout { .. })
        ));
        assert!(unsafe { IsWindow(Some(hwnd)) }.as_bool());
        unsafe { DestroyWindow(hwnd) }.expect("destroy host window");
    }

    #[test]
    fn render_tray_dark_taskbar_svg() {
        let rgba = render_tray_rgba(false).expect("render dark tray svg");
        assert_eq!(get_pixel(&rgba, 11, 11), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 21, 11), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 11, 19), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 21, 19), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 16, 14), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 11, 7), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 21, 7), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn render_tray_light_taskbar_svg() {
        let rgba = render_tray_rgba(true).expect("render light tray svg");
        assert_eq!(get_pixel(&rgba, 11, 11), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 21, 11), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 11, 19), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 21, 19), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 16, 14), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 11, 7), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 21, 7), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn apply_status_badge_idle_leaves_base_svg_clean() {
        let base = render_tray_rgba(false).expect("render dark tray svg");
        let mut badged = base.clone();
        icon_svg::apply_status_badge(&mut badged, TrayStatus::Idle);
        assert_eq!(badged, base);
    }

    #[test]
    fn apply_status_badge_draws_expected_colors_and_backing_ring() {
        let cases = [
            (TrayStatus::Playing, [51, 255, 238, 255]),
            (TrayStatus::Paused, [255, 159, 64, 255]),
            (TrayStatus::Disconnected, [232, 17, 35, 255]),
            (TrayStatus::Disabled, [128, 128, 136, 255]),
        ];

        for (status, expected_dot) in cases {
            let mut rgba = render_tray_rgba(false).expect("render dark tray svg");
            icon_svg::apply_status_badge(&mut rgba, status);

            assert_eq!(get_pixel(&rgba, 25, 25), expected_dot);
            assert_eq!(get_pixel(&rgba, 21, 25), [18, 18, 22, 255]);
            assert_eq!(get_pixel(&rgba, 11, 11), [255, 255, 255, 255]);
            assert_eq!(get_pixel(&rgba, 0, 0), [0, 0, 0, 0]);
        }

        let mut short = vec![0_u8; 16];
        icon_svg::apply_status_badge(&mut short, TrayStatus::Playing);
        assert_eq!(short, vec![0_u8; 16]);
    }

    #[test]
    fn resolve_tray_rect_uses_valid_icon_rect() {
        let rect = RECT {
            left: 1760,
            top: 1032,
            right: 1792,
            bottom: 1080,
        };
        let cursor = POINT { x: 100, y: 200 };
        assert_eq!(
            resolve_tray_rect(Some(rect), Some(cursor)),
            (1760, 1032, 32, 48)
        );
    }

    #[test]
    fn resolve_tray_rect_falls_back_to_cursor_on_missing_or_empty_rect() {
        let cursor = POINT { x: 1810, y: 1055 };

        assert_eq!(resolve_tray_rect(None, Some(cursor)), (1809, 1054, 2, 2));
        assert_eq!(
            resolve_tray_rect(
                Some(RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                }),
                Some(cursor),
            ),
            (1809, 1054, 2, 2)
        );
        assert_eq!(
            resolve_tray_rect(
                Some(RECT {
                    left: 100,
                    top: 100,
                    right: 100,
                    bottom: 132,
                }),
                Some(cursor),
            ),
            (1809, 1054, 2, 2)
        );
        assert_eq!(
            resolve_tray_rect(
                Some(RECT {
                    left: 100,
                    top: 100,
                    right: 80,
                    bottom: 132,
                }),
                Some(cursor),
            ),
            (1809, 1054, 2, 2)
        );
        assert_eq!(
            resolve_tray_rect(
                Some(RECT {
                    left: 100,
                    top: 100,
                    right: 132,
                    bottom: 100,
                }),
                Some(cursor),
            ),
            (1809, 1054, 2, 2)
        );
        assert_eq!(resolve_tray_rect(None, None), (0, 0, 0, 0));
    }

    #[test]
    fn encode_tooltip_utf16_truncates_safely_at_nul_boundary() {
        let ascii = "Rusty TIDAL RPC";
        let encoded = encode_tooltip_utf16(ascii);
        assert_eq!(encoded[15], 0);
        assert_eq!(String::from_utf16_lossy(&encoded[..15]), ascii);

        let mut boundary_surrogates = "a".repeat(126);
        boundary_surrogates.push('🎵');
        let encoded_boundary = encode_tooltip_utf16(&boundary_surrogates);
        assert_eq!(encoded_boundary[126], 0);
        assert_eq!(encoded_boundary[127], 0);
    }
}
