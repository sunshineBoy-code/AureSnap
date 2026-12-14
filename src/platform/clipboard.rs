//! Windows clipboard read/write support for images (PNG + CF_DIBV5/CF_DIB) and Unicode text.

use std::mem::size_of;
use std::ptr;
use std::thread;
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

use crate::types::CapturedImage;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

/// sRGB color space identifier (`'sRGB'` in big-endian, i.e., `LCS_sRGB`).
const LCS_SRGB: u32 = 0x7352_4742;
/// `LCS_GM_IMAGES` rendering intent.
const LCS_GM_IMAGES: u32 = 4;

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: HWND) -> Result<Self, String> {
        for attempt in 0..5 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            if attempt < 4 {
                thread::sleep(Duration::from_millis(10));
            }
        }
        Err("failed to open Windows clipboard".to_string())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn png_clipboard_format() -> Result<u32, String> {
    let fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if fmt == 0 {
        Err("failed to register PNG clipboard format".to_string())
    } else {
        Ok(fmt)
    }
}

fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<(), String> {
    unsafe {
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len())
            .map_err(|e| format!("GlobalAlloc failed for clipboard format {format}: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(format!("GlobalLock failed for clipboard format {format}"));
        }
        ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(hmem);

        if SetClipboardData(format, HANDLE(hmem.0)).is_err() {
            let _ = GlobalFree(hmem);
            return Err(format!("SetClipboardData failed for format {format}"));
        }
    }
    Ok(())
}

fn get_clipboard_bytes(format: u32) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        if IsClipboardFormatAvailable(format).is_err() {
            return Ok(None);
        }
        let handle = GetClipboardData(format)
            .map_err(|e| format!("GetClipboardData failed for format {format}: {e}"))?;
        if handle.is_invalid() || handle.0.is_null() {
            return Ok(None);
        }
        let hmem = HGLOBAL(handle.0);
        let size = GlobalSize(hmem);
        if size == 0 {
            return Ok(None);
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err(format!("GlobalLock failed reading clipboard format {format}"));
        }
        let slice = std::slice::from_raw_parts(ptr as *const u8, size);
        let out = slice.to_vec();
        let _ = GlobalUnlock(hmem);
        Ok(Some(out))
    }
}

/// Copies `img` to the Windows clipboard in both `CF_DIBV5` (32bpp bottom-up BGRA)
/// and registered `"PNG"` format for full alpha fidelity.
pub fn copy_image_to_clipboard(img: &CapturedImage) -> Result<(), String> {
    let dib_bytes = encode_dibv5_bytes(img)?;
    let png_bytes = img.encode_png()?;
    let png_fmt = png_clipboard_format()?;

    let _guard = ClipboardGuard::open(HWND::default())?;
    unsafe {
        EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
    }

    set_clipboard_bytes(CF_DIBV5, &dib_bytes)?;
    set_clipboard_bytes(png_fmt, &png_bytes)?;
    Ok(())
}

/// Reads an image from the Windows clipboard if available.
/// Checks registered `"PNG"` format first, then falls back to `CF_DIBV5` and `CF_DIB`.
pub fn read_image_from_clipboard() -> Result<Option<CapturedImage>, String> {
    let png_fmt = png_clipboard_format().ok();
    let _guard = ClipboardGuard::open(HWND::default())?;

    if let Some(fmt) = png_fmt {
        if let Some(bytes) = get_clipboard_bytes(fmt)? {
            if let Ok(img) = CapturedImage::decode_png(&bytes) {
                return Ok(Some(img));
            }
        }
    }

    if let Some(bytes) = get_clipboard_bytes(CF_DIBV5)? {
        return decode_dib_bytes(&bytes).map(Some);
    }

    if let Some(bytes) = get_clipboard_bytes(CF_DIB)? {
        return decode_dib_bytes(&bytes).map(Some);
    }

    Ok(None)
}

