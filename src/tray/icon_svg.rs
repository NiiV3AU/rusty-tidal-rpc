use anyhow::{Context, Result};

use super::TrayStatus;

#[derive(Clone, Copy, Debug)]
struct SvgPoint {
    x: f32,
    y: f32,
}

#[derive(Clone, Debug)]
struct SvgPolygon {
    points: Vec<SvgPoint>,
    color: [u8; 3],
}

fn extract_attribute<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let mut remainder = tag;
    while let Some(idx) = remainder.find(attr) {
        let candidate = &remainder[idx + attr.len()..];
        let trimmed = candidate.trim_start();
        if let Some(after_eq) = trimmed.strip_prefix('=') {
            let after_quote = after_eq.trim_start().strip_prefix('"')?;
            let end_quote = after_quote.find('"')?;
            return Some(&after_quote[..end_quote]);
        }
        remainder = &remainder[idx + attr.len()..];
    }
    None
}

fn parse_svg_color(fill: &str) -> Result<[u8; 3]> {
    let trimmed = fill.trim();
    if trimmed.eq_ignore_ascii_case("white") {
        return Ok([255, 255, 255]);
    }
    if let Some(hex) = trimmed.strip_prefix('#')
        && hex.len() == 6
    {
        let r = u8::from_str_radix(&hex[0..2], 16)?;
        let g = u8::from_str_radix(&hex[2..4], 16)?;
        let b = u8::from_str_radix(&hex[4..6], 16)?;
        return Ok([r, g, b]);
    }
    anyhow::bail!("Unsupported SVG fill color: {trimmed}");
}

fn parse_svg_path_d(d: &str) -> Result<Vec<SvgPoint>> {
    let mut points = Vec::new();
    let mut num_buf = String::new();
    let mut coords = Vec::new();

    let flush_num = |buf: &mut String, coords: &mut Vec<f32>| -> Result<()> {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            let val = trimmed.parse::<f32>()?;
            coords.push(val);
            buf.clear();
        }
        Ok(())
    };

    for ch in d.chars() {
        if ch.is_ascii_alphabetic() {
            flush_num(&mut num_buf, &mut coords)?;
            if !coords.is_empty() {
                for &[x, y] in coords.as_chunks::<2>().0 {
                    points.push(SvgPoint { x, y });
                }
                coords.clear();
            }
        } else if ch == '-' && !num_buf.is_empty() && !num_buf.ends_with(['e', 'E']) {
            flush_num(&mut num_buf, &mut coords)?;
            num_buf.push('-');
        } else if ch == ',' || ch.is_whitespace() {
            flush_num(&mut num_buf, &mut coords)?;
        } else {
            num_buf.push(ch);
        }
    }
    flush_num(&mut num_buf, &mut coords)?;
    if !coords.is_empty() {
        for &[x, y] in coords.as_chunks::<2>().0 {
            points.push(SvgPoint { x, y });
        }
    }

    if points.len() > 1
        && let (Some(first), Some(last)) = (points.first(), points.last())
        && (first.x - last.x).abs() < 1e-4
        && (first.y - last.y).abs() < 1e-4
    {
        points.pop();
    }

    Ok(points)
}

fn parse_svg_polygons(svg: &str) -> Result<Vec<SvgPolygon>> {
    let mut polygons = Vec::new();
    let mut remainder = svg;

    while let Some(start_idx) = remainder.find("<path") {
        let after_tag = &remainder[start_idx + 5..];
        let Some(end_idx) = after_tag.find("/>").or_else(|| after_tag.find('>')) else {
            break;
        };
        let tag_content = &after_tag[..end_idx];
        remainder = &after_tag[end_idx..];

        let d_val =
            extract_attribute(tag_content, "d").context("missing 'd' attribute in svg path")?;
        let fill_val = extract_attribute(tag_content, "fill")
            .context("missing 'fill' attribute in svg path")?;

        let points = parse_svg_path_d(d_val)?;
        let color = parse_svg_color(fill_val)?;
        if points.len() >= 3 {
            polygons.push(SvgPolygon { points, color });
        }
    }

    Ok(polygons)
}

