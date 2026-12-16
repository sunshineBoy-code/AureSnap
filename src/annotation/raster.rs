//! CPU rasterization of vector annotations onto `CapturedImage` BGRA buffers.

pub(crate) mod picture;

use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush,
    SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, FF_DONTCARE, FW_BOLD,
    FW_NORMAL, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_TT_PRECIS, TRANSPARENT,
};

use super::{
    highlighter_width, AnnotationDoc, AnnotationItem, AnnotationKind, HIGHLIGHTER_ALPHA,
};
use crate::types::{CapturedImage, ColorRgba, PointF, RectI};

/// Clones `base` and rasterizes all committed annotations in `doc.items()` onto the copy,
/// shifting annotation coordinates by `(-offset_x, -offset_y)`.
pub fn composite_annotations(
    base: &CapturedImage,
    doc: &AnnotationDoc,
    offset_x: f32,
    offset_y: f32,
) -> CapturedImage {
    let mut out = base.clone();
    let expected_len = match out.stride().checked_mul(out.height as usize) {
        Some(len) => len,
        None => return out,
    };
    if out.width == 0 || out.height == 0 || out.bgra.len() < expected_len {
        return out;
    }

    for item in doc.items() {
        rasterize_item(base, &mut out, item, offset_x, offset_y);
    }
    out
}

fn rasterize_item(
    base: &CapturedImage,
    out: &mut CapturedImage,
    item: &AnnotationItem,
    offset_x: f32,
    offset_y: f32,
) {
    let shift = |p: PointF| PointF::new(p.x - offset_x, p.y - offset_y);
    match &item.kind {
        AnnotationKind::Rect { start, end } => {
            draw_rect(out, shift(*start), shift(*end), item.color, item.stroke_width);
        }
        AnnotationKind::Ellipse { start, end } => {
            draw_ellipse(out, shift(*start), shift(*end), item.color, item.stroke_width);
        }
        AnnotationKind::Line { start, end } => {
            draw_line(out, shift(*start), shift(*end), item.color, item.stroke_width);
        }
        AnnotationKind::Arrow { start, end } => {
            draw_arrow(out, shift(*start), shift(*end), item.color, item.stroke_width);
        }
        AnnotationKind::Brush { points } => {
            let shifted: Vec<PointF> = points.iter().copied().map(shift).collect();
            draw_brush(out, &shifted, item.color, item.stroke_width);
        }
        AnnotationKind::Highlighter { points } => {
            let shifted: Vec<PointF> = points.iter().copied().map(shift).collect();
            draw_highlighter(out, &shifted, item.color, item.stroke_width);
        }
        AnnotationKind::Mosaic { points, block_size } => {
            let shifted: Vec<PointF> = points.iter().copied().map(shift).collect();
            draw_mosaic(base, out, &shifted, item.stroke_width, *block_size);
        }
        AnnotationKind::StepNumber {
            pos,
            number,
            radius,
        } => {
            draw_step_number(out, shift(*pos), *number, *radius, item.color);
        }
        AnnotationKind::Text {
            pos,
            text,
            font_size,
        } => {
            draw_text(out, shift(*pos), text, *font_size, item.color);
        }
    }
}

