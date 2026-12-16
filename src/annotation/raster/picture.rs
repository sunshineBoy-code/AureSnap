//! Flatten image edits into the exact pixels shown in the preview and exported.
use super::*;
use crate::ocr::{bilinear_resize_bgra, estimate_border_color};
use windows::Win32::Graphics::Gdi::DT_WORDBREAK;

pub(crate) fn redact(image: &mut CapturedImage, rect: RectI) {
    let r = rect.intersect(&RectI::from_xywh(
        0,
        0,
        image.width as i32,
        image.height as i32,
    ));
    for y in r.top..r.bottom {
        let row = y as usize * image.stride();
        let pixels = &mut image.bgra[row + r.left as usize * 4..row + r.right as usize * 4];
        pixels.as_chunks_mut::<4>().0.fill([40, 34, 30, 255]);
    }
}

pub(crate) fn translated(
    base: &CapturedImage,
    regions: &[(RectI, String)],
) -> Result<CapturedImage, String> {
    let mut output = base.clone();
    let bounds = RectI::from_xywh(0, 0, base.width as i32, base.height as i32);
    for (rect, text) in regions {
        if rect.width() < 4 || rect.height() < 4 || rect.intersect(&bounds) != *rect {
            return Err("文字区域太小或超出图片，请调整选区。".into());
        }
        let patch = base.crop(*rect).ok_or("无法读取文字区域")?;
        let bg = estimate_border_color(patch.width, patch.height, &patch.bgra);
        let rendered = typeset(rect.width(), rect.height(), text, bg)
            .ok_or("译文过长或无法绘制，请调整选区。")?;
        let stride = patch.stride();
        for (i, line) in rendered.chunks_exact(stride).enumerate() {
            let offset = (rect.top as usize + i) * output.stride() + rect.left as usize * 4;
            output.bgra[offset..offset + stride].copy_from_slice(line);
        }
    }
    Ok(output)
}

fn typeset(w: i32, h: i32, text: &str, background: [u8; 4]) -> Option<Vec<u8>> {
    let [b, g, r, _] = background;
    let luma = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114;
    let ink = if luma > 140_000 {
        COLORREF(0x151515)
    } else {
        COLORREF(0xffffff)
    };
    let mut wide: Vec<u16> = text.trim().encode_utf16().collect();
    let flags = DT_NOPREFIX | DT_WORDBREAK | DT_LEFT;
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let _dc = ScopedDc(dc);
        // Find the largest font that fits the original block including any wrapped lines.
        let mut low = 8;
        let mut high = h.clamp(8, 128);
        let mut best = None;
        while low <= high {
            let size = (low + high) / 2;
            let font = ScopedGdiObj(HGDIOBJ(
                create_gdi_font(size as f32, false, !text.is_ascii())?.0,
            ));
            let previous = SelectObject(dc, font.0);
            let mut rect = RECT {
                right: w,
                ..Default::default()
            };
            let measured = DrawTextW(dc, &mut wide, &mut rect, flags | DT_CALCRECT);
            SelectObject(dc, previous);
            if measured == 0 {
                return None;
            }
            if rect.right <= w && rect.bottom <= h || size == 8 {
                best = Some((font, rect));
                low = size + 1;
            } else {
                high = size - 1;
            }
        }
        let (font, measured) = best?;
        let width = w.max(measured.right);
        let height = h.max(measured.bottom);
        // A long unbreakable word can exceed the box even at the minimum font size.
        if i64::from(width) * i64::from(height) > 16_777_216 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let _bitmap = ScopedGdiObj(HGDIOBJ(bitmap.0));
        if bits.is_null() {
            return None;
        }
        let length = width as usize * height as usize * 4;
        std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), length / 4).fill(background);
        let prev_bitmap = SelectObject(dc, bitmap);
        let prev_font = SelectObject(dc, font.0);
        SetTextColor(dc, ink);
        SetBkMode(dc, TRANSPARENT);
        let mut area = RECT {
            top: (height - measured.bottom) / 2,
            right: width,
            bottom: height,
            left: 0,
        };
        let drawn = DrawTextW(dc, &mut wide, &mut area, flags);
        let _ = GdiFlush();
        SelectObject(dc, prev_font);
        SelectObject(dc, prev_bitmap);
        if drawn == 0 {
            return None;
        }
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), length);
        let mut result =
            bilinear_resize_bgra(width as u32, height as u32, pixels, w as u32, h as u32);
        for p in result.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exported_redaction_is_opaque_and_does_not_depend_on_hidden_pixels() {
        let mut image = CapturedImage {
            width: 6,
            height: 4,
            origin_x: -35,
            origin_y: 100,
            bgra: (0..96).collect(),
        };
        let mut other = image.clone();
        other.bgra[28..44].fill(245);
        for img in [&mut image, &mut other] {
            redact(img, RectI::new(1, 1, 5, 3));
        }
        let png = image.encode_png().unwrap();
        assert_eq!(CapturedImage::decode_png(&png).unwrap().bgra, other.bgra);
        assert_eq!(&image.bgra[28..32], &[40, 34, 30, 255]);
        assert_eq!(&image.bgra[..4], &[0, 1, 2, 3]);
    }
    #[test]
    fn translation_covers_source_and_preserves_surrounding_pixels() {
        let rect = RectI::new(8, 4, 136, 34);
        for bg in [18u8, 244] {
            let mut image = CapturedImage {
                width: 144,
                height: 38,
                origin_x: 221,
                origin_y: -20,
                bgra: vec![bg; 144 * 38 * 4],
            };
            let before = translated(&image, &[(rect, "Hello 世界".into())]).unwrap();
            redact(&mut image, RectI::new(13, 9, 72, 28));
            let out = translated(&image, &[(rect, "Hello 世界".into())]).unwrap();
            assert_eq!(out.bgra, before.bgra);
            assert!(out
                .crop(rect)
                .unwrap()
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0].abs_diff(bg) > 100));
            assert_eq!(&out.bgra[..144 * 4 * 4], &image.bgra[..144 * 4 * 4]);
            assert_eq!((out.origin_x, out.origin_y), (221, -20));
        }
    }
}