/// Copies UTF-8 `text` to the Windows clipboard as null-terminated UTF-16 (`CF_UNICODETEXT`).
pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> Result<(), String> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0u16)).collect();
    let byte_len = utf16.len() * size_of::<u16>();
    let bytes = unsafe { std::slice::from_raw_parts(utf16.as_ptr() as *const u8, byte_len) };

    let _guard = ClipboardGuard::open(owner)?;
    unsafe {
        EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
    }
    set_clipboard_bytes(CF_UNICODETEXT, bytes)?;
    Ok(())
}

/// Decodes raw `CF_UNICODETEXT` UTF-16LE bytes up to the first NUL terminator, normalizes
/// CRLF/CR line endings to LF, and returns `None` when empty or whitespace-only.
pub(crate) fn decode_utf16_clipboard_bytes(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .take_while(|&u| u != 0)
        .collect();

    if units.is_empty() {
        return None;
    }

    let decoded = String::from_utf16_lossy(&units);
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        None
    } else {
        Some(normalized)
    }
}

/// Reads Unicode text (`CF_UNICODETEXT`) from the Windows clipboard if available.
/// Returns `Ok(None)` when clipboard has no text or only whitespace.
pub fn read_text_from_clipboard() -> Result<Option<String>, String> {
    let _guard = ClipboardGuard::open(HWND::default())?;
    let Some(bytes) = get_clipboard_bytes(CF_UNICODETEXT)? else {
        return Ok(None);
    };
    Ok(decode_utf16_clipboard_bytes(&bytes))
}

/// Encodes a `CapturedImage` as a bottom-up 32bpp `BITMAPV5HEADER` (`CF_DIBV5`) byte buffer.
pub(crate) fn encode_dibv5_bytes(img: &CapturedImage) -> Result<Vec<u8>, String> {
    if img.width == 0 || img.height == 0 {
        return Err("cannot encode empty image as DIBV5".to_string());
    }
    let stride = img.stride();
    let expected = stride
        .checked_mul(img.height as usize)
        .ok_or_else(|| "image dimensions overflow DIBV5 buffer size".to_string())?;
    if img.bgra.len() != expected {
        return Err(format!(
            "invalid BGRA buffer length: expected {expected}, got {}",
            img.bgra.len()
        ));
    }

    let header_size = size_of::<BITMAPV5HEADER>();
    let mut header: BITMAPV5HEADER = unsafe { std::mem::zeroed() };
    header.bV5Size = header_size as u32;
    header.bV5Width = img.width as i32;
    header.bV5Height = img.height as i32; // positive = bottom-up for maximum app compatibility
    header.bV5Planes = 1;
    header.bV5BitCount = 32;
    header.bV5Compression = BI_BITFIELDS;
    header.bV5SizeImage = expected as u32;
    header.bV5RedMask = 0x00FF_0000;
    header.bV5GreenMask = 0x0000_FF00;
    header.bV5BlueMask = 0x0000_00FF;
    header.bV5AlphaMask = 0xFF00_0000;
    header.bV5CSType = LCS_SRGB;
    header.bV5Intent = LCS_GM_IMAGES;

    let mut out = Vec::with_capacity(header_size + expected);
    let header_bytes =
        unsafe { std::slice::from_raw_parts((&header as *const BITMAPV5HEADER) as *const u8, header_size) };
    out.extend_from_slice(header_bytes);

    // Flip vertically into bottom-up scanline order.
    for row in (0..img.height as usize).rev() {
        let start = row * stride;
        out.extend_from_slice(&img.bgra[start..start + stride]);
    }

    Ok(out)
}