#[inline]
fn blend_pixel(img: &mut CapturedImage, x: i32, y: i32, color: ColorRgba, coverage: f32) {
    if x < 0 || y < 0 || x >= img.width as i32 || y >= img.height as i32 {
        return;
    }
    let src_a = (color.a as f32 / 255.0) * coverage.clamp(0.0, 1.0);
    if src_a <= 0.0 {
        return;
    }
    let idx = (y as usize) * img.stride() + (x as usize) * 4;
    let dst_b = img.bgra[idx] as f32 / 255.0;
    let dst_g = img.bgra[idx + 1] as f32 / 255.0;
    let dst_r = img.bgra[idx + 2] as f32 / 255.0;
    let dst_a = img.bgra[idx + 3] as f32 / 255.0;

    let inv_src_a = 1.0 - src_a;
    let out_a = src_a + dst_a * inv_src_a;
    if out_a <= 0.0 {
        return;
    }

    let src_r = color.r as f32 / 255.0;
    let src_g = color.g as f32 / 255.0;
    let src_b = color.b as f32 / 255.0;

    let out_r = (src_r * src_a + dst_r * dst_a * inv_src_a) / out_a;
    let out_g = (src_g * src_a + dst_g * dst_a * inv_src_a) / out_a;
    let out_b = (src_b * src_a + dst_b * dst_a * inv_src_a) / out_a;

    img.bgra[idx] = (out_b * 255.0).round().clamp(0.0, 255.0) as u8;
    img.bgra[idx + 1] = (out_g * 255.0).round().clamp(0.0, 255.0) as u8;
    img.bgra[idx + 2] = (out_r * 255.0).round().clamp(0.0, 255.0) as u8;
    img.bgra[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn clamped_bbox(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    width: u32,
    height: u32,
) -> Option<(i32, i32, i32, i32)> {
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    if width == 0 || height == 0 {
        return None;
    }
    let x0 = (min_x.floor() as i32).max(0);
    let y0 = (min_y.floor() as i32).max(0);
    let x1 = (max_x.ceil() as i32).min(width as i32 - 1);
    let y1 = (max_y.ceil() as i32).min(height as i32 - 1);
    if x0 > x1 || y0 > y1 {
        None
    } else {
        Some((x0, y0, x1, y1))
    }
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-8 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + t * abx;
    let proj_y = ay + t * aby;
    (px - proj_x).hypot(py - proj_y)
}

/// Exact signed distance from `(px, py)` to triangle `(a, b, c)` (negative inside, positive outside).
fn sd_triangle(px: f32, py: f32, a: PointF, b: PointF, c: PointF) -> f32 {
    let d0 = dist_point_to_segment(px, py, a.x, a.y, b.x, b.y);
    let d1 = dist_point_to_segment(px, py, b.x, b.y, c.x, c.y);
    let d2 = dist_point_to_segment(px, py, c.x, c.y, a.x, a.y);
    let min_d = d0.min(d1).min(d2);

    let cross = |p1: PointF, p2: PointF| -> f32 {
        (p2.x - p1.x) * (py - p1.y) - (p2.y - p1.y) * (px - p1.x)
    };
    let c0 = cross(a, b);
    let c1 = cross(b, c);
    let c2 = cross(c, a);
    let has_neg = c0 < 0.0 || c1 < 0.0 || c2 < 0.0;
    let has_pos = c0 > 0.0 || c1 > 0.0 || c2 > 0.0;
    let inside = !(has_neg && has_pos);
    if inside {
        -min_d
    } else {
        min_d
    }
}

fn draw_rect(
    img: &mut CapturedImage,
    start: PointF,
    end: PointF,
    color: ColorRgba,
    stroke_width: f32,
) {
    let left = start.x.min(end.x);
    let right = start.x.max(end.x);
    let top = start.y.min(end.y);
    let bottom = start.y.max(end.y);

    let hs = stroke_width.max(1.0) * 0.5;
    let pad = hs + 1.5;
    let Some((x0, y0, x1, y1)) = clamped_bbox(
        left - pad,
        top - pad,
        right + pad,
        bottom + pad,
        img.width,
        img.height,
    ) else {
        return;
    };

    let cx = (left + right) * 0.5;
    let cy = (top + bottom) * 0.5;
    let hx = (right - left) * 0.5;
    let hy = (bottom - top) * 0.5;

    let inner_left = left + pad;
    let inner_right = right - pad;
    let inner_top = top + pad;
    let inner_bottom = bottom - pad;
    let has_hole = inner_left < inner_right && inner_top < inner_bottom;

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        let in_y_hole = has_hole && py > inner_top && py < inner_bottom;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            if in_y_hole && px > inner_left && px < inner_right {
                continue;
            }
            let dx = (px - cx).abs() - hx;
            let dy = (py - cy).abs() - hy;
            let sd_rect = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0);
            let d = sd_rect.abs() - hs;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

fn draw_ellipse(
    img: &mut CapturedImage,
    start: PointF,
    end: PointF,
    color: ColorRgba,
    stroke_width: f32,
) {
    let left = start.x.min(end.x);
    let right = start.x.max(end.x);
    let top = start.y.min(end.y);
    let bottom = start.y.max(end.y);

    let rx = ((right - left) * 0.5).max(0.5);
    let ry = ((bottom - top) * 0.5).max(0.5);
    let cx = (left + right) * 0.5;
    let cy = (top + bottom) * 0.5;

    let hs = stroke_width.max(1.0) * 0.5;
    let pad = hs + 1.5;
    let Some((x0, y0, x1, y1)) = clamped_bbox(
        cx - rx - pad,
        cy - ry - pad,
        cx + rx + pad,
        cy + ry + pad,
        img.width,
        img.height,
    ) else {
        return;
    };

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        let ny = (py - cy) / ry;
        let gy = 2.0 * ny / ry;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            let nx = (px - cx) / rx;
            let gx = 2.0 * nx / rx;
            let f = nx * nx + ny * ny - 1.0;
            let g = gx.hypot(gy);
            let sd = if g > 1e-6 { f / g } else { -rx.min(ry) };
            let d = sd.abs() - hs;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

fn draw_line(
    img: &mut CapturedImage,
    start: PointF,
    end: PointF,
    color: ColorRgba,
    stroke_width: f32,
) {
    let hs = stroke_width.max(1.0) * 0.5;
    let pad = hs + 1.5;
    let Some((x0, y0, x1, y1)) = clamped_bbox(
        start.x.min(end.x) - pad,
        start.y.min(end.y) - pad,
        start.x.max(end.x) + pad,
        start.y.max(end.y) + pad,
        img.width,
        img.height,
    ) else {
        return;
    };

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            let d = dist_point_to_segment(px, py, start.x, start.y, end.x, end.y) - hs;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

fn draw_arrow(
    img: &mut CapturedImage,
    start: PointF,
    end: PointF,
    color: ColorRgba,
    stroke_width: f32,
) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = dx.hypot(dy);
    if len < 0.5 {
        return;
    }

    let ux = dx / len;
    let uy = dy / len;
    let perp_x = -uy;
    let perp_y = ux;

    let hs = stroke_width.max(1.0) * 0.5;
    let head_len = (stroke_width.max(1.0) * 4.0).clamp(12.0, 36.0).min(len * 0.65);
    let head_half_w = head_len * 0.45;

    let shaft_end = PointF::new(end.x - ux * head_len * 0.7, end.y - uy * head_len * 0.7);
    let base_center = PointF::new(end.x - ux * head_len, end.y - uy * head_len);
    let left_wing = PointF::new(
        base_center.x + perp_x * head_half_w,
        base_center.y + perp_y * head_half_w,
    );
    let right_wing = PointF::new(
        base_center.x - perp_x * head_half_w,
        base_center.y - perp_y * head_half_w,
    );

    let pad = hs.max(1.5) + 1.5;
    let min_x = start.x.min(end.x).min(left_wing.x).min(right_wing.x) - pad;
    let min_y = start.y.min(end.y).min(left_wing.y).min(right_wing.y) - pad;
    let max_x = start.x.max(end.x).max(left_wing.x).max(right_wing.x) + pad;
    let max_y = start.y.max(end.y).max(left_wing.y).max(right_wing.y) + pad;

    let Some((x0, y0, x1, y1)) = clamped_bbox(min_x, min_y, max_x, max_y, img.width, img.height)
    else {
        return;
    };

    for y in y0..=y1 {
        let py = y as f32 + 0.5;
        for x in x0..=x1 {
            let px = x as f32 + 0.5;
            let d_shaft =
                dist_point_to_segment(px, py, start.x, start.y, shaft_end.x, shaft_end.y) - hs;
            let d_head = sd_triangle(px, py, end, left_wing, right_wing);
            let d = d_shaft.min(d_head);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, x, y, color, cov);
            }
        }
    }
}

fn draw_brush(img: &mut CapturedImage, points: &[PointF], color: ColorRgba, stroke_width: f32) {
    if points.is_empty() {
        return;
    }

    let hs = stroke_width.max(1.0) * 0.5;
    let pad = hs + 1.5;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }

    let Some((bx0, by0, bx1, by1)) = clamped_bbox(
        min_x - pad,
        min_y - pad,
        max_x + pad,
        max_y + pad,
        img.width,
        img.height,
    ) else {
        return;
    };

    let bw = (bx1 - bx0 + 1) as usize;
    let bh = (by1 - by0 + 1) as usize;
    let mut cov_buf = vec![0u8; bw * bh];

    let mut splat_capsule = |a: PointF, b: PointF| {
        let Some((sx0, sy0, sx1, sy1)) = clamped_bbox(
            a.x.min(b.x) - pad,
            a.y.min(b.y) - pad,
            a.x.max(b.x) + pad,
            a.y.max(b.y) + pad,
            img.width,
            img.height,
        ) else {
            return;
        };
        for y in sy0..=sy1 {
            let py = y as f32 + 0.5;
            let row_offset = (y - by0) as usize * bw;
            for x in sx0..=sx1 {
                let px = x as f32 + 0.5;
                let d = dist_point_to_segment(px, py, a.x, a.y, b.x, b.y) - hs;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let c_u8 = (cov * 255.0).round() as u8;
                    let idx = row_offset + (x - bx0) as usize;
                    if c_u8 > cov_buf[idx] {
                        cov_buf[idx] = c_u8;
                    }
                }
            }
        }
    };

    if points.len() == 1 {
        splat_capsule(points[0], points[0]);
    } else {
        for win in points.windows(2) {
            splat_capsule(win[0], win[1]);
        }
    }

    for ry in 0..bh {
        let y = by0 + ry as i32;
        let row_offset = ry * bw;
        for rx in 0..bw {
            let c_u8 = cov_buf[row_offset + rx];
            if c_u8 > 0 {
                blend_pixel(img, bx0 + rx as i32, y, color, c_u8 as f32 / 255.0);
            }
        }
    }
}

