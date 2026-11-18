use windows::{
    Win32::Graphics::{
        Direct2D::{
            Common::{
                D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
                D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
            },
            D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP,
            D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, ID2D1Brush,
            ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush,
            ID2D1StrokeStyle,
        },
        DirectWrite::{
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS,
            DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
            DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
            DWRITE_WORD_WRAPPING_WRAP, IDWriteFactory, IDWriteInlineObject, IDWriteTextFormat,
        },
    },
    core::{PCWSTR, Result as WinResult, w},
};
use windows_numerics::{Matrix3x2, Vector2};

pub(crate) const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub(crate) struct TextFormats {
    pub(crate) header: IDWriteTextFormat,
    pub(crate) capsule: IDWriteTextFormat,
    pub(crate) track_title: IDWriteTextFormat,
    pub(crate) track_subtitle: IDWriteTextFormat,
    pub(crate) track_progress: IDWriteTextFormat,
    pub(crate) section_title: IDWriteTextFormat,
    pub(crate) label: IDWriteTextFormat,
    pub(crate) button: IDWriteTextFormat,
    pub(crate) dropdown_item: IDWriteTextFormat,
    pub(crate) input: IDWriteTextFormat,
    pub(crate) tooltip: IDWriteTextFormat,
}

impl TextFormats {
    #[expect(
        clippy::too_many_lines,
        reason = "Constructs all DirectWrite font formats in one pass"
    )]
    pub(crate) fn new(dwrite: &IDWriteFactory) -> WinResult<Self> {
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
        let track_progress = create_fmt(
            10.5,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_WORD_WRAPPING_NO_WRAP,
            false,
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
        let dropdown_item = create_fmt(
            11.0,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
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
            track_progress,
            section_title,
            label,
            button,
            dropdown_item,
            input,
            tooltip,
        })
    }
}

pub(crate) struct CachedGeometries {
    pub(crate) diamond: ID2D1PathGeometry,
    pub(crate) half_diamond: ID2D1PathGeometry,
    pub(crate) chevron_up: ID2D1PathGeometry,
    pub(crate) chevron_down: ID2D1PathGeometry,
}

impl CachedGeometries {
    pub(crate) fn new(factory: &ID2D1Factory) -> WinResult<Self> {
        let r = 2.5;
        let diamond = unsafe {
            let geom = factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(Vector2::new(0.0, -r), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2::new(r, 0.0));
            sink.AddLine(Vector2::new(0.0, r));
            sink.AddLine(Vector2::new(-r, 0.0));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            geom
        };
        let half_diamond = unsafe {
            let geom = factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(Vector2::new(-r, 0.0), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2::new(r, 0.0));
            sink.AddLine(Vector2::new(0.0, r));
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
            half_diamond,
            chevron_up: make_chevron(2.0, -2.2)?,
            chevron_down: make_chevron(-2.0, 2.2)?,
        })
    }
}