fn point_in_polygon(px: f32, py: f32, polygon: &[SvgPoint]) -> bool {
    let mut inside = false;
    let n = polygon.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let pi = &polygon[i];
        let pj = &polygon[j];
        if ((pi.y > py) != (pj.y > py))
            && (px < (pj.x - pi.x).mul_add((py - pi.y) / (pj.y - pi.y), pi.x))
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub(crate) fn render_tray_svg_rgba(svg: &str) -> Result<Vec<u8>> {
    const SIZE: usize = 32;
    const SAMPLES: usize = 8;
    const TOTAL_SAMPLES: usize = SAMPLES * SAMPLES;

    let polygons = parse_svg_polygons(svg)?;
    let mut rgba = vec![0_u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        let y_f = f32::from(y as u8);
        for x in 0..SIZE {
            let x_f = f32::from(x as u8);
            let mut covered_samples = 0_usize;
            let mut sum_r = 0_u32;
            let mut sum_g = 0_u32;
            let mut sum_b = 0_u32;

            for sy in 0..SAMPLES {
                let py = (f32::from(sy as u8) + 0.5).mul_add(0.125, y_f);
                for sx in 0..SAMPLES {
                    let px = (f32::from(sx as u8) + 0.5).mul_add(0.125, x_f);

                    for poly in polygons.iter().rev() {
                        if point_in_polygon(px, py, &poly.points) {
                            covered_samples += 1;
                            sum_r += u32::from(poly.color[0]);
                            sum_g += u32::from(poly.color[1]);
                            sum_b += u32::from(poly.color[2]);
                            break;
                        }
                    }
                }
            }

            if covered_samples > 0 {
                let cov = covered_samples as u32;
                let r = ((sum_r + (cov / 2)) / cov) as u8;
                let g = ((sum_g + (cov / 2)) / cov) as u8;
                let b = ((sum_b + (cov / 2)) / cov) as u8;
                let a = (((covered_samples * 255) + (TOTAL_SAMPLES / 2)) / TOTAL_SAMPLES) as u8;

                let offset = (y * SIZE + x) * 4;
                rgba[offset..offset + 4].copy_from_slice(&[r, g, b, a]);
            }
        }
    }

    Ok(rgba)
}

const fn status_badge_color(status: TrayStatus) -> Option<[u8; 3]> {
    match status {
        TrayStatus::Idle => None,
        TrayStatus::Playing => Some([51, 255, 238]),
        TrayStatus::Paused => Some([255, 159, 64]),
        TrayStatus::Disconnected => Some([232, 17, 35]),
        TrayStatus::Disabled => Some([128, 128, 136]),
    }
}

const BADGE_TOTAL_SAMPLES: u32 = 64;
const BADGE_TOTAL_SAMPLES_F: f32 = 64.0;
const BADGE_TOTAL_NORM: f32 = 64.0 * 255.0;
const BADGE_RING_COLOR: [u8; 3] = [18, 18, 22];

fn composite_badge_pixel(px: &mut [u8], dot_color: [u8; 3], dot_samples: u32, ring_samples: u32) {
    let covered = dot_samples + ring_samples;
    if dot_samples == BADGE_TOTAL_SAMPLES {
        px.copy_from_slice(&[dot_color[0], dot_color[1], dot_color[2], 255]);
        return;
    }
    if ring_samples == BADGE_TOTAL_SAMPLES {
        px.copy_from_slice(&[
            BADGE_RING_COLOR[0],
            BADGE_RING_COLOR[1],
            BADGE_RING_COLOR[2],
            255,
        ]);
        return;
    }
    if covered == BADGE_TOTAL_SAMPLES {
        let r = ((dot_samples * u32::from(dot_color[0])
            + ring_samples * u32::from(BADGE_RING_COLOR[0])
            + (BADGE_TOTAL_SAMPLES / 2))
            / BADGE_TOTAL_SAMPLES) as u8;
        let g = ((dot_samples * u32::from(dot_color[1])
            + ring_samples * u32::from(BADGE_RING_COLOR[1])
            + (BADGE_TOTAL_SAMPLES / 2))
            / BADGE_TOTAL_SAMPLES) as u8;
        let b = ((dot_samples * u32::from(dot_color[2])
            + ring_samples * u32::from(BADGE_RING_COLOR[2])
            + (BADGE_TOTAL_SAMPLES / 2))
            / BADGE_TOTAL_SAMPLES) as u8;
        px.copy_from_slice(&[r, g, b, 255]);
        return;
    }

    let src_a = (covered as f32) / BADGE_TOTAL_SAMPLES_F;
    let src_r = (dot_samples * u32::from(dot_color[0])
        + ring_samples * u32::from(BADGE_RING_COLOR[0])) as f32
        / BADGE_TOTAL_NORM;
    let src_g = (dot_samples * u32::from(dot_color[1])
        + ring_samples * u32::from(BADGE_RING_COLOR[1])) as f32
        / BADGE_TOTAL_NORM;
    let src_b = (dot_samples * u32::from(dot_color[2])
        + ring_samples * u32::from(BADGE_RING_COLOR[2])) as f32
        / BADGE_TOTAL_NORM;

    let inv_src_a = 1.0 - src_a;
    let dst_a = f32::from(px[3]) / 255.0;
    let dst_r = (f32::from(px[0]) / 255.0) * dst_a;
    let dst_g = (f32::from(px[1]) / 255.0) * dst_a;
    let dst_b = (f32::from(px[2]) / 255.0) * dst_a;

    let out_a = dst_a.mul_add(inv_src_a, src_a);
    if out_a <= 0.0 {
        px.copy_from_slice(&[0, 0, 0, 0]);
    } else {
        let out_r = (dst_r.mul_add(inv_src_a, src_r) / out_a) * 255.0;
        let out_g = (dst_g.mul_add(inv_src_a, src_g) / out_a) * 255.0;
        let out_b = (dst_b.mul_add(inv_src_a, src_b) / out_a) * 255.0;
        px[0] = out_r.round().clamp(0.0, 255.0) as u8;
        px[1] = out_g.round().clamp(0.0, 255.0) as u8;
        px[2] = out_b.round().clamp(0.0, 255.0) as u8;
        px[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

pub(crate) fn apply_status_badge(rgba: &mut [u8], status: TrayStatus) {
    const SIZE: usize = 32;
    const SAMPLES: usize = 8;
    const INV_SAMPLES: f32 = 1.0 / 8.0;
    const CENTER_X: f32 = 25.5;
    const CENTER_Y: f32 = 25.5;
    const DOT_RADIUS: f32 = 3.5;
    const RING_RADIUS: f32 = 5.5;

    if rgba.len() < SIZE * SIZE * 4 {
        return;
    }

    let Some(dot_color) = status_badge_color(status) else {
        return;
    };

    for y in 19..SIZE {
        let y_f = f32::from(y as u8);
        for x in 19..SIZE {
            let x_f = f32::from(x as u8);
            let mut dot_samples = 0_u32;
            let mut ring_samples = 0_u32;

            for sy in 0..SAMPLES {
                let py = (f32::from(sy as u8) + 0.5).mul_add(INV_SAMPLES, y_f);
                let dy = py - CENTER_Y;
                for sx in 0..SAMPLES {
                    let px = (f32::from(sx as u8) + 0.5).mul_add(INV_SAMPLES, x_f);
                    let dx = px - CENTER_X;
                    let dist = dx.hypot(dy);

                    if dist <= DOT_RADIUS {
                        dot_samples += 1;
                    } else if dist <= RING_RADIUS {
                        ring_samples += 1;
                    }
                }
            }

            if dot_samples + ring_samples == 0 {
                continue;
            }

            let offset = (y * SIZE + x) * 4;
            composite_badge_pixel(
                &mut rgba[offset..offset + 4],
                dot_color,
                dot_samples,
                ring_samples,
            );
        }
    }
}