fn draw_highlighter(
    img: &mut CapturedImage,
    points: &[PointF],
    color: ColorRgba,
    stroke_width: f32,
) {
    let width = highlighter_width(stroke_width);
    let alpha = ((color.a as f32) * HIGHLIGHTER_ALPHA)
        .round()
        .clamp(1.0, 255.0) as u8;
    let hl_color = ColorRgba::new(color.r, color.g, color.b, alpha);
    draw_brush(img, points, hl_color, width);
}

fn mosaic_tile_color(base: &CapturedImage, tile: RectI) -> [u8; 4] {
    let tile = tile.intersect(&RectI::new(0, 0, base.width as i32, base.height as i32));
    if tile.is_empty() || base.stride().checked_mul(base.height as usize)
        .is_none_or(|len| base.bgra.len() < len)
    {
        return [0, 0, 0, 255];
    }
    let mut sum = [0u64; 4];
    for y in tile.top..tile.bottom {
        let row = y as usize * base.stride();
        let pixels = &base.bgra[row + tile.left as usize * 4..row + tile.right as usize * 4];
        for pixel in pixels.as_chunks::<4>().0 {
            for (channel, value) in sum.iter_mut().zip(pixel) {
                *channel += u64::from(*value);
            }
        }
    }
    let count = tile.width() as u64 * tile.height() as u64;
    sum.map(|value| (value / count) as u8)
}