pub(crate) struct RenderResources {
    pub(crate) target: ID2D1HwndRenderTarget,
    pub(crate) pixel_size: D2D_SIZE_U,
    pub(crate) dpi: f32,
    pub(crate) brush_card: ID2D1SolidColorBrush,
    pub(crate) brush_card_border: ID2D1SolidColorBrush,
    pub(crate) brush_text_white: ID2D1SolidColorBrush,
    pub(crate) brush_text_muted: ID2D1SolidColorBrush,
    pub(crate) brush_text_placeholder: ID2D1SolidColorBrush,
    pub(crate) brush_text_dim: ID2D1SolidColorBrush,
    pub(crate) brush_turquoise: ID2D1SolidColorBrush,
    pub(crate) brush_amber: ID2D1SolidColorBrush,
    pub(crate) brush_red: ID2D1SolidColorBrush,
    pub(crate) brush_status_error: ID2D1SolidColorBrush,
    pub(crate) brush_status_error_dim: ID2D1SolidColorBrush,
    pub(crate) brush_switch_dyn: ID2D1SolidColorBrush,
    pub(crate) brush_switch_knob: ID2D1SolidColorBrush,
    pub(crate) brush_quit_hover: ID2D1SolidColorBrush,
    pub(crate) brush_badge_bg: ID2D1SolidColorBrush,
    pub(crate) brush_badge_hover: ID2D1SolidColorBrush,
    pub(crate) brush_badge_pressed: ID2D1SolidColorBrush,
    pub(crate) brush_input_bg: ID2D1SolidColorBrush,
    pub(crate) brush_input_hover_bg: ID2D1SolidColorBrush,
    pub(crate) brush_input_active_bg: ID2D1SolidColorBrush,
    pub(crate) brush_input_saved_border: ID2D1SolidColorBrush,
    pub(crate) brush_control_hover_border: ID2D1SolidColorBrush,
    pub(crate) brush_control_active_border: ID2D1SolidColorBrush,
    pub(crate) brush_input_focus: ID2D1SolidColorBrush,
    pub(crate) brush_logo_bg: ID2D1SolidColorBrush,
    pub(crate) brush_progress_track: ID2D1SolidColorBrush,
    pub(crate) brush_progress_playing: ID2D1SolidColorBrush,
    pub(crate) brush_progress_paused: ID2D1SolidColorBrush,
    pub(crate) brush_dropdown_bg: ID2D1SolidColorBrush,
    pub(crate) brush_dropdown_border: ID2D1SolidColorBrush,
    pub(crate) brush_dropdown_shadow: ID2D1SolidColorBrush,
    pub(crate) stroke_style: ID2D1StrokeStyle,
}

impl RenderResources {
    pub(crate) fn new(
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
            let brush_text_placeholder =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.42), None)?;
            let brush_text_dim = target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.35), None)?;
            let brush_turquoise = target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)?;
            let brush_amber = target.CreateSolidColorBrush(&rgba(255, 159, 64, 1.0), None)?;
            let brush_red = target.CreateSolidColorBrush(&rgba(204, 0, 35, 1.0), None)?;
            let brush_status_error = target.CreateSolidColorBrush(&rgba(239, 68, 68, 1.0), None)?;
            let brush_status_error_dim =
                target.CreateSolidColorBrush(&rgba(190, 75, 85, 0.65), None)?;
            let brush_switch_dyn = target.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let brush_switch_knob = target.CreateSolidColorBrush(&rgba(12, 12, 14, 1.0), None)?;
            let brush_quit_hover = target.CreateSolidColorBrush(&rgba(232, 17, 35, 0.8), None)?;
            let brush_badge_bg = target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)?;
            let brush_badge_hover =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.15), None)?;
            let brush_badge_pressed =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.21), None)?;
            let brush_input_bg = target.CreateSolidColorBrush(&rgba(20, 20, 20, 1.0), None)?;
            let brush_input_hover_bg =
                target.CreateSolidColorBrush(&rgba(28, 28, 32, 1.0), None)?;
            let brush_input_active_bg =
                target.CreateSolidColorBrush(&rgba(34, 34, 39, 1.0), None)?;
            let brush_input_saved_border =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.16), None)?;
            let brush_control_hover_border =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.26), None)?;
            let brush_control_active_border =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.50), None)?;
            let brush_input_focus = target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)?;
            let brush_logo_bg = target.CreateSolidColorBrush(&rgba(16, 15, 13, 1.0), None)?;
            let brush_progress_track =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)?;
            let brush_progress_playing =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.52), None)?;
            let brush_progress_paused =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.22), None)?;
            let brush_dropdown_bg = target.CreateSolidColorBrush(&rgba(30, 30, 35, 1.0), None)?;
            let brush_dropdown_border =
                target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.22), None)?;
            let brush_dropdown_shadow = target.CreateSolidColorBrush(&rgba(0, 0, 0, 0.45), None)?;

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
                brush_text_placeholder,
                brush_text_dim,
                brush_turquoise,
                brush_amber,
                brush_red,
                brush_status_error,
                brush_status_error_dim,
                brush_switch_dyn,
                brush_switch_knob,
                brush_quit_hover,
                brush_badge_bg,
                brush_badge_hover,
                brush_badge_pressed,
                brush_input_bg,
                brush_input_hover_bg,
                brush_input_active_bg,
                brush_input_saved_border,
                brush_control_hover_border,
                brush_control_active_border,
                brush_input_focus,
                brush_logo_bg,
                brush_progress_track,
                brush_progress_playing,
                brush_progress_paused,
                brush_dropdown_bg,
                brush_dropdown_border,
                brush_dropdown_shadow,
                stroke_style,
            })
        }
    }
}

