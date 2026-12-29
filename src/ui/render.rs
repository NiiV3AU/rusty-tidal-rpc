use std::{borrow::Cow, time::Instant};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct2D::{
                Common::{D2D_RECT_F, D2D_SIZE_U},
                D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
                D2D1_RENDER_TARGET_PROPERTIES, ID2D1HwndRenderTarget, ID2D1PathGeometry,
                ID2D1SolidColorBrush,
            },
            DirectWrite::IDWriteFactory,
        },
        UI::WindowsAndMessaging::{GetClientRect, KillTimer},
    },
    core::{PCWSTR, w},
};
use windows_numerics::Vector2;

use crate::{
    config::{self, AppConfig, ArtworkProvider, PauseBehavior, StatusDisplayMode, TrackLinkMode},
    model::{ArtworkStatus, DiscordConnectionState, PlaybackState, UiStatusSnapshot, unix_now_ms},
    platform::{diagnostics, region::system_country_code},
    ui::{
        layout::{
            CARD_BOTTOM, CARD_CONTENT_LEFT, CARD_CONTENT_RIGHT, CARD_CONTENT_TOP, CARD_LEFT,
            CARD_RADIUS, CARD_RIGHT, CARD_TOP, CONTROL_RIGHT, COUNTRY_INPUT_LEFT, CYCLE_BADGE_LEFT,
            ControlId, DropdownKind, FOOTER_BOTTOM, FOOTER_TOP, GENERAL_TITLE_TOP,
            HEADER_CONTROL_RADIUS, HEIGHT, PROGRESS_BAR_BOTTOM, PROGRESS_BAR_TOP,
            PROVIDERS_ROW_START_Y, PROVIDERS_ROW_STRIDE, PROVIDERS_TITLE_TOP, ROW_AUTOSTART_TOP,
            ROW_COUNTRY_INPUT_TOP, ROW_DIAGNOSTICS_TOP, ROW_HEIGHT, ROW_PAUSE_BEHAVIOR_TOP,
            ROW_PRESENCE_TOP, ROW_STATUS_DISPLAY_TOP, ROW_TIMESTAMPS_TOP, ROW_TRACK_LINKS_TOP,
            STATUS_CAPSULE_BOTTOM, STATUS_CAPSULE_LEFT, STATUS_CAPSULE_RIGHT, STATUS_CAPSULE_TOP,
            TEXT_INPUT_LEFT, TRACK_SUBTITLE_BOTTOM, TRACK_SUBTITLE_TOP, TRACK_TITLE_BOTTOM,
            TRACK_TITLE_TOP, TextInputKind, WIDTH, dropdown_menu_rect, dropdown_option_rect,
            tooltip_for_control,
        },
        state::FlyoutState,
        theme::{
            RenderResources, TextFormats, draw_chevron, draw_focus_ring, draw_pill_toggle,
            draw_rounded, draw_text_str, draw_text_wide, fill_circle, fill_diamond, fill_rounded,
            measure_caret_x, rgba,
        },
        window::{D2DERR_RECREATE_TARGET_CODE, TIMER_ID_ANIM, window_content_scale},
    },
};

const TOOLTIP_WIDTH: f32 = 234.0;