fn read_u16_le(data: &[u8], offset: usize) -> Result<u16, String> {
    let bytes: [u8; 2] = data
        .get(offset..offset + 2)
        .ok_or_else(|| "truncated DIB header".to_string())?
        .try_into()
        .map_err(|_| "truncated DIB header".to_string())?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = data
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated DIB header".to_string())?
        .try_into()
        .map_err(|_| "truncated DIB header".to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_i32_le(data: &[u8], offset: usize) -> Result<i32, String> {
    let bytes: [u8; 4] = data
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated DIB header".to_string())?
        .try_into()
        .map_err(|_| "truncated DIB header".to_string())?;
    Ok(i32::from_le_bytes(bytes))
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else if max_val == 0 {
        0
    } else {
        ((val as u64 * 255 + (max_val as u64 / 2)) / max_val as u64) as u8
    }
}

/// Decodes a `CF_DIB` or `CF_DIBV5` memory block into a top-down 32bpp BGRA `CapturedImage`.
/// Supports 32bpp and 24bpp, top-down and bottom-up, `BI_RGB` and `BI_BITFIELDS`.
pub(crate) fn decode_dib_bytes(data: &[u8]) -> Result<CapturedImage, String> {
    if data.len() < 40 {
        return Err("DIB buffer smaller than BITMAPINFOHEADER".to_string());
    }

    let header_size = read_u32_le(data, 0)? as usize;
    if header_size < 40 || header_size > data.len() {
        return Err(format!("invalid DIB header size: {header_size}"));
    }

    let raw_width = read_i32_le(data, 4)?;
    let raw_height = read_i32_le(data, 8)?;
    let bit_count = read_u16_le(data, 14)?;
    let compression = read_u32_le(data, 16)?;
    let clr_used = read_u32_le(data, 32)? as usize;

    if raw_width <= 0 || raw_height == 0 {
        return Err(format!("invalid DIB dimensions: {raw_width}x{raw_height}"));
    }
    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();

    if compression != BI_RGB.0 && compression != BI_BITFIELDS.0 {
        return Err(format!("unsupported DIB compression: {compression}"));
    }

    let mut pixel_offset = header_size;
    let mut r_mask = 0x00FF_0000u32;
    let mut g_mask = 0x0000_FF00u32;
    let mut b_mask = 0x0000_00FFu32;
    let mut a_mask = 0xFF00_0000u32;

    if compression == BI_BITFIELDS.0 {
        if header_size == 40 {
            if data.len() < pixel_offset + 12 {
                return Err("truncated BI_BITFIELDS color masks".to_string());
            }
            r_mask = read_u32_le(data, pixel_offset)?;
            g_mask = read_u32_le(data, pixel_offset + 4)?;
            b_mask = read_u32_le(data, pixel_offset + 8)?;
            a_mask = 0;
            pixel_offset += 12;
        } else if header_size >= 56 {
            r_mask = read_u32_le(data, 40)?;
            g_mask = read_u32_le(data, 44)?;
            b_mask = read_u32_le(data, 48)?;
            a_mask = read_u32_le(data, 52)?;
        }
    }

    if clr_used > 0 {
        pixel_offset = pixel_offset
            .checked_add(clr_used.saturating_mul(4))
            .ok_or_else(|| "DIB palette offset overflow".to_string())?;
    }

    let dst_stride = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "DIB width overflow".to_string())?;
    let total_dst = dst_stride
        .checked_mul(height as usize)
        .ok_or_else(|| "DIB image size overflow".to_string())?;
    let mut bgra = vec![0u8; total_dst];

    match bit_count {
        32 => {
            let src_stride = dst_stride;
            let required = pixel_offset
                .checked_add(
                    src_stride
                        .checked_mul(height as usize)
                        .ok_or_else(|| "DIB source size overflow".to_string())?,
                )
                .ok_or_else(|| "DIB offset overflow".to_string())?;
            if data.len() < required {
                return Err(format!(
                    "truncated 32bpp DIB pixel data: need {required}, got {}",
                    data.len()
                ));
            }

            let standard_bgra = compression == BI_RGB.0
                || (r_mask == 0x00FF_0000 && g_mask == 0x0000_FF00 && b_mask == 0x0000_00FF);

            let mut any_nonzero_alpha = false;
            for dst_y in 0..height as usize {
                let src_y = if top_down {
                    dst_y
                } else {
                    (height as usize) - 1 - dst_y
                };
                let src_row = &data[pixel_offset + src_y * src_stride..][..src_stride];
                let dst_row = &mut bgra[dst_y * dst_stride..][..dst_stride];

                if standard_bgra {
                    dst_row.copy_from_slice(src_row);
                    if compression == BI_BITFIELDS.0 && a_mask == 0 {
                        for px in dst_row.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                    } else if compression == BI_RGB.0 && !any_nonzero_alpha {
                        any_nonzero_alpha = dst_row.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
                    }
                } else {
                    for (src_px, dst_px) in src_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(dst_row.as_chunks_mut::<4>().0)
                    {
                        let word = u32::from_le_bytes(*src_px);
                        dst_px[0] = extract_channel(word, b_mask);
                        dst_px[1] = extract_channel(word, g_mask);
                        dst_px[2] = extract_channel(word, r_mask);
                        dst_px[3] = if a_mask != 0 {
                            extract_channel(word, a_mask)
                        } else {
                            255
                        };
                    }
                }
            }

            // Legacy GDI 32bpp BI_RGB bitmaps frequently store 0 in the unused alpha byte.
            if compression == BI_RGB.0 && !any_nonzero_alpha {
                for px in bgra.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        24 => {
            let src_stride = ((width as usize).checked_mul(3).ok_or("DIB width overflow")? + 3) & !3;
            let required = pixel_offset
                .checked_add(
                    src_stride
                        .checked_mul(height as usize)
                        .ok_or_else(|| "DIB source size overflow".to_string())?,
                )
                .ok_or_else(|| "DIB offset overflow".to_string())?;
            if data.len() < required {
                return Err(format!(
                    "truncated 24bpp DIB pixel data: need {required}, got {}",
                    data.len()
                ));
            }

            for dst_y in 0..height as usize {
                let src_y = if top_down {
                    dst_y
                } else {
                    (height as usize) - 1 - dst_y
                };
                let src_row = &data[pixel_offset + src_y * src_stride..][..src_stride];
                let dst_row = &mut bgra[dst_y * dst_stride..][..dst_stride];

                for x in 0..width as usize {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s]; // B
                    dst_row[d + 1] = src_row[s + 1]; // G
                    dst_row[d + 2] = src_row[s + 2]; // R
                    dst_row[d + 3] = 255; // A
                }
            }
        }
        other => {
            return Err(format!("unsupported DIB bit depth: {other}bpp"));
        }
    }

    Ok(CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width,
        height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ColorRgba;

    fn image_from_colors(width: u32, height: u32, colors: &[ColorRgba]) -> CapturedImage {
        let mut bgra = Vec::with_capacity(colors.len() * 4);
        for c in colors {
            bgra.push(c.b);
            bgra.push(c.g);
            bgra.push(c.r);
            bgra.push(c.a);
        }
        CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width,
            height,
            bgra,
        }
    }

    #[test]
    fn dibv5_roundtrip_preserves_pixels_and_alpha() {
        let img = image_from_colors(
            2,
            2,
            &[
                ColorRgba::new(255, 10, 20, 255),
                ColorRgba::new(30, 200, 40, 128),
                ColorRgba::new(50, 60, 240, 64),
                ColorRgba::new(0, 0, 0, 0),
            ],
        );

        let dib = encode_dibv5_bytes(&img).expect("encode DIBV5");
        assert_eq!(dib.len(), size_of::<BITMAPV5HEADER>() + img.bgra.len());

        let decoded = decode_dib_bytes(&dib).expect("decode DIBV5");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.bgra, img.bgra);
    }

    #[test]
    fn decode_dib_32bpp_top_down_and_zero_alpha_upgrade() {
        // Construct a 40-byte BITMAPINFOHEADER for 2x2 top-down 32bpp BI_RGB with 0 alpha.
        let mut buf = vec![0u8; 40 + 2 * 2 * 4];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
        buf[4..8].copy_from_slice(&2i32.to_le_bytes()); // biWidth
        buf[8..12].copy_from_slice(&(-2i32).to_le_bytes()); // biHeight (top-down)
        buf[12..14].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
        buf[14..16].copy_from_slice(&32u16.to_le_bytes()); // biBitCount
        buf[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB

        // Pixels in BGRA with A=0
        let pixels = [
            10u8, 20, 30, 0, 40, 50, 60, 0, 70, 80, 90, 0, 100, 110, 120, 0,
        ];
        buf[40..].copy_from_slice(&pixels);

        let decoded = decode_dib_bytes(&buf).expect("decode 32bpp top-down");
        assert_eq!(decoded.sample_pixel(0, 0), Some(ColorRgba::rgb(30, 20, 10)));
        assert_eq!(decoded.sample_pixel(1, 0), Some(ColorRgba::rgb(60, 50, 40)));
        assert_eq!(decoded.sample_pixel(0, 1), Some(ColorRgba::rgb(90, 80, 70)));
        assert_eq!(decoded.sample_pixel(1, 1), Some(ColorRgba::rgb(120, 110, 100)));
    }

    #[test]
    fn decode_dib_24bpp_bottom_up_with_padding() {
        // 3x2 24bpp: row bytes = 9 -> padded to 12 bytes per row.
        let mut buf = vec![0u8; 40 + 12 * 2];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes());
        buf[4..8].copy_from_slice(&3i32.to_le_bytes());
        buf[8..12].copy_from_slice(&2i32.to_le_bytes()); // bottom-up
        buf[12..14].copy_from_slice(&1u16.to_le_bytes());
        buf[14..16].copy_from_slice(&24u16.to_le_bytes());
        buf[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB

        // Bottom row (y=1): Blue, Green, Red + 3 bytes padding
        let row_bottom = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0xAA, 0xBB, 0xCC];
        // Top row (y=0): White, Black, Yellow + 3 bytes padding
        let row_top = [255, 255, 255, 0, 0, 0, 0, 255, 255, 0x11, 0x22, 0x33];
        buf[40..52].copy_from_slice(&row_bottom);
        buf[52..64].copy_from_slice(&row_top);

        let decoded = decode_dib_bytes(&buf).expect("decode 24bpp");
        assert_eq!(decoded.width, 3);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.sample_pixel(0, 0), Some(ColorRgba::rgb(255, 255, 255)));
        assert_eq!(decoded.sample_pixel(1, 0), Some(ColorRgba::rgb(0, 0, 0)));
        assert_eq!(decoded.sample_pixel(2, 0), Some(ColorRgba::rgb(255, 255, 0)));
        assert_eq!(decoded.sample_pixel(0, 1), Some(ColorRgba::rgb(0, 0, 255)));
        assert_eq!(decoded.sample_pixel(1, 1), Some(ColorRgba::rgb(0, 255, 0)));
        assert_eq!(decoded.sample_pixel(2, 1), Some(ColorRgba::rgb(255, 0, 0)));
    }

    #[test]
    fn decode_dib_rejects_invalid_inputs() {
        assert!(decode_dib_bytes(&[0u8; 16]).is_err());

        let mut bad_bpp = vec![0u8; 40];
        bad_bpp[0..4].copy_from_slice(&40u32.to_le_bytes());
        bad_bpp[4..8].copy_from_slice(&1i32.to_le_bytes());
        bad_bpp[8..12].copy_from_slice(&1i32.to_le_bytes());
        bad_bpp[14..16].copy_from_slice(&8u16.to_le_bytes());
        assert!(decode_dib_bytes(&bad_bpp).is_err());
    }

    fn utf16le_bytes(units: &[u16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(units.len() * 2);
        for &u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    #[test]
    fn decode_utf16_clipboard_handles_unicode_crlf_and_heap_slack() {
        let mut units: Vec<u16> = "Hello 世界\r\nLine 2\rLine 3".encode_utf16().collect();
        units.push(0); // NUL terminator
        units.extend_from_slice(&[0x0041, 0x0042, 0]); // trailing heap slack must be ignored
        let bytes = utf16le_bytes(&units);

        assert_eq!(
            decode_utf16_clipboard_bytes(&bytes),
            Some("Hello 世界\nLine 2\nLine 3".to_string())
        );
    }

    #[test]
    fn decode_utf16_clipboard_returns_none_for_empty_or_whitespace() {
        assert_eq!(decode_utf16_clipboard_bytes(&[]), None);
        assert_eq!(decode_utf16_clipboard_bytes(&[0x41]), None); // odd single byte
        assert_eq!(decode_utf16_clipboard_bytes(&utf16le_bytes(&[0, 0])), None);

        let ws: Vec<u16> = "  \t\r\n  \0".encode_utf16().collect();
        assert_eq!(decode_utf16_clipboard_bytes(&utf16le_bytes(&ws)), None);
    }
}