pub(crate) fn draw_text_utf16(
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

pub(crate) fn draw_text_str(
    target: &ID2D1HwndRenderTarget,
    text: &str,
    format: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    draw_text_utf16(target, &utf16, format, rect, brush);
}

pub(crate) fn draw_text_wide(
    target: &ID2D1HwndRenderTarget,
    text: PCWSTR,
    format: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16 = unsafe { text.as_wide() };
    draw_text_utf16(target, utf16, format, rect, brush);
}

pub(crate) fn measure_caret_x(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    rect: D2D_RECT_F,
) -> f32 {
    let width = (rect.right - rect.left).max(1.0);
    let height = (rect.bottom - rect.top).max(1.0);
    let utf16: Vec<u16> = text.encode_utf16().collect();

    if let Ok(layout) = unsafe { dwrite.CreateTextLayout(&utf16, format, width, height) } {
        let mut point_x = 0.0_f32;
        let mut point_y = 0.0_f32;
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        let (pos, trailing) = if utf16.is_empty() {
            (0, false)
        } else {
            ((utf16.len() - 1) as u32, true)
        };
        if unsafe {
            layout.HitTestTextPosition(
                pos,
                trailing,
                &raw mut point_x,
                &raw mut point_y,
                &raw mut metrics,
            )
        }
        .is_ok()
            && point_x.is_finite()
        {
            return (rect.left + point_x).clamp(rect.left + 3.0, rect.right - 3.0);
        }
    }

    if text.is_empty() {
        f32::midpoint(rect.left, rect.right)
    } else {
        (text.len() as f32)
            .mul_add(3.25, f32::midpoint(rect.left, rect.right))
            .clamp(rect.left + 4.0, rect.right - 4.0)
    }
}

pub(crate) fn fill_rounded(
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

pub(crate) fn fill_circle(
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

pub(crate) fn draw_rounded(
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

pub(crate) fn draw_focus_ring(
    target: &ID2D1HwndRenderTarget,
    rect: D2D_RECT_F,
    radius: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let ring_rect = D2D_RECT_F {
        left: rect.left - 2.0,
        top: rect.top - 2.0,
        right: rect.right + 2.0,
        bottom: rect.bottom + 2.0,
    };
    draw_rounded(target, ring_rect, radius + 2.0, brush, 1.25);
}

pub(crate) fn fill_diamond(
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

pub(crate) fn draw_chevron(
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

pub(crate) fn draw_pill_toggle(
    target: &ID2D1HwndRenderTarget,
    resources: &RenderResources,
    rect: D2D_RECT_F,
    anim_t: f32,
    hovered: bool,
) {
    let radius = (rect.bottom - rect.top) / 2.0;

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

    if anim_t < 0.95 {
        let border_alpha = (1.0 - anim_t) * 0.15;
        let border_color = rgba(255, 255, 255, border_alpha);
        unsafe {
            resources.brush_switch_dyn.SetColor(&border_color);
        }
        draw_rounded(target, rect, radius, &resources.brush_switch_dyn, 1.0);
    }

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