/// Use the selection's origin for the tile grid and clip sampling to the exported area.
/// Each span is a single row of covered pixels within one tile, in base coordinates.
pub(crate) fn mosaic_spans(
    base: &CapturedImage,
    area: RectI,
    points: &[PointF],
    stroke_width: f32,
    block_size: u32,
    mut paint: impl FnMut(RectI, [u8; 4]),
) {
    if area.is_empty() || points.is_empty() {
        return;
    }
    let bs = block_size.max(2) as i32;
    let radius = crate::annotation::mosaic_radius(stroke_width, block_size);
    let mut rows = vec![Vec::<(i32, i32)>::new(); area.height() as usize];
    let local = |p: PointF| PointF::new(p.x - area.left as f32, p.y - area.top as f32);
    let mut segment = |a: PointF, b: PointF| {
        let (a, b) = (local(a), local(b));
        let Some((x0, y0, x1, y1)) = clamped_bbox(
            a.x.min(b.x) - radius,
            a.y.min(b.y) - radius,
            a.x.max(b.x) + radius,
            a.y.max(b.y) + radius,
            area.width() as u32,
            area.height() as u32,
        ) else { return };
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            let covered = |x: i32| {
                dist_point_to_segment(x as f32 + 0.5, py, a.x, a.y, b.x, b.y) <= radius
            };
            // The closest point on the segment to this row is its crossing or an
            // endpoint. Try both neighboring pixel centers, then bisect each edge.
            let t = if b.y == a.y { 0. } else { ((py - a.y) / (b.y - a.y)).clamp(0., 1.) };
            let center = (a.x + t * (b.x - a.x) - 0.5).floor() as i32;
            let pivot = center.clamp(x0, x1);
            let pivot = if covered(pivot) {
                pivot
            } else if pivot < x1 && covered(pivot + 1) {
                pivot + 1
            } else {
                continue;
            };
            let mut left = x0;
            let mut hi = pivot;
            while left < hi {
                let mid = left + (hi - left) / 2;
                if covered(mid) { hi = mid; } else { left = mid + 1; }
            }
            let mut right = x1 + 1;
            let mut lo = pivot + 1;
            while lo < right {
                let mid = lo + (right - lo) / 2;
                if covered(mid) { lo = mid + 1; } else { right = mid; }
            }
            let row = &mut rows[y as usize];
            if let Some((l, r)) = row.last_mut() {
                if left <= *r && right >= *l {
                    *l = (*l).min(left);
                    *r = (*r).max(right);
                    continue;
                }
            }
            row.push((left, right));
        }
    };
    if let [point] = points {
        segment(*point, *point);
    } else {
        for pair in points.windows(2) {
            segment(pair[0], pair[1]);
        }
    }

    // Union overlapping strokes before splitting at tile edges. Only retain colors
    // for the current band, even when a stroke covers the entire selection.
    let mut colors = HashMap::new();
    for (y, mut row) in rows.into_iter().enumerate() {
        let y = y as i32;
        if y % bs == 0 {
            colors.clear();
        }
        if row.is_empty() {
            continue;
        }
        row.sort_unstable();
        let top = area.top + y / bs * bs;
        let mut ranges = row.into_iter().peekable();
        while let Some((left, mut right)) = ranges.next() {
            while let Some((_, end)) = ranges.next_if(|&(start, _)| start <= right) {
                right = right.max(end);
            }
            for tx in left / bs..=(right - 1) / bs {
                let x = area.left + tx * bs;
                let color = colors.entry(x).or_insert_with(|| {
                    let tile = RectI::new(x, top, (x + bs).min(area.right), (top + bs).min(area.bottom));
                    mosaic_tile_color(base, tile)
                });
                let row = area.top + y;
                paint(RectI::new(x.max(area.left + left), row, (x + bs).min(area.left + right), row + 1), *color);
            }
        }
    }
}

fn draw_mosaic(
    base: &CapturedImage,
    out: &mut CapturedImage,
    points: &[PointF],
    stroke_width: f32,
    block_size: u32,
) {
    let area = RectI::new(0, 0, out.width as i32, out.height as i32);
    let stride = out.stride();
    mosaic_spans(base, area, points, stroke_width, block_size, |span, color| {
        let row = span.top as usize * stride;
        let pixels = &mut out.bgra[row + span.left as usize * 4..row + span.right as usize * 4];
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&color);
        }
    });
}

fn draw_step_number(
    img: &mut CapturedImage,
    pos: PointF,
    number: u32,
    radius: f32,
    color: ColorRgba,
) {
    let r = radius.max(8.0);
    let border = (r * 0.14).clamp(1.5, 3.0);
    let r_inner = (r - border).max(0.0);
    let pad = r + 2.0;

    if let Some((x0, y0, x1, y1)) = clamped_bbox(
        pos.x - pad,
        pos.y - pad,
        pos.x + pad,
        pos.y + pad,
        img.width,
        img.height,
    ) {
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let dist = (px - pos.x).hypot(py - pos.y);
                let outer_cov = (0.5 - (dist - r)).clamp(0.0, 1.0);
                if outer_cov <= 0.0 {
                    continue;
                }
                let inner_t = (0.5 - (dist - r_inner)).clamp(0.0, 1.0);
                let blended = ColorRgba::new(
                    (255.0 * (1.0 - inner_t) + color.r as f32 * inner_t).round() as u8,
                    (255.0 * (1.0 - inner_t) + color.g as f32 * inner_t).round() as u8,
                    (255.0 * (1.0 - inner_t) + color.b as f32 * inner_t).round() as u8,
                    color.a,
                );
                blend_pixel(img, x, y, blended, outer_cov);
            }
        }
    }

    let label = number.to_string();
    let luma = 0.299 * color.r as f32 + 0.587 * color.g as f32 + 0.114 * color.b as f32;
    let text_color = if luma > 210.0 {
        ColorRgba::new(0, 0, 0, color.a)
    } else {
        ColorRgba::new(255, 255, 255, color.a)
    };

    let font_px = crate::annotation::step_number_font_size(r, label.len());

    if !render_gdi_text_centered(img, pos, &label, font_px, text_color, true) {
        draw_fallback_text_centered(img, pos, &label, font_px, text_color);
    }
}