struct PaintCtx<'a> {
    target: &'a ID2D1HwndRenderTarget,
    resources: &'a RenderResources,
    formats: &'a TextFormats,
    dwrite: &'a IDWriteFactory,
    hovered: Option<ControlId>,
    pressed: Option<ControlId>,
    focused: Option<ControlId>,
    blink_visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlBorderStyle {
    Idle,
    Saved,
    Hover,
    Active,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlSurfaceStyle {
    Idle,
    Hover,
    Active,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InteractionState {
    hovered: bool,
    pressed: bool,
    focused: bool,
}

impl InteractionState {
    fn for_control(ctx: &PaintCtx<'_>, control: ControlId) -> Self {
        let hovered = ctx.hovered == Some(control);
        let pressed = hovered && ctx.pressed == Some(control);
        let focused = ctx.focused == Some(control);
        Self {
            hovered,
            pressed,
            focused,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InputContentState {
    editing: bool,
    is_empty: bool,
    is_valid: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DropdownVisualState {
    surface: ControlSurfaceStyle,
    border: ControlBorderStyle,
    show_focus_ring: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputVisualState {
    surface: ControlSurfaceStyle,
    border: ControlBorderStyle,
    show_focus_ring: bool,
    caret_is_focus_accent: bool,
}

const fn dropdown_visual_state(
    is_open: bool,
    interaction: InteractionState,
) -> DropdownVisualState {
    let surface = if interaction.pressed || (is_open && !interaction.focused) {
        ControlSurfaceStyle::Active
    } else if is_open || interaction.hovered {
        ControlSurfaceStyle::Hover
    } else {
        ControlSurfaceStyle::Idle
    };

    let border = if interaction.pressed || is_open {
        ControlBorderStyle::Active
    } else if interaction.hovered {
        ControlBorderStyle::Hover
    } else {
        ControlBorderStyle::Idle
    };

    DropdownVisualState {
        surface,
        border,
        show_focus_ring: interaction.focused,
    }
}

const fn input_visual_state(
    content: InputContentState,
    interaction: InteractionState,
) -> InputVisualState {
    let surface = if content.editing || interaction.pressed {
        ControlSurfaceStyle::Active
    } else if interaction.hovered {
        ControlSurfaceStyle::Hover
    } else {
        ControlSurfaceStyle::Idle
    };

    let border = if content.editing {
        if !content.is_empty && !content.is_valid {
            ControlBorderStyle::Warning
        } else {
            ControlBorderStyle::Active
        }
    } else if !content.is_empty && !content.is_valid {
        ControlBorderStyle::Error
    } else if interaction.pressed {
        ControlBorderStyle::Active
    } else if interaction.hovered {
        ControlBorderStyle::Hover
    } else if !content.is_empty {
        ControlBorderStyle::Saved
    } else {
        ControlBorderStyle::Idle
    };

    InputVisualState {
        surface,
        border,
        show_focus_ring: interaction.focused,
        caret_is_focus_accent: interaction.focused,
    }
}

const fn control_border_brush(
    resources: &RenderResources,
    style: ControlBorderStyle,
) -> &ID2D1SolidColorBrush {
    match style {
        ControlBorderStyle::Idle => &resources.brush_card_border,
        ControlBorderStyle::Saved => &resources.brush_input_saved_border,
        ControlBorderStyle::Hover => &resources.brush_control_hover_border,
        ControlBorderStyle::Active => &resources.brush_control_active_border,
        ControlBorderStyle::Warning => &resources.brush_amber,
        ControlBorderStyle::Error => &resources.brush_red,
    }
}

struct TextInputView<'a> {
    row_top: f32,
    input_left: f32,
    label: PCWSTR,
    text: &'a str,
    placeholder: &'a str,
    editing: bool,
    is_valid: bool,
    control: ControlId,
}

pub(crate) fn compute_progress_ratio(position_ms: i64, duration_ms: i64) -> Option<f32> {
    if duration_ms <= 0 {
        return None;
    }
    Some((position_ms.clamp(0, duration_ms) as f32) / (duration_ms as f32))
}

pub(crate) fn format_track_progress(position_ms: i64, duration_ms: i64) -> Option<String> {
    if duration_ms <= 0 {
        return None;
    }
    let pos_secs = position_ms.clamp(0, duration_ms) / 1_000;
    let dur_secs = duration_ms / 1_000;
    Some(format!(
        "{:02}:{:02} / {:02}:{:02}",
        pos_secs / 60,
        pos_secs % 60,
        dur_secs / 60,
        dur_secs % 60
    ))
}

fn format_status_capsule_tooltip(
    snapshot: &UiStatusSnapshot,
    last_error_notice: Option<&str>,
) -> String {
    let discord_reason = match snapshot.discord_state {
        DiscordConnectionState::Connected => "Discord: Connected",
        DiscordConnectionState::IdleCleared => "Discord: Idle",
        DiscordConnectionState::PausedCleared => "Discord: Hidden",
        DiscordConnectionState::Disabled => "Discord: Off",
        DiscordConnectionState::Stopped => "Discord: Stopped",
        DiscordConnectionState::Disconnected => {
            if snapshot.state.is_some() {
                "Discord: Connecting..."
            } else {
                "Discord: Disconnected"
            }
        }
    };

    let artwork_reason = match snapshot.artwork_status {
        ArtworkStatus::Idle => Cow::Borrowed("Cover: None yet"),
        ArtworkStatus::Searching => Cow::Borrowed("Cover: Searching..."),
        ArtworkStatus::Resolved(provider) => {
            Cow::Owned(format!("Cover: {}", provider.short_badge()))
        }
        ArtworkStatus::NoProvidersEnabled => Cow::Borrowed("Cover: No source ready"),
        ArtworkStatus::NotFound => Cow::Borrowed("Cover: Not found"),
        ArtworkStatus::Error => Cow::Borrowed("Cover: Search failed"),
    };

    let mut details = format!("{discord_reason} • {artwork_reason}");
    if let Some(err) = last_error_notice {
        details.push('\n');
        details.push_str(err);
    } else if let Some(note) = snapshot.status_note.as_deref().filter(|s| !s.is_empty()) {
        details.push('\n');
        details.push_str(note);
    }
    details
}

pub(crate) fn resolve_footer_tooltip(
    active_control: Option<ControlId>,
    snapshot: &UiStatusSnapshot,
    last_error_notice: Option<&str>,
    last_error_control: Option<ControlId>,
) -> (Cow<'static, str>, bool) {
    if active_control == Some(ControlId::StatusCapsule) {
        return (
            Cow::Owned(format_status_capsule_tooltip(snapshot, last_error_notice)),
            last_error_notice.is_some(),
        );
    }

    if let Some(err) = last_error_notice
        && (active_control.is_none() || active_control == last_error_control)
    {
        return (Cow::Owned(err.to_owned()), true);
    }

    (Cow::Borrowed(tooltip_for_control(active_control)), false)
}

const fn discord_capsule_style<'a>(
    snapshot: &UiStatusSnapshot,
    presence_enabled: bool,
    resources: &'a RenderResources,
) -> (&'a ID2D1SolidColorBrush, &'a ID2D1SolidColorBrush) {
    match snapshot.discord_state {
        DiscordConnectionState::Connected => {
            (&resources.brush_turquoise, &resources.brush_text_white)
        }
        DiscordConnectionState::PausedCleared => {
            (&resources.brush_amber, &resources.brush_text_muted)
        }
        DiscordConnectionState::IdleCleared => {
            (&resources.brush_text_muted, &resources.brush_text_muted)
        }
        DiscordConnectionState::Disabled => {
            (&resources.brush_text_muted, &resources.brush_text_dim)
        }
        DiscordConnectionState::Stopped => {
            (&resources.brush_status_error, &resources.brush_text_muted)
        }
        DiscordConnectionState::Disconnected => {
            if snapshot.state.is_some() && presence_enabled {
                (&resources.brush_status_error, &resources.brush_text_muted)
            } else {
                (&resources.brush_status_error_dim, &resources.brush_text_dim)
            }
        }
    }
}

fn draw_toggle_row(
    ctx: &PaintCtx<'_>,
    row_top: f32,
    label: PCWSTR,
    control: ControlId,
    anim_t: f32,
) {
    draw_text_wide(
        ctx.target,
        label,
        &ctx.formats.label,
        D2D_RECT_F {
            left: 16.0,
            top: row_top,
            right: 280.0,
            bottom: row_top + ROW_HEIGHT,
        },
        &ctx.resources.brush_text_white,
    );
    let pill_rect = D2D_RECT_F {
        left: 298.0,
        top: row_top + 1.0,
        right: CONTROL_RIGHT,
        bottom: row_top + ROW_HEIGHT - 1.0,
    };
    draw_pill_toggle(
        ctx.target,
        ctx.resources,
        pill_rect,
        anim_t,
        ctx.hovered == Some(control),
    );
    if ctx.focused == Some(control) {
        draw_focus_ring(
            ctx.target,
            pill_rect,
            (pill_rect.bottom - pill_rect.top) / 2.0,
            &ctx.resources.brush_input_focus,
        );
    }
}

fn draw_dropdown_row(
    ctx: &PaintCtx<'_>,
    chevron: &ID2D1PathGeometry,
    row_top: f32,
    label: PCWSTR,
    value: &str,
    control: ControlId,
    is_open: bool,
) {
    draw_text_wide(
        ctx.target,
        label,
        &ctx.formats.label,
        D2D_RECT_F {
            left: 16.0,
            top: row_top,
            right: CYCLE_BADGE_LEFT - 6.0,
            bottom: row_top + ROW_HEIGHT,
        },
        &ctx.resources.brush_text_white,
    );
    let badge_rect = D2D_RECT_F {
        left: CYCLE_BADGE_LEFT,
        top: row_top + 1.0,
        right: CONTROL_RIGHT,
        bottom: row_top + ROW_HEIGHT - 1.0,
    };
    let interaction = InteractionState::for_control(ctx, control);
    let visual = dropdown_visual_state(is_open, interaction);
    let badge_bg = match visual.surface {
        ControlSurfaceStyle::Idle => &ctx.resources.brush_badge_bg,
        ControlSurfaceStyle::Hover => &ctx.resources.brush_badge_hover,
        ControlSurfaceStyle::Active => &ctx.resources.brush_badge_pressed,
    };
    let border_brush = control_border_brush(ctx.resources, visual.border);
    fill_rounded(ctx.target, badge_rect, 4.0, badge_bg);
    draw_rounded(ctx.target, badge_rect, 4.0, border_brush, 1.0);
    draw_text_str(
        ctx.target,
        value,
        &ctx.formats.button,
        D2D_RECT_F {
            left: CYCLE_BADGE_LEFT + 6.0,
            top: badge_rect.top,
            right: CONTROL_RIGHT - 20.0,
            bottom: badge_rect.bottom,
        },
        &ctx.resources.brush_text_white,
    );
    let chevron_brush = if is_open || interaction.hovered || interaction.pressed {
        &ctx.resources.brush_text_white
    } else {
        &ctx.resources.brush_text_muted
    };
    draw_chevron(
        chevron,
        ctx.target,
        323.0,
        row_top + 12.0,
        chevron_brush,
        &ctx.resources.stroke_style,
    );
    if visual.show_focus_ring {
        draw_focus_ring(
            ctx.target,
            badge_rect,
            4.0,
            &ctx.resources.brush_input_focus,
        );
    }
}

fn draw_open_dropdown(
    ctx: &PaintCtx<'_>,
    kind: DropdownKind,
    config: &AppConfig,
    highlighted: usize,
) {
    let options: Vec<(String, bool)> = match kind {
        DropdownKind::PauseBehavior => PauseBehavior::variants(config.pause_behavior)
            .into_iter()
            .map(|variant| (variant.label(), config.pause_behavior == variant))
            .collect(),
        DropdownKind::TrackLinks => {
            let current = config.track_link_mode();
            TrackLinkMode::ALL
                .into_iter()
                .map(|mode| (mode.label().to_owned(), current == mode))
                .collect()
        }
        DropdownKind::StatusDisplay => StatusDisplayMode::ALL
            .into_iter()
            .map(|mode| (mode.label().to_owned(), config.status_display == mode))
            .collect(),
    };

    let (left, top, right, bottom) = dropdown_menu_rect(kind, options.len());
    let shadow_rect = D2D_RECT_F {
        left: left - 1.0,
        top: top + 2.0,
        right: right + 1.0,
        bottom: bottom + 4.0,
    };
    fill_rounded(
        ctx.target,
        shadow_rect,
        6.0,
        &ctx.resources.brush_dropdown_shadow,
    );

    let menu_rect = D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    };
    fill_rounded(ctx.target, menu_rect, 6.0, &ctx.resources.brush_dropdown_bg);
    draw_rounded(
        ctx.target,
        menu_rect,
        6.0,
        &ctx.resources.brush_dropdown_border,
        1.0,
    );

    for (idx, (label, is_selected)) in options.iter().enumerate() {
        draw_dropdown_option(ctx, kind, idx, label, *is_selected, idx == highlighted);
    }
}

fn draw_dropdown_option(
    ctx: &PaintCtx<'_>,
    kind: DropdownKind,
    idx: usize,
    label: &str,
    is_selected: bool,
    keyboard_highlighted: bool,
) {
    let (opt_l, opt_t, opt_r, opt_b) = dropdown_option_rect(kind, idx);
    let opt_interaction = InteractionState::for_control(ctx, ControlId::DropdownOption(kind, idx));
    let is_keyboard_highlighted = keyboard_highlighted && !opt_interaction.hovered;
    let is_highlighted =
        opt_interaction.hovered || opt_interaction.pressed || is_keyboard_highlighted;
    if is_highlighted {
        let opt_rect = D2D_RECT_F {
            left: opt_l + 4.0,
            top: opt_t + 1.0,
            right: opt_r - 4.0,
            bottom: opt_b - 1.0,
        };
        let opt_bg = if opt_interaction.pressed {
            &ctx.resources.brush_badge_pressed
        } else {
            &ctx.resources.brush_badge_hover
        };
        fill_rounded(ctx.target, opt_rect, 4.0, opt_bg);
        if opt_interaction.pressed {
            draw_rounded(
                ctx.target,
                opt_rect,
                4.0,
                &ctx.resources.brush_control_active_border,
                1.0,
            );
        } else if opt_interaction.hovered {
            draw_rounded(
                ctx.target,
                opt_rect,
                4.0,
                &ctx.resources.brush_control_hover_border,
                1.0,
            );
        }
    }
    if is_selected {
        fill_circle(
            ctx.target,
            opt_l + 12.0,
            f32::midpoint(opt_t, opt_b),
            2.2,
            &ctx.resources.brush_turquoise,
        );
    }
    let text_brush = if is_selected || is_highlighted {
        &ctx.resources.brush_text_white
    } else {
        &ctx.resources.brush_text_muted
    };
    draw_text_str(
        ctx.target,
        label,
        &ctx.formats.dropdown_item,
        D2D_RECT_F {
            left: opt_l + 20.0,
            top: opt_t,
            right: opt_r - 8.0,
            bottom: opt_b,
        },
        text_brush,
    );
}

fn draw_input_row(ctx: &PaintCtx<'_>, spec: &TextInputView<'_>) {
    draw_text_wide(
        ctx.target,
        spec.label,
        &ctx.formats.label,
        D2D_RECT_F {
            left: 16.0,
            top: spec.row_top,
            right: spec.input_left - 8.0,
            bottom: spec.row_top + ROW_HEIGHT,
        },
        &ctx.resources.brush_text_white,
    );

    let input_rect = D2D_RECT_F {
        left: spec.input_left,
        top: spec.row_top + 1.0,
        right: CONTROL_RIGHT,
        bottom: spec.row_top + ROW_HEIGHT - 1.0,
    };
    let interaction = InteractionState::for_control(ctx, spec.control);
    let content = InputContentState {
        editing: spec.editing,
        is_empty: spec.text.is_empty(),
        is_valid: spec.is_valid,
    };
    let visual = input_visual_state(content, interaction);
    let input_bg = match visual.surface {
        ControlSurfaceStyle::Idle => &ctx.resources.brush_input_bg,
        ControlSurfaceStyle::Hover => &ctx.resources.brush_input_hover_bg,
        ControlSurfaceStyle::Active => &ctx.resources.brush_input_active_bg,
    };
    fill_rounded(ctx.target, input_rect, 4.0, input_bg);

    let border_brush = control_border_brush(ctx.resources, visual.border);
    draw_rounded(ctx.target, input_rect, 4.0, border_brush, 1.0);

    if visual.show_focus_ring {
        draw_focus_ring(
            ctx.target,
            input_rect,
            4.0,
            &ctx.resources.brush_input_focus,
        );
    }

    if spec.editing {
        if !spec.text.is_empty() {
            draw_text_str(
                ctx.target,
                spec.text,
                &ctx.formats.input,
                input_rect,
                &ctx.resources.brush_text_white,
            );
        }
        if ctx.blink_visible {
            let cursor_x = measure_caret_x(ctx.dwrite, &ctx.formats.input, spec.text, input_rect);
            let caret_brush = if visual.caret_is_focus_accent {
                &ctx.resources.brush_turquoise
            } else {
                &ctx.resources.brush_text_white
            };
            unsafe {
                ctx.target.DrawLine(
                    Vector2::new(cursor_x, spec.row_top + 6.0),
                    Vector2::new(cursor_x, spec.row_top + 18.0),
                    caret_brush,
                    1.5,
                    Some(&ctx.resources.stroke_style),
                );
            }
        }
    } else if spec.text.is_empty() {
        draw_text_str(
            ctx.target,
            spec.placeholder,
            &ctx.formats.input,
            input_rect,
            &ctx.resources.brush_text_placeholder,
        );
    } else {
        draw_text_str(
            ctx.target,
            spec.text,
            &ctx.formats.input,
            input_rect,
            &ctx.resources.brush_text_white,
        );
    }
}

impl FlyoutState {
    pub(crate) fn ensure_render_resources(&mut self) -> Result<()> {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &raw mut rect);
        }
        let pixel_size = D2D_SIZE_U {
            width: (rect.right - rect.left).max(1) as u32,
            height: (rect.bottom - rect.top).max(1) as u32,
        };
        let dpi_f = window_content_scale(self.hwnd) * 96.0;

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

    #[expect(clippy::too_many_lines, reason = "Direct2D immediate-mode paint pass")]
    pub(crate) fn paint(&mut self) {
        if let Err(err) = self.ensure_render_resources() {
            diagnostics::log_error(
                "ui",
                &format!("Direct2D resource initialization failed: {err:#}"),
            );
            return;
        }

        let snapshot = self
            .status_snapshot
            .read()
            .map_or_else(|_| UiStatusSnapshot::default(), |s| s.clone());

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

        let blink_visible = (self.cursor_blink_start.elapsed().as_millis() / 530).is_multiple_of(2);
        let ctx = PaintCtx {
            target,
            resources,
            formats: &self.formats,
            dwrite: &self.dwrite_factory,
            hovered: self.hovered_control,
            pressed: self.pressed_control,
            focused: self.focused_control,
            blink_visible,
        };

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&rgba(12, 12, 14, 1.0)));
        }

        draw_rounded(
            target,
            D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: WIDTH - 0.5,
                bottom: HEIGHT - 0.5,
            },
            8.0,
            &resources.brush_card_border,
            1.0,
        );

        let card_rect = D2D_RECT_F {
            left: CARD_LEFT,
            top: CARD_TOP,
            right: CARD_RIGHT,
            bottom: CARD_BOTTOM,
        };
        fill_rounded(target, card_rect, CARD_RADIUS, &resources.brush_card);
        draw_rounded(
            target,
            card_rect,
            CARD_RADIUS,
            &resources.brush_card_border,
            1.0,
        );

        let logo_rect = D2D_RECT_F {
            left: CARD_CONTENT_LEFT,
            top: CARD_CONTENT_TOP + 1.0,
            right: CARD_CONTENT_LEFT + 18.0,
            bottom: CARD_CONTENT_TOP + 19.0,
        };
        fill_rounded(
            target,
            logo_rect,
            HEADER_CONTROL_RADIUS,
            &resources.brush_logo_bg,
        );
        draw_rounded(
            target,
            logo_rect,
            HEADER_CONTROL_RADIUS,
            &resources.brush_card_border,
            1.0,
        );

        let logo_cx = f32::midpoint(logo_rect.left, logo_rect.right);
        let logo_cy = f32::midpoint(logo_rect.top, logo_rect.bottom);
        let logo_top_y = logo_cy - 3.75;
        let logo_bottom_y = logo_cy + 1.25;
        fill_diamond(
            &self.geometries.half_diamond,
            target,
            logo_cx - 2.5,
            logo_top_y,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.half_diamond,
            target,
            logo_cx + 2.5,
            logo_top_y,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.diamond,
            target,
            logo_cx - 2.5,
            logo_bottom_y,
            &resources.brush_text_white,
        );
        fill_diamond(
            &self.geometries.diamond,
            target,
            logo_cx + 2.5,
            logo_bottom_y,
            &resources.brush_text_white,
        );

        draw_text_wide(
            target,
            w!("Rusty TIDAL RPC"),
            &self.formats.header,
            D2D_RECT_F {
                left: CARD_CONTENT_LEFT + 25.0,
                top: CARD_CONTENT_TOP,
                right: STATUS_CAPSULE_LEFT - 6.0,
                bottom: STATUS_CAPSULE_BOTTOM,
            },
            &resources.brush_text_white,
        );

        let cap_rect = D2D_RECT_F {
            left: STATUS_CAPSULE_LEFT,
            top: STATUS_CAPSULE_TOP,
            right: STATUS_CAPSULE_RIGHT,
            bottom: STATUS_CAPSULE_BOTTOM,
        };
        let cap_bg = if self.hovered_control == Some(ControlId::StatusCapsule) {
            &resources.brush_badge_hover
        } else {
            &resources.brush_badge_bg
        };
        fill_rounded(target, cap_rect, HEADER_CONTROL_RADIUS, cap_bg);
        draw_rounded(
            target,
            cap_rect,
            HEADER_CONTROL_RADIUS,
            &resources.brush_card_border,
            1.0,
        );
        if self.focused_control == Some(ControlId::StatusCapsule) {
            draw_focus_ring(
                target,
                cap_rect,
                HEADER_CONTROL_RADIUS,
                &resources.brush_input_focus,
            );
        }

        let cap_mid_x = f32::midpoint(STATUS_CAPSULE_LEFT, STATUS_CAPSULE_RIGHT);
        let cap_mid_y = f32::midpoint(STATUS_CAPSULE_TOP, STATUS_CAPSULE_BOTTOM);
        unsafe {
            target.DrawLine(
                Vector2::new(cap_mid_x, STATUS_CAPSULE_TOP + 4.0),
                Vector2::new(cap_mid_x, STATUS_CAPSULE_BOTTOM - 4.0),
                &resources.brush_card_border,
                1.0,
                None,
            );
        }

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
        fill_circle(
            target,
            STATUS_CAPSULE_LEFT + 9.0,
            cap_mid_y,
            2.75,
            play_dot_brush,
        );
        draw_text_wide(
            target,
            play_text,
            &self.formats.capsule,
            D2D_RECT_F {
                left: STATUS_CAPSULE_LEFT + 15.0,
                top: STATUS_CAPSULE_TOP,
                right: cap_mid_x - 3.0,
                bottom: STATUS_CAPSULE_BOTTOM,
            },
            play_text_brush,
        );

        let (discord_dot_brush, discord_text_brush) =
            discord_capsule_style(&snapshot, self.config.presence_enabled, resources);
        fill_circle(target, cap_mid_x + 9.0, cap_mid_y, 2.75, discord_dot_brush);
        draw_text_wide(
            target,
            w!("Discord"),
            &self.formats.capsule,
            D2D_RECT_F {
                left: cap_mid_x + 15.0,
                top: STATUS_CAPSULE_TOP,
                right: STATUS_CAPSULE_RIGHT - 3.0,
                bottom: STATUS_CAPSULE_BOTTOM,
            },
            discord_text_brush,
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
                left: CARD_CONTENT_LEFT,
                top: TRACK_TITLE_TOP,
                right: CARD_CONTENT_RIGHT,
                bottom: TRACK_TITLE_BOTTOM,
            },
            title_brush,
        );

        let live_pos_ms = snapshot.effective_position_ms(unix_now_ms());
        let progress = snapshot
            .track_title
            .as_ref()
            .and_then(|_| format_track_progress(live_pos_ms, snapshot.duration_ms));
        let sub_text = if !snapshot.artist.is_empty() {
            if !snapshot.album.is_empty() {
                format!("{} • {}", snapshot.artist, snapshot.album)
            } else {
                snapshot.artist.clone()
            }
        } else {
            String::new()
        };
        let sub_right = if progress.is_some() {
            232.0
        } else {
            CARD_CONTENT_RIGHT
        };
        draw_text_str(
            target,
            &sub_text,
            &self.formats.track_subtitle,
            D2D_RECT_F {
                left: CARD_CONTENT_LEFT,
                top: TRACK_SUBTITLE_TOP,
                right: sub_right,
                bottom: TRACK_SUBTITLE_BOTTOM,
            },
            &resources.brush_text_muted,
        );
        if let Some(progress_text) = progress {
            draw_text_str(
                target,
                &progress_text,
                &self.formats.track_progress,
                D2D_RECT_F {
                    left: 236.0,
                    top: TRACK_SUBTITLE_TOP,
                    right: CARD_CONTENT_RIGHT,
                    bottom: TRACK_SUBTITLE_BOTTOM,
                },
                &resources.brush_text_muted,
            );
        }

        let bar_rect = D2D_RECT_F {
            left: CARD_CONTENT_LEFT,
            top: PROGRESS_BAR_TOP,
            right: CARD_CONTENT_RIGHT,
            bottom: PROGRESS_BAR_BOTTOM,
        };
        let bar_radius = (PROGRESS_BAR_BOTTOM - PROGRESS_BAR_TOP) / 2.0;
        fill_rounded(
            target,
            bar_rect,
            bar_radius,
            &resources.brush_progress_track,
        );
        if snapshot.track_title.is_some()
            && let Some(ratio) = compute_progress_ratio(live_pos_ms, snapshot.duration_ms)
        {
            let total_w = CARD_CONTENT_RIGHT - CARD_CONTENT_LEFT;
            let fill_w = if ratio > 0.0 {
                (total_w * ratio).max(PROGRESS_BAR_BOTTOM - PROGRESS_BAR_TOP)
            } else {
                0.0
            };
            if fill_w > 0.0 {
                let fill_brush = if snapshot.state == Some(PlaybackState::Paused) {
                    &resources.brush_progress_paused
                } else {
                    &resources.brush_progress_playing
                };
                fill_rounded(
                    target,
                    D2D_RECT_F {
                        left: CARD_CONTENT_LEFT,
                        top: PROGRESS_BAR_TOP,
                        right: (CARD_CONTENT_LEFT + fill_w).min(CARD_CONTENT_RIGHT),
                        bottom: PROGRESS_BAR_BOTTOM,
                    },
                    bar_radius,
                    fill_brush,
                );
            }
        }

        draw_text_wide(
            target,
            w!("GENERAL"),
            &self.formats.section_title,
            D2D_RECT_F {
                left: 16.0,
                top: GENERAL_TITLE_TOP,
                right: CONTROL_RIGHT,
                bottom: GENERAL_TITLE_TOP + 16.0,
            },
            &resources.brush_text_dim,
        );

        draw_toggle_row(
            &ctx,
            ROW_PRESENCE_TOP,
            w!("Discord Presence"),
            ControlId::TogglePresence,
            self.anims.presence.current,
        );
        draw_toggle_row(
            &ctx,
            ROW_AUTOSTART_TOP,
            w!("Start with Windows"),
            ControlId::ToggleAutostart,
            self.anims.autostart.current,
        );
        let pause_open = self.open_dropdown == Some(DropdownKind::PauseBehavior);
        let pause_label = self.config.pause_behavior.label();
        draw_dropdown_row(
            &ctx,
            if pause_open {
                &self.geometries.chevron_up
            } else {
                &self.geometries.chevron_down
            },
            ROW_PAUSE_BEHAVIOR_TOP,
            w!("When Paused"),
            &pause_label,
            ControlId::DropdownPauseBehavior,
            pause_open,
        );
        let display_open = self.open_dropdown == Some(DropdownKind::StatusDisplay);
        draw_dropdown_row(
            &ctx,
            if display_open {
                &self.geometries.chevron_up
            } else {
                &self.geometries.chevron_down
            },
            ROW_STATUS_DISPLAY_TOP,
            w!("Status Line"),
            self.config.status_display.label(),
            ControlId::DropdownStatusDisplay,
            display_open,
        );
        let links_open = self.open_dropdown == Some(DropdownKind::TrackLinks);
        draw_dropdown_row(
            &ctx,
            if links_open {
                &self.geometries.chevron_up
            } else {
                &self.geometries.chevron_down
            },
            ROW_TRACK_LINKS_TOP,
            w!("TIDAL Links"),
            self.config.track_link_mode().label(),
            ControlId::DropdownTrackLinks,
            links_open,
        );
        draw_toggle_row(
            &ctx,
            ROW_TIMESTAMPS_TOP,
            w!("Progress Bar"),
            ControlId::ToggleTimestamps,
            self.anims.timestamps.current,
        );

        let country_placeholder = format!("Auto ({})", system_country_code());
        draw_input_row(
            &ctx,
            &TextInputView {
                row_top: ROW_COUNTRY_INPUT_TOP,
                input_left: COUNTRY_INPUT_LEFT,
                label: w!("Country"),
                text: &self.country_state.text,
                placeholder: &country_placeholder,
                editing: self.country_state.focused,
                is_valid: config::is_valid_country_code(&self.country_state.text),
                control: ControlId::CountryInput,
            },
        );
        for input in &self.text_inputs {
            let (label, placeholder) = match input.kind {
                TextInputKind::DiscordAppId => (w!("Discord App ID"), "Default (TIDAL)"),
                TextInputKind::TidalClientId => (w!("TIDAL Client ID"), "Not set"),
                TextInputKind::TidalClientSecret => (
                    w!("TIDAL Client Secret"),
                    if self.config.tidal_client_secret.is_some() {
                        "Saved"
                    } else {
                        "Not set"
                    },
                ),
            };
            draw_input_row(
                &ctx,
                &TextInputView {
                    row_top: input.kind.row_top(),
                    input_left: TEXT_INPUT_LEFT,
                    label,
                    text: &input.display_text(),
                    placeholder,
                    editing: input.focused,
                    is_valid: input.is_valid(),
                    control: ControlId::TextInput(input.kind),
                },
            );
        }
        draw_toggle_row(
            &ctx,
            ROW_DIAGNOSTICS_TOP,
            w!("Troubleshooting Log"),
            ControlId::ToggleDiagnostics,
            self.anims.diagnostics.current,
        );

        draw_text_wide(
            target,
            w!("ALBUM COVERS (SEARCHED IN THIS ORDER)"),
            &self.formats.section_title,
            D2D_RECT_F {
                left: 16.0,
                top: PROVIDERS_TITLE_TOP,
                right: CONTROL_RIGHT,
                bottom: PROVIDERS_TITLE_TOP + 16.0,
            },
            &resources.brush_text_dim,
        );

        for idx in 0..3 {
            const PRIORITY_LABELS: [PCWSTR; 3] = [w!("#1"), w!("#2"), w!("#3")];
            let base_top = (idx as f32).mul_add(PROVIDERS_ROW_STRIDE, PROVIDERS_ROW_START_Y);
            let num_rect = D2D_RECT_F {
                left: 16.0,
                top: base_top + 1.0,
                right: 38.0,
                bottom: base_top + ROW_HEIGHT - 1.0,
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
            let row_top =
                (idx as f32).mul_add(PROVIDERS_ROW_STRIDE, PROVIDERS_ROW_START_Y) + y_offset;
            let row_bottom = row_top + ROW_HEIGHT;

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

            let is_active = snapshot.artwork_provider == Some(rule.provider)
                || snapshot.artwork_status == ArtworkStatus::Resolved(rule.provider);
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

            if rule.provider == ArtworkProvider::Tidal
                && rule.enabled
                && !self.config.has_tidal_credentials()
            {
                draw_text_wide(
                    target,
                    w!("No key"),
                    &self.formats.capsule,
                    D2D_RECT_F {
                        left: 184.0,
                        top: row_top,
                        right: 232.0,
                        bottom: row_bottom,
                    },
                    &resources.brush_amber,
                );
            }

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
            if up_active && row_settled && self.focused_control == Some(ControlId::ProviderUp(idx))
            {
                draw_focus_ring(target, up_rect, 4.0, &resources.brush_input_focus);
            }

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
            if down_active
                && row_settled
                && self.focused_control == Some(ControlId::ProviderDown(idx))
            {
                draw_focus_ring(target, down_rect, 4.0, &resources.brush_input_focus);
            }

            let provider_toggle_rect = D2D_RECT_F {
                left: 298.0,
                top: row_top + 1.0,
                right: CONTROL_RIGHT,
                bottom: row_bottom - 1.0,
            };
            draw_pill_toggle(
                target,
                resources,
                provider_toggle_rect,
                self.anims.providers[idx].current,
                row_settled && self.hovered_control == Some(ControlId::ProviderToggle(idx)),
            );
            if row_settled && self.focused_control == Some(ControlId::ProviderToggle(idx)) {
                draw_focus_ring(
                    target,
                    provider_toggle_rect,
                    (provider_toggle_rect.bottom - provider_toggle_rect.top) / 2.0,
                    &resources.brush_input_focus,
                );
            }
        }

        let tip_rect = D2D_RECT_F {
            left: 12.0,
            top: FOOTER_TOP,
            right: 262.0,
            bottom: FOOTER_BOTTOM,
        };
        fill_rounded(target, tip_rect, 6.0, &resources.brush_card);
        draw_rounded(target, tip_rect, 6.0, &resources.brush_card_border, 1.0);

        let active_control = self.hovered_control.or(self.focused_control);
        let (tooltip_text, is_error_tooltip) = resolve_footer_tooltip(
            active_control,
            &snapshot,
            self.last_error_notice.as_deref(),
            self.last_error_control,
        );
        let tooltip_brush = if is_error_tooltip {
            &resources.brush_status_error
        } else {
            &resources.brush_text_muted
        };
        draw_text_str(
            target,
            &tooltip_text,
            &self.formats.tooltip,
            D2D_RECT_F {
                left: 20.0,
                top: FOOTER_TOP + 5.0,
                right: 20.0 + TOOLTIP_WIDTH,
                bottom: FOOTER_BOTTOM - 5.0,
            },
            tooltip_brush,
        );

        let quit_rect = D2D_RECT_F {
            left: 270.0,
            top: FOOTER_TOP,
            right: 338.0,
            bottom: FOOTER_BOTTOM,
        };
        let quit_hovered = self.hovered_control == Some(ControlId::QuitButton);
        let quit_focused = self.focused_control == Some(ControlId::QuitButton);
        let (quit_bg, quit_border, quit_text_brush) = if quit_hovered {
            (
                &resources.brush_quit_hover,
                &resources.brush_red,
                &resources.brush_text_white,
            )
        } else if quit_focused {
            (
                &resources.brush_badge_bg,
                &resources.brush_card_border,
                &resources.brush_text_white,
            )
        } else {
            (
                &resources.brush_badge_bg,
                &resources.brush_card_border,
                &resources.brush_text_muted,
            )
        };
        fill_rounded(target, quit_rect, 6.0, quit_bg);
        draw_rounded(target, quit_rect, 6.0, quit_border, 1.0);
        if quit_focused {
            draw_focus_ring(target, quit_rect, 6.0, &resources.brush_input_focus);
        }
        draw_text_wide(
            target,
            w!("Quit"),
            &self.formats.button,
            quit_rect,
            quit_text_brush,
        );

        if let Some(open_kind) = self.open_dropdown {
            draw_open_dropdown(&ctx, open_kind, &self.config, self.dropdown_highlighted);
        }

        let end_res = unsafe { target.EndDraw(None, None) };
        if let Err(err) = end_res {
            if err.code().0 != D2DERR_RECREATE_TARGET_CODE {
                diagnostics::log_warn("ui", &format!("Direct2D EndDraw failed: {err:#}"));
            }
            self.render_resources = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_TEXT_METRICS, DWriteCreateFactory,
    };

    use super::*;
    use crate::config::ArtworkProvider;
    use crate::ui::layout::FOCUSABLE_CONTROLS;

    #[test]
    fn format_track_progress_formats_mm_ss_and_clamps() {
        assert_eq!(format_track_progress(0, 0), None);
        assert_eq!(format_track_progress(10_000, -1), None);
        assert_eq!(
            format_track_progress(65_400, 215_900),
            Some("01:05 / 03:35".to_owned())
        );
        assert_eq!(
            format_track_progress(300_000, 180_000),
            Some("03:00 / 03:00".to_owned())
        );
        assert_eq!(
            format_track_progress(-5_000, 180_000),
            Some("00:00 / 03:00".to_owned())
        );
    }

    #[test]
    fn compute_progress_ratio_handles_zero_and_clamps() {
        assert_eq!(compute_progress_ratio(0, 0), None);
        assert_eq!(compute_progress_ratio(1_000, -5), None);
        assert_eq!(compute_progress_ratio(0, 100_000), Some(0.0));
        assert_eq!(compute_progress_ratio(50_000, 100_000), Some(0.5));
        assert_eq!(compute_progress_ratio(150_000, 100_000), Some(1.0));
        assert_eq!(compute_progress_ratio(-500, 100_000), Some(0.0));
    }

    #[test]
    fn footer_tooltips_fit_into_two_lines() {
        let dwrite: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.expect("DirectWrite");
        let formats = TextFormats::new(&dwrite).expect("text formats");
        let options = [
            DropdownKind::PauseBehavior,
            DropdownKind::TrackLinks,
            DropdownKind::StatusDisplay,
        ]
        .into_iter()
        .flat_map(|kind| {
            (0..kind.option_count()).map(move |idx| ControlId::DropdownOption(kind, idx))
        });
        let mut tooltips: Vec<String> = FOCUSABLE_CONTROLS
            .into_iter()
            .chain([ControlId::ProviderUp(0), ControlId::ProviderDown(2)])
            .chain(options)
            .map(Some)
            .chain([None])
            .map(|control| tooltip_for_control(control).to_owned())
            .collect();
        for (discord_state, note) in [
            (
                DiscordConnectionState::Disconnected,
                "Waiting for the Discord desktop app",
            ),
            (
                DiscordConnectionState::PausedCleared,
                "Discord activity cleared after pause delay",
            ),
        ] {
            let snapshot = UiStatusSnapshot {
                state: Some(PlaybackState::Paused),
                discord_state,
                artwork_status: ArtworkStatus::Resolved(ArtworkProvider::Itunes),
                status_note: Some(note.to_owned()),
                ..UiStatusSnapshot::default()
            };
            tooltips.push(format_status_capsule_tooltip(&snapshot, None));
        }

        for tooltip in tooltips {
            let utf16: Vec<u16> = tooltip.encode_utf16().collect();
            let layout = unsafe {
                dwrite.CreateTextLayout(&utf16, &formats.tooltip, TOOLTIP_WIDTH, FOOTER_BOTTOM)
            }
            .expect("text layout");
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe { layout.GetMetrics(&raw mut metrics) }.expect("text metrics");
            assert!(metrics.lineCount <= 2, "too long: {tooltip}");
        }
    }

    #[test]
    fn resolve_footer_tooltip_handles_status_capsule_and_errors() {
        let snap = UiStatusSnapshot {
            track_title: Some("Song".to_owned()),
            state: Some(PlaybackState::Playing),
            artwork_status: ArtworkStatus::Resolved(ArtworkProvider::Tidal),
            discord_state: DiscordConnectionState::Connected,
            status_note: Some("Rich Presence active".to_owned()),
            ..UiStatusSnapshot::default()
        };

        let (tip, is_err) =
            resolve_footer_tooltip(Some(ControlId::StatusCapsule), &snap, None, None);
        assert!(!is_err);
        assert!(tip.contains("Discord: Connected"));
        assert!(tip.contains("Cover: TIDAL"));
        assert!(tip.contains("Rich Presence active"));

        let snap_paused = UiStatusSnapshot {
            discord_state: DiscordConnectionState::PausedCleared,
            artwork_status: ArtworkStatus::Searching,
            ..UiStatusSnapshot::default()
        };
        let (tip_paused, _) =
            resolve_footer_tooltip(Some(ControlId::StatusCapsule), &snap_paused, None, None);
        assert!(tip_paused.contains("Discord: Hidden"));
        assert!(tip_paused.contains("Cover: Searching..."));

        let (err_idle, is_err_idle) = resolve_footer_tooltip(
            None,
            &snap,
            Some("Failed to save settings: access denied"),
            Some(ControlId::TogglePresence),
        );
        assert!(is_err_idle);
        assert!(err_idle.contains("Failed to save settings"));

        let (err_same, is_err_same) = resolve_footer_tooltip(
            Some(ControlId::TogglePresence),
            &snap,
            Some("Failed to save settings: access denied"),
            Some(ControlId::TogglePresence),
        );
        assert!(is_err_same);
        assert!(err_same.contains("Failed to save settings"));

        let (other_tip, is_err_other) = resolve_footer_tooltip(
            Some(ControlId::QuitButton),
            &snap,
            Some("Failed to save settings: access denied"),
            Some(ControlId::TogglePresence),
        );
        assert!(!is_err_other);
        assert!(other_tip.contains("Quits"));
    }

    #[test]
    fn dropdown_visual_state_distinguishes_mouse_hover_click_from_tab_focus() {
        let idle = dropdown_visual_state(false, InteractionState::default());
        assert_eq!(
            idle,
            DropdownVisualState {
                surface: ControlSurfaceStyle::Idle,
                border: ControlBorderStyle::Idle,
                show_focus_ring: false,
            }
        );

        let hovered = dropdown_visual_state(
            false,
            InteractionState {
                hovered: true,
                pressed: false,
                focused: false,
            },
        );
        assert_eq!(hovered.surface, ControlSurfaceStyle::Hover);
        assert_eq!(hovered.border, ControlBorderStyle::Hover);
        assert!(!hovered.show_focus_ring);

        let pressed = dropdown_visual_state(
            false,
            InteractionState {
                hovered: true,
                pressed: true,
                focused: false,
            },
        );
        assert_eq!(pressed.surface, ControlSurfaceStyle::Active);
        assert_eq!(pressed.border, ControlBorderStyle::Active);
        assert!(!pressed.show_focus_ring);

        let mouse_open = dropdown_visual_state(true, InteractionState::default());
        assert_eq!(mouse_open.surface, ControlSurfaceStyle::Active);
        assert_eq!(mouse_open.border, ControlBorderStyle::Active);
        assert!(!mouse_open.show_focus_ring);

        let tab_focused_closed = dropdown_visual_state(
            false,
            InteractionState {
                hovered: false,
                pressed: false,
                focused: true,
            },
        );
        assert_eq!(tab_focused_closed.border, ControlBorderStyle::Idle);
        assert!(tab_focused_closed.show_focus_ring);

        let tab_focused_open = dropdown_visual_state(
            true,
            InteractionState {
                hovered: false,
                pressed: false,
                focused: true,
            },
        );
        assert_eq!(tab_focused_open.border, ControlBorderStyle::Active);
        assert!(tab_focused_open.show_focus_ring);
    }

    #[test]
    fn input_visual_state_distinguishes_mouse_hover_click_from_tab_focus() {
        let idle_empty = input_visual_state(
            InputContentState {
                editing: false,
                is_empty: true,
                is_valid: false,
            },
            InteractionState::default(),
        );
        assert_eq!(
            idle_empty,
            InputVisualState {
                surface: ControlSurfaceStyle::Idle,
                border: ControlBorderStyle::Idle,
                show_focus_ring: false,
                caret_is_focus_accent: false,
            }
        );

        let idle_saved = input_visual_state(
            InputContentState {
                editing: false,
                is_empty: false,
                is_valid: true,
            },
            InteractionState::default(),
        );
        assert_eq!(idle_saved.border, ControlBorderStyle::Saved);
        assert!(!idle_saved.show_focus_ring);

        let hovered_saved = input_visual_state(
            InputContentState {
                editing: false,
                is_empty: false,
                is_valid: true,
            },
            InteractionState {
                hovered: true,
                pressed: false,
                focused: false,
            },
        );
        assert_eq!(hovered_saved.surface, ControlSurfaceStyle::Hover);
        assert_eq!(hovered_saved.border, ControlBorderStyle::Hover);
        assert!(!hovered_saved.show_focus_ring);

        let mouse_pressed = input_visual_state(
            InputContentState {
                editing: false,
                is_empty: true,
                is_valid: false,
            },
            InteractionState {
                hovered: true,
                pressed: true,
                focused: false,
            },
        );
        assert_eq!(mouse_pressed.surface, ControlSurfaceStyle::Active);
        assert_eq!(mouse_pressed.border, ControlBorderStyle::Active);
        assert!(!mouse_pressed.show_focus_ring);

        let mouse_editing = input_visual_state(
            InputContentState {
                editing: true,
                is_empty: false,
                is_valid: true,
            },
            InteractionState::default(),
        );
        assert_eq!(mouse_editing.surface, ControlSurfaceStyle::Active);
        assert_eq!(mouse_editing.border, ControlBorderStyle::Active);
        assert!(!mouse_editing.show_focus_ring);
        assert!(!mouse_editing.caret_is_focus_accent);

        let tab_editing = input_visual_state(
            InputContentState {
                editing: true,
                is_empty: false,
                is_valid: true,
            },
            InteractionState {
                hovered: false,
                pressed: false,
                focused: true,
            },
        );
        assert_eq!(tab_editing.surface, ControlSurfaceStyle::Active);
        assert_eq!(tab_editing.border, ControlBorderStyle::Active);
        assert!(tab_editing.show_focus_ring);
        assert!(tab_editing.caret_is_focus_accent);
    }

    #[test]
    fn input_visual_state_preserves_validation_borders() {
        let editing_invalid = input_visual_state(
            InputContentState {
                editing: true,
                is_empty: false,
                is_valid: false,
            },
            InteractionState::default(),
        );
        assert_eq!(editing_invalid.border, ControlBorderStyle::Warning);

        let idle_invalid = input_visual_state(
            InputContentState {
                editing: false,
                is_empty: false,
                is_valid: false,
            },
            InteractionState {
                hovered: true,
                pressed: false,
                focused: false,
            },
        );
        assert_eq!(idle_invalid.border, ControlBorderStyle::Error);
    }
}