fn draw_text(
    img: &mut CapturedImage,
    pos: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
) {
    if text.is_empty() {
        return;
    }
    let size = font_size.clamp(8.0, 256.0);
    if !render_gdi_text_top_left(img, pos, text, size, color, false) {
        draw_fallback_text_top_left(img, pos, text, size, color);
    }
}

// ---------------------------------------------------------------------------
// Win32 GDI text rasterization (32bpp top-down DIB grayscale alpha mask)
// ---------------------------------------------------------------------------

struct ScopedDc(HDC);
impl Drop for ScopedDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct ScopedGdiObj(HGDIOBJ);
impl Drop for ScopedGdiObj {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

fn create_gdi_font(font_size: f32, bold: bool, prefer_cjk: bool) -> Option<HFONT> {
    let face = if prefer_cjk {
        "Microsoft YaHei UI"
    } else {
        "Segoe UI"
    };
    let mut face_wide: Vec<u16> = face.encode_utf16().collect();
    face_wide.push(0);

    let height = -(font_size.round().max(8.0) as i32);
    let weight = if bold { FW_BOLD.0 } else { FW_NORMAL.0 } as i32;

    let hfont = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face_wide.as_ptr()),
        )
    };
    if hfont.is_invalid() {
        None
    } else {
        Some(hfont)
    }
}

fn render_gdi_text_top_left(
    img: &mut CapturedImage,
    pos: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
    bold: bool,
) -> bool {
    render_gdi_text_impl(img, pos, text, font_size, color, bold, false)
}

fn render_gdi_text_centered(
    img: &mut CapturedImage,
    center: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
    bold: bool,
) -> bool {
    render_gdi_text_impl(img, center, text, font_size, color, bold, true)
}

fn render_gdi_text_impl(
    img: &mut CapturedImage,
    anchor: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
    bold: bool,
    centered: bool,
) -> bool {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return true;
    }
    let has_non_ascii = !text.is_ascii();

    unsafe {
        let hdc = CreateCompatibleDC(HDC::default());
        if hdc.is_invalid() {
            return false;
        }
        let _dc_guard = ScopedDc(hdc);

        let Some(hfont) = create_gdi_font(font_size, bold, has_non_ascii) else {
            return false;
        };
        let _font_guard = ScopedGdiObj(HGDIOBJ(hfont.0));
        let old_font = SelectObject(hdc, HGDIOBJ(hfont.0));

        // Measure text bounds.
        let mut calc_rect = RECT {
            left: 0,
            top: 0,
            right: (img.width as i32).max(256),
            bottom: (img.height as i32).max(256),
        };
        let mut measure_buf = wide.clone();
        let calc_flags = if centered {
            DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE
        } else {
            DT_CALCRECT | DT_NOPREFIX | DT_LEFT | DT_TOP
        };
        let measured_h = DrawTextW(hdc, &mut measure_buf, &mut calc_rect, calc_flags);
        if measured_h == 0 {
            SelectObject(hdc, old_font);
            return false;
        }

        let pad = 4i32;
        let bmp_w = (calc_rect.right - calc_rect.left + pad * 2).clamp(1, 4096);
        let bmp_h = (calc_rect.bottom - calc_rect.top + pad * 2).clamp(1, 4096);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bmp_w,
                biHeight: -bmp_h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default(); 1],
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbmp: HBITMAP = match CreateDIBSection(
            hdc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        ) {
            Ok(b) if !b.is_invalid() && !bits_ptr.is_null() => b,
            _ => {
                SelectObject(hdc, old_font);
                return false;
            }
        };
        let _bmp_guard = ScopedGdiObj(HGDIOBJ(hbmp.0));
        let old_bmp = SelectObject(hdc, HGDIOBJ(hbmp.0));

        // Clear DIB to pure black (0).
        let byte_len = (bmp_w as usize) * (bmp_h as usize) * 4;
        let bits = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len);
        bits.fill(0);

        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00FF_FFFF));

        let mut draw_rect = if centered {
            RECT {
                left: 0,
                top: 0,
                right: bmp_w,
                bottom: bmp_h,
            }
        } else {
            RECT {
                left: pad,
                top: pad,
                right: bmp_w,
                bottom: bmp_h,
            }
        };
        let draw_flags = if centered {
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
        } else {
            DT_LEFT | DT_TOP | DT_NOPREFIX
        };
        let mut draw_buf = wide;
        let drawn_h = DrawTextW(hdc, &mut draw_buf, &mut draw_rect, draw_flags);
        let _ = GdiFlush();

        let (dst_origin_x, dst_origin_y) = if centered {
            (
                (anchor.x - bmp_w as f32 * 0.5).round() as i32,
                (anchor.y - bmp_h as f32 * 0.5).round() as i32,
            )
        } else {
            (
                anchor.x.round() as i32 - pad,
                anchor.y.round() as i32 - pad,
            )
        };

        if drawn_h > 0 {
            let bits = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
            for ty in 0..bmp_h {
                let dy = dst_origin_y + ty;
                if dy < 0 || dy >= img.height as i32 {
                    continue;
                }
                let row = (ty as usize) * (bmp_w as usize) * 4;
                for tx in 0..bmp_w {
                    let dx = dst_origin_x + tx;
                    if dx < 0 || dx >= img.width as i32 {
                        continue;
                    }
                    let idx = row + (tx as usize) * 4;
                    let mask = bits[idx].max(bits[idx + 1]).max(bits[idx + 2]);
                    if mask > 0 {
                        blend_pixel(img, dx, dy, color, mask as f32 / 255.0);
                    }
                }
            }
        }

        SelectObject(hdc, old_bmp);
        SelectObject(hdc, old_font);
        drawn_h > 0
    }
}

// ---------------------------------------------------------------------------
// Built-in 5x7 bitmap font fallback (used only if GDI fails)
// ---------------------------------------------------------------------------

fn fallback_glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ' ' => [0x00; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

fn draw_fallback_text_centered(
    img: &mut CapturedImage,
    center: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
) {
    let scale = (font_size / 7.0).round().max(1.0) as i32;
    let char_count = text.chars().count() as i32;
    let total_w = (char_count * 6 - 1).max(0) * scale;
    let total_h = 7 * scale;
    let origin = PointF::new(
        center.x - total_w as f32 * 0.5,
        center.y - total_h as f32 * 0.5,
    );
    draw_fallback_text_top_left(img, origin, text, font_size, color);
}

fn draw_fallback_text_top_left(
    img: &mut CapturedImage,
    pos: PointF,
    text: &str,
    font_size: f32,
    color: ColorRgba,
) {
    let scale = (font_size / 7.0).round().max(1.0) as i32;
    let mut cx = pos.x.round() as i32;
    let mut cy = pos.y.round() as i32;
    for ch in text.chars() {
        if ch == '\n' {
            cx = pos.x.round() as i32;
            cy += 9 * scale;
            continue;
        }
        let rows = fallback_glyph(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            blend_pixel(
                                img,
                                cx + rx * scale + sx,
                                cy + (ry as i32) * scale + sy,
                                color,
                                1.0,
                            );
                        }
                    }
                }
            }
        }
        cx += 6 * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_image(width: u32, height: u32, color: ColorRgba) -> CapturedImage {
        let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for _ in 0..(width as usize) * (height as usize) {
            bgra.push(color.b);
            bgra.push(color.g);
            bgra.push(color.r);
            bgra.push(color.a);
        }
        CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width,
            height,
            bgra,
        }
    }

    fn count_changed_pixels(a: &CapturedImage, b: &CapturedImage) -> usize {
        assert_eq!(a.bgra.len(), b.bgra.len());
        a.bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.bgra.as_chunks::<4>().0.iter())
            .filter(|(pa, pb)| pa != pb)
            .count()
    }

    #[test]
    fn rasterize_rect_and_ellipse_and_line() {
        let base = make_solid_image(120, 120, ColorRgba::WHITE);
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Rect {
                start: PointF::new(20.0, 20.0),
                end: PointF::new(80.0, 60.0),
            },
            color: ColorRgba::RED,
            stroke_width: 4.0,
        });
        doc.push(AnnotationItem {
            kind: AnnotationKind::Ellipse {
                start: PointF::new(10.0, 70.0),
                end: PointF::new(50.0, 110.0),
            },
            color: ColorRgba::GREEN,
            stroke_width: 3.0,
        });
        doc.push(AnnotationItem {
            kind: AnnotationKind::Line {
                start: PointF::new(60.0, 80.0),
                end: PointF::new(110.0, 100.0),
            },
            color: ColorRgba::BLUE,
            stroke_width: 3.0,
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        // Top edge of rect should be red; center of rect should remain white.
        assert_eq!(out.sample_pixel(50, 20), Some(ColorRgba::RED));
        assert_eq!(out.sample_pixel(50, 40), Some(ColorRgba::WHITE));
        // Top of ellipse at (30, 70) should be green.
        assert_eq!(out.sample_pixel(30, 70), Some(ColorRgba::GREEN));
        // Midpoint of line (85, 90) should be blue.
        assert_eq!(out.sample_pixel(85, 90), Some(ColorRgba::BLUE));
    }

    #[test]
    fn rasterize_arrow_draws_shaft_and_head() {
        let base = make_solid_image(120, 80, ColorRgba::WHITE);
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Arrow {
                start: PointF::new(10.0, 40.0),
                end: PointF::new(100.0, 40.0),
            },
            color: ColorRgba::RED,
            stroke_width: 4.0,
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        // Shaft midpoint should be red.
        assert_eq!(out.sample_pixel(40, 40), Some(ColorRgba::RED));
        // Arrowhead interior near tip should be wider than the 4px shaft (e.g., y=36 and y=44 at x=88).
        assert_eq!(out.sample_pixel(88, 36), Some(ColorRgba::RED));
        assert_eq!(out.sample_pixel(88, 44), Some(ColorRgba::RED));
        // Far from arrow remains untouched.
        assert_eq!(out.sample_pixel(5, 5), Some(ColorRgba::WHITE));
    }

    #[test]
    fn rasterize_brush_connects_points_with_offset() {
        let base = make_solid_image(100, 100, ColorRgba::WHITE);
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Brush {
                points: vec![
                    PointF::new(110.0, 150.0),
                    PointF::new(150.0, 150.0),
                    PointF::new(150.0, 180.0),
                ],
            },
            color: ColorRgba::PURPLE,
            stroke_width: 6.0,
        });

        // Shift by (100, 100) so stroke lands at (10,50) -> (50,50) -> (50,80).
        let out = composite_annotations(&base, &doc, 100.0, 100.0);
        assert_eq!(out.sample_pixel(30, 50), Some(ColorRgba::PURPLE));
        assert_eq!(out.sample_pixel(50, 65), Some(ColorRgba::PURPLE));
        assert_eq!(out.sample_pixel(5, 5), Some(ColorRgba::WHITE));
    }

    #[test]
    fn rasterize_highlighter_translucent_wide_and_no_double_darken() {
        let base = make_solid_image(120, 80, ColorRgba::WHITE);
        let mut doc = AnnotationDoc::new();
        // Stroke goes left-to-right (20..100) and then doubles back over (100..60),
        // so x=80 is covered twice while x=30 is covered once.
        doc.push(AnnotationItem {
            kind: AnnotationKind::Highlighter {
                points: vec![
                    PointF::new(20.0, 40.0),
                    PointF::new(100.0, 40.0),
                    PointF::new(60.0, 40.0),
                ],
            },
            color: ColorRgba::YELLOW,
            stroke_width: 2.0, // width = max(9.0, 14.0) = 14.0 -> half-width = 7.0
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        let single_pass = out.sample_pixel(30, 40).unwrap();
        let overlapped = out.sample_pixel(80, 40).unwrap();

        // Must be translucent (blended with white, neither white nor opaque yellow).
        assert_ne!(single_pass, ColorRgba::WHITE);
        assert_ne!(single_pass, ColorRgba::YELLOW);
        assert!(
            single_pass.b > 140 && single_pass.b < 180,
            "expected ~0.38 yellow alpha over white (blue ~158), got {single_pass:?}"
        );

        // Single-pass coverage buffer must prevent double-darkening where stroke overlaps itself.
        assert_eq!(
            single_pass, overlapped,
            "overlapped highlighter segments must not double-darken"
        );

        // Width >= 14px means y=35 and y=45 (5px off center) are still covered, while y=25 is untouched.
        assert_eq!(out.sample_pixel(30, 35), Some(single_pass));
        assert_eq!(out.sample_pixel(30, 45), Some(single_pass));
        assert_eq!(out.sample_pixel(30, 25), Some(ColorRgba::WHITE));
    }

    #[test]
    fn rasterize_mosaic_averages_tiles_from_base() {
        // Create a 64x64 checkerboard of alternating black and white pixels.
        let mut bgra = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let c = if (x + y) % 2 == 0 { 0u8 } else { 255u8 };
                bgra.extend_from_slice(&[c, c, c, 255]);
            }
        }
        let base = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 64,
            height: 64,
            bgra,
        };

        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Mosaic {
                points: vec![PointF::new(32.0, 32.0)],
                block_size: 8,
            },
            color: ColorRgba::BLACK,
            stroke_width: 4.0,
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        // Center tile (32..40, 32..40) has equal black (0) and white (255) pixels -> average ~127.
        let p0 = out.sample_pixel(32, 32).unwrap();
        let p1 = out.sample_pixel(33, 32).unwrap();
        assert_eq!(p0, p1, "pixels within the same mosaic tile must match");
        assert!(
            (126..=128).contains(&p0.r) && (126..=128).contains(&p0.g) && (126..=128).contains(&p0.b),
            "expected averaged gray ~127, got {p0:?}"
        );
        // Corner far outside brush radius remains untouched checkerboard.
        assert_eq!(out.sample_pixel(0, 0), base.sample_pixel(0, 0));
        assert_eq!(out.sample_pixel(1, 0), base.sample_pixel(1, 0));
    }

    #[test]
    fn mosaic_spans_match_pixel_reference_without_overdraw() {
        let base = make_solid_image(136, 84, ColorRgba::WHITE);
        let area = RectI::new(5, 7, 134, 80);
        let mut seed = 42u32;
        let mut coord = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 22) as f32 * 0.25 - 70.
        };
        for n in 0..128 {
            let mut points: Vec<_> = (0..1 + n % 7).map(|_| PointF::new(coord(), coord())).collect();
            match n {
                0 => points = vec![PointF::new(0.5, 32.5), PointF::new(150.5, 32.5)],
                1 => points = vec![PointF::new(50., 95.), PointF::new(50., -5.)],
                2 => points = vec![PointF::new(100., 42.); 4],
                3 => points = vec![PointF::new(-12., 1.), PointF::new(145., 89.), PointF::new(-12., 1.)],
                _ => {}
            }
            let block = [2, 7, 12, 24, 256][n % 5];
            let radius = crate::annotation::mosaic_radius(4., block);
            let mut covered = vec![false; (base.width * base.height) as usize];
            mosaic_spans(&base, area, &points, 4., block, |span, _| {
                assert_eq!(span.intersect(&area), span);
                for y in span.top..span.bottom {
                    for x in span.left..span.right {
                        let pixel = &mut covered[(y * base.width as i32 + x) as usize];
                        assert!(!*pixel, "duplicate coverage at {x},{y}");
                        *pixel = true;
                    }
                }
            });
            if points.len() == 1 { points.push(points[0]); }
            for y in area.top..area.bottom {
                for x in area.left..area.right {
                    let expected = points.windows(2).any(|p| {
                        dist_point_to_segment(x as f32 + 0.5, y as f32 + 0.5,
                            p[0].x, p[0].y, p[1].x, p[1].y) <= radius
                    });
                    assert_eq!(covered[(y * base.width as i32 + x) as usize], expected,
                        "case {n} at {x},{y}: {points:?}");
                }
            }
        }
    }

    #[test]
    fn mosaic_tile_color_uses_full_and_partial_edge_tiles() {
        let mut bgra = Vec::new();
        for x in [0, 0, 0, 200, 100, 100, 100, 20, 250, 250, 250, 250, 10, 10, 10, 10] {
            bgra.extend_from_slice(&[x, x, x, 255]);
        }
        let base = CapturedImage { origin_x: 0, origin_y: 0, width: 4, height: 4, bgra };
        assert_eq!(mosaic_tile_color(&base, RectI::new(0, 0, 2, 2)), [50, 50, 50, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(2, 0, 4, 2)), [80, 80, 80, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(2, 2, 4, 4)), [130, 130, 130, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(3, 3, 6, 6)), [10, 10, 10, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(3, 0, 6, 3)), [156, 156, 156, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(-2, 0, 0, 2)), [0, 0, 0, 255]);
        assert_eq!(mosaic_tile_color(&base, RectI::new(4, 4, 6, 6)), [0, 0, 0, 255]);
    }

    #[test]
    fn mosaic_tile_color_handles_malformed_source_buffer() {
        let base = CapturedImage { origin_x: 0, origin_y: 0, width: 4, height: 4, bgra: vec![1, 2, 3, 4] };
        assert_eq!(mosaic_tile_color(&base, RectI::new(0, 0, 2, 2)), [0, 0, 0, 255]);
    }

    #[test]
    fn rasterize_step_number_renders_badge_and_digit() {
        let base = make_solid_image(80, 80, ColorRgba::BLACK);
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::StepNumber {
                pos: PointF::new(40.0, 40.0),
                number: 1,
                radius: 16.0,
            },
            color: ColorRgba::RED,
            stroke_width: 2.0,
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        // Should have both red fill pixels and white digit/border pixels inside the circle.
        let mut red_count = 0usize;
        let mut white_count = 0usize;
        for y in 24..=56 {
            for x in 24..=56 {
                let p = out.sample_pixel(x, y).unwrap();
                if p.r > 200 && p.g < 100 && p.b < 100 {
                    red_count += 1;
                }
                if p.r > 200 && p.g > 200 && p.b > 200 {
                    white_count += 1;
                }
            }
        }
        assert!(red_count > 100, "expected red badge fill, got {red_count}");
        assert!(white_count > 20, "expected white border + digit, got {white_count}");
        assert_eq!(out.sample_pixel(2, 2), Some(ColorRgba::BLACK));
    }

    #[test]
    fn rasterize_text_english_and_chinese_modifies_pixels() {
        let base = make_solid_image(240, 100, ColorRgba::WHITE);
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(10.0, 10.0),
                text: "Hello 世界".to_string(),
                font_size: 24.0,
            },
            color: ColorRgba::BLUE,
            stroke_width: 1.0,
        });

        let out = composite_annotations(&base, &doc, 0.0, 0.0);
        let changed = count_changed_pixels(&base, &out);
        assert!(
            changed > 50,
            "expected text rasterization to modify pixels, only changed {changed}"
        );
        // Bottom-right corner should remain untouched.
        assert_eq!(out.sample_pixel(235, 95), Some(ColorRgba::WHITE));
    }

    #[test]
    fn out_of_bounds_and_empty_images_do_not_panic() {
        let empty = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 0,
            height: 0,
            bgra: Vec::new(),
        };
        let mut doc = AnnotationDoc::new();
        doc.push(AnnotationItem {
            kind: AnnotationKind::Rect {
                start: PointF::new(-5000.0, -5000.0),
                end: PointF::new(5000.0, 5000.0),
            },
            color: ColorRgba::RED,
            stroke_width: 5.0,
        });
        doc.push(AnnotationItem {
            kind: AnnotationKind::Mosaic {
                points: vec![PointF::new(-100.0, -100.0), PointF::new(1000.0, 1000.0)],
                block_size: 0,
            },
            color: ColorRgba::BLACK,
            stroke_width: 3.0,
        });
        doc.push(AnnotationItem {
            kind: AnnotationKind::Text {
                pos: PointF::new(-50.0, -50.0),
                text: "Clipped".to_string(),
                font_size: 18.0,
            },
            color: ColorRgba::BLACK,
            stroke_width: 1.0,
        });

        let out_empty = composite_annotations(&empty, &doc, 0.0, 0.0);
        assert_eq!(out_empty.width, 0);

        let small = make_solid_image(16, 16, ColorRgba::WHITE);
        let out_small = composite_annotations(&small, &doc, 0.0, 0.0);
        assert_eq!(out_small.width, 16);
        assert_eq!(out_small.height, 16);
    }
}
