//! Windows native offline OCR powered by `Windows.Media.Ocr`.

use std::thread;

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

use crate::types::CapturedImage;

/// RAII guard for WinRT multithreaded apartment initialization on a dedicated worker thread.
struct WinRtMtaGuard {
    initialized: bool,
}

impl WinRtMtaGuard {
    fn init() -> Self {
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        Self { initialized }
    }
}

impl Drop for WinRtMtaGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

/// Bounding box and text of a single recognized OCR word in original image pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Bounding box, cleaned text, and constituent word boxes of a recognized OCR line in original
/// image pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLineBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub words: Vec<OcrWordBox>,
}

/// Structured OCR output containing both the formatted full text and per-line/per-word bounding
/// boxes in original `CapturedImage` pixel coordinates.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrResult {
    pub text: String,
    pub lines: Vec<OcrLineBox>,
}

/// Recognizes text from a BGRA `CapturedImage` using Windows native offline OCR (`Windows.Media.Ocr`).
///
/// Runs WinRT OCR on a short-lived MTA worker thread so calling from an STA UI thread never
/// deadlocks `IAsyncOperation::get()`.
pub fn recognize_image(img: &CapturedImage, lang_hint: &str) -> Result<String, String> {
    recognize_image_detailed(img, lang_hint).map(|r| r.text)
}

/// Recognizes text and structured line/word bounding boxes (in original `CapturedImage` pixel
/// coordinates) using Windows native offline OCR (`Windows.Media.Ocr`).
///
/// Runs WinRT OCR on a short-lived MTA worker thread so calling from an STA UI thread never
/// deadlocks `IAsyncOperation::get()`.
pub fn recognize_image_detailed(img: &CapturedImage, lang_hint: &str) -> Result<OcrResult, String> {
    validate_image(img)?;

    let width = img.width;
    let height = img.height;
    let bgra = img.bgra.clone();
    let hint = lang_hint.trim().to_string();

    let handle =
        thread::spawn(move || recognize_on_mta_thread_detailed(width, height, bgra, &hint));
    handle
        .join()
        .map_err(|_| "OCR 识别线程异常终止".to_string())?
}

fn validate_image(img: &CapturedImage) -> Result<(), String> {
    if img.width == 0 || img.height == 0 {
        return Err("图片为空，无法进行 OCR 识别".to_string());
    }
    let expected = img
        .stride()
        .checked_mul(img.height as usize)
        .ok_or_else(|| "图片尺寸溢出，无法进行 OCR 识别".to_string())?;
    if img.bgra.len() != expected {
        return Err(format!(
            "无效的 BGRA 图像缓冲区大小：期望 {expected} 字节，实际 {} 字节",
            img.bgra.len()
        ));
    }
    Ok(())
}

fn recognize_on_mta_thread_detailed(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    lang_hint: &str,
) -> Result<OcrResult, String> {
    let _rt = WinRtMtaGuard::init();

    let engine = create_ocr_engine(lang_hint)?;
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).max(64);

    let pass1 = prepare_pass1_bgra(width, height, &bgra, max_dim);

    // Pass 1: Fast path (smart border padding + smooth bilinear upscaling/downscaling).
    let result = recognize_bgra_buffer_detailed(&engine, &pass1, &pass1.bgra)?;
    if !result.text.trim().is_empty() {
        return Ok(result);
    }

    // Pass 2: Low-contrast / light-text / dark-mode enhancement.
    let luma = extract_inverted_luma(&pass1);
    let pass2_bgra = prepare_pass2_contrast_bgra(&pass1, &luma);
    let result = recognize_bgra_buffer_detailed(&engine, &pass1, &pass2_bgra)?;
    if !result.text.trim().is_empty() {
        return Ok(result);
    }

    // Pass 3: Anti-Emoji local adaptive binarization.
    let pass3_bgra = prepare_pass3_adaptive_bgra(&pass1, &luma);
    recognize_bgra_buffer_detailed(&engine, &pass1, &pass3_bgra)
}

/// Maps a bounding rectangle from preprocessed `Pass1Image` coordinates back into original
/// `CapturedImage` pixel coordinates, clamped to `[0, orig_w] x [0, orig_h]`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn unmap_ocr_rect(
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    pad_x: u32,
    pad_y: u32,
    scale_x: f32,
    scale_y: f32,
    orig_w: u32,
    orig_h: u32,
) -> (f32, f32, f32, f32) {
    let sx = if scale_x > 0.0 { scale_x } else { 1.0 };
    let sy = if scale_y > 0.0 { scale_y } else { 1.0 };
    let max_w = orig_w as f32;
    let max_h = orig_h as f32;

    let x0 = ((rx - pad_x as f32) / sx).clamp(0.0, max_w);
    let y0 = ((ry - pad_y as f32) / sy).clamp(0.0, max_h);
    let x1 = ((rx + rw.max(0.0) - pad_x as f32) / sx).clamp(0.0, max_w);
    let y1 = ((ry + rh.max(0.0) - pad_y as f32) / sy).clamp(0.0, max_h);

    (x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn recognize_bgra_buffer_detailed(
    engine: &OcrEngine,
    pass1: &Pass1Image,
    bgra: &[u8],
) -> Result<OcrResult, String> {
    let writer = DataWriter::new().map_err(|e| format!("创建 WinRT DataWriter 失败: {e}"))?;
    writer
        .WriteBytes(bgra)
        .map_err(|e| format!("写入图像字节到 WinRT 缓冲区失败: {e}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| format!("获取 WinRT IBuffer 失败: {e}"))?;

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        pass1.width as i32,
        pass1.height as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| format!("创建 WinRT SoftwareBitmap 失败: {e}"))?;

    let async_op = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("启动 OCR 识别失败: {e}"))?;
    let result = async_op
        .get()
        .map_err(|e| format!("等待 OCR 识别结果失败: {e}"))?;

    let lines = result
        .Lines()
        .map_err(|e| format!("读取 OCR 文本行失败: {e}"))?;
    let count = lines
        .Size()
        .map_err(|e| format!("读取 OCR 文本行数量失败: {e}"))?;

    let mut raw_lines = Vec::with_capacity(count as usize);
    let mut line_boxes = Vec::with_capacity(count as usize);

    for i in 0..count {
        let line = lines
            .GetAt(i)
            .map_err(|e| format!("读取第 {i} 行 OCR 文本失败: {e}"))?;
        let line_text = line
            .Text()
            .map_err(|e| format!("提取第 {i} 行 OCR 字符串失败: {e}"))?
            .to_string();
        raw_lines.push(line_text.clone());

        let clean_line = clean_ocr_line(&line_text);
        let words_view = line
            .Words()
            .map_err(|e| format!("读取第 {i} 行 OCR 词列表失败: {e}"))?;
        let word_count = words_view
            .Size()
            .map_err(|e| format!("读取第 {i} 行 OCR 词数量失败: {e}"))?;

        let mut words = Vec::with_capacity(word_count as usize);
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for j in 0..word_count {
            let word = words_view
                .GetAt(j)
                .map_err(|e| format!("读取第 {i} 行第 {j} 个 OCR 词失败: {e}"))?;
            let wtext = word
                .Text()
                .map_err(|e| format!("提取第 {i} 行第 {j} 个 OCR 词文本失败: {e}"))?
                .to_string();
            let rect = word
                .BoundingRect()
                .map_err(|e| format!("读取第 {i} 行第 {j} 个 OCR 词包围盒失败: {e}"))?;

            let (ox, oy, ow, oh) = unmap_ocr_rect(
                rect.X,
                rect.Y,
                rect.Width,
                rect.Height,
                pass1.pad_x,
                pass1.pad_y,
                pass1.scale_x,
                pass1.scale_y,
                pass1.orig_width,
                pass1.orig_height,
            );

            if !wtext.trim().is_empty() {
                min_x = min_x.min(ox);
                min_y = min_y.min(oy);
                max_x = max_x.max(ox + ow);
                max_y = max_y.max(oy + oh);
                words.push(OcrWordBox {
                    text: wtext,
                    x: ox,
                    y: oy,
                    w: ow,
                    h: oh,
                });
            }
        }

        if !clean_line.is_empty() && !words.is_empty() {
            line_boxes.push(OcrLineBox {
                text: clean_line,
                x: min_x,
                y: min_y,
                w: (max_x - min_x).max(0.0),
                h: (max_y - min_y).max(0.0),
                words,
            });
        }
    }

    Ok(OcrResult {
        text: format_ocr_lines(&raw_lines),
        lines: line_boxes,
    })
}

fn try_engine_for_tag(tag: &str) -> Option<OcrEngine> {
    let lang = Language::CreateLanguage(&HSTRING::from(tag)).ok()?;
    OcrEngine::TryCreateFromLanguage(&lang).ok()
}

fn create_ocr_engine(lang_hint: &str) -> Result<OcrEngine, String> {
    let hint = lang_hint.trim();
    if !hint.is_empty() && !hint.eq_ignore_ascii_case("auto") {
        if let Some(engine) = try_engine_for_tag(hint) {
            return Ok(engine);
        }
    }

    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }

    for fallback in ["zh-Hans-CN", "zh-CN", "en-US"] {
        if let Some(engine) = try_engine_for_tag(fallback) {
            return Ok(engine);
        }
    }

    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        let count = langs.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(lang) = langs.GetAt(i) {
                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(engine);
                }
            }
        }
    }

    Err(
        "系统未安装可用的 Windows OCR 语言包，请在 Windows 设置 -> 时间和语言 -> 语言 中安装中文或英文语言包"
            .to_string(),
    )
}

/// Output of Pass 1 preprocessing (alpha-composited, bilinearly resampled, and border-padded).
#[derive(Debug, Clone)]
pub(crate) struct Pass1Image {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orig_width: u32,
    pub(crate) orig_height: u32,
    pub(crate) pad_x: u32,
    pub(crate) pad_y: u32,
    pub(crate) scale_x: f32,
    pub(crate) scale_y: f32,
    pub(crate) upscale_factor: u32,
    pub(crate) bgra: Vec<u8>,
}

/// Composites transparent BGRA pixels over an opaque white background.
fn composite_alpha_over_white(bgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bgra.len()];
    for (src_px, dst_px) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src_px[3] as u16;
        if a == 255 {
            dst_px.copy_from_slice(src_px);
        } else {
            let inv = 255 - a;
            dst_px[0] = ((src_px[0] as u16 * a + 255 * inv + 127) / 255) as u8;
            dst_px[1] = ((src_px[1] as u16 * a + 255 * inv + 127) / 255) as u8;
            dst_px[2] = ((src_px[2] as u16 * a + 255 * inv + 127) / 255) as u8;
            dst_px[3] = 255;
        }
    }
    out
}

/// Resamples an opaque BGRA image using center-aligned bilinear interpolation.
fn bilinear_resize_bgra(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    if sw == dw && sh == dh {
        return src.to_vec();
    }

    let mut out = vec![0u8; dw * dh * 4];
    let src_stride = sw * 4;
    let dst_stride = dw * 4;
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;
    let max_x = (sw - 1) as f64;
    let max_y = (sh - 1) as f64;

    // Precompute horizontal interpolation indices and weights for speed.
    let mut x0_lut = Vec::with_capacity(dw);
    let mut x1_lut = Vec::with_capacity(dw);
    let mut fx_lut = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx = ((dx as f64 + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        x0_lut.push(x0 * 4);
        x1_lut.push(x1 * 4);
        fx_lut.push((sx - x0 as f64) as f32);
    }

    for dy in 0..dh {
        let sy = ((dy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy - y0 as f64) as f32;
        let inv_fy = 1.0 - fy;

        let row0 = y0 * src_stride;
        let row1 = y1 * src_stride;
        let dst_row = dy * dst_stride;

        for dx in 0..dw {
            let ox0 = x0_lut[dx];
            let ox1 = x1_lut[dx];
            let fx = fx_lut[dx];
            let inv_fx = 1.0 - fx;

            let p00 = row0 + ox0;
            let p10 = row0 + ox1;
            let p01 = row1 + ox0;
            let p11 = row1 + ox1;
            let d = dst_row + dx * 4;

            for c in 0..3 {
                let top = src[p00 + c] as f32 * inv_fx + src[p10 + c] as f32 * fx;
                let bot = src[p01 + c] as f32 * inv_fx + src[p11 + c] as f32 * fx;
                out[d + c] = (top * inv_fy + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out[d + 3] = 255;
        }
    }

    out
}

/// Estimates the dominant background color along the outer border using per-channel median.
pub(crate) fn estimate_border_color(width: u32, height: u32, bgra: &[u8]) -> [u8; 4] {
    let w = width as usize;
    let h = height as usize;
    let stride = w * 4;
    let mut hist_b = [0u32; 256];
    let mut hist_g = [0u32; 256];
    let mut hist_r = [0u32; 256];
    let mut count = 0u32;

    let mut add_px = |offset: usize| {
        hist_b[bgra[offset] as usize] += 1;
        hist_g[bgra[offset + 1] as usize] += 1;
        hist_r[bgra[offset + 2] as usize] += 1;
        count += 1;
    };

    for x in 0..w {
        add_px(x * 4);
    }
    if h > 1 {
        let bottom = (h - 1) * stride;
        for x in 0..w {
            add_px(bottom + x * 4);
        }
    }
    for y in 1..h.saturating_sub(1) {
        let row = y * stride;
        add_px(row);
        if w > 1 {
            add_px(row + (w - 1) * 4);
        }
    }

    let median = |hist: &[u32; 256]| -> u8 {
        let target = count.div_ceil(2);
        let mut acc = 0u32;
        for (v, &c) in hist.iter().enumerate() {
            acc += c;
            if acc >= target {
                return v as u8;
            }
        }
        255
    };

    [median(&hist_b), median(&hist_g), median(&hist_r), 255]
}

/// Pass 1 preprocessing: alpha-composites over white, bilinearly upscales small images (3x for
/// very small strips, 2x for medium-small images) or smoothly downscales oversized images, and adds
/// adaptive border padding filled with the estimated border background color.
pub(crate) fn prepare_pass1_bgra(
    width: u32,
    height: u32,
    bgra: &[u8],
    max_dim: u32,
) -> Pass1Image {
    let max_dim = max_dim.max(1);
    let opaque = composite_alpha_over_white(bgra);
    let border_color = estimate_border_color(width, height, &opaque);

    let desired_pad = if max_dim >= 64 { 24u32 } else { 0u32 };
    let max_content = max_dim.saturating_sub(desired_pad * 2).max(1);

    let (scaled_w, scaled_h, upscale_factor) = if width > max_dim || height > max_dim {
        let scale = (max_dim as f64 / width as f64).min(max_dim as f64 / height as f64);
        (
            ((width as f64 * scale).round() as u32).clamp(1, max_dim),
            ((height as f64 * scale).round() as u32).clamp(1, max_dim),
            1u32,
        )
    } else if height < 72 || width < 180 {
        let scale = 3.0_f64
            .min(max_content as f64 / width as f64)
            .min(max_content as f64 / height as f64)
            .max(1.0);
        let sw = ((width as f64 * scale).round() as u32).clamp(1, max_dim);
        let sh = ((height as f64 * scale).round() as u32).clamp(1, max_dim);
        let factor = (scale.round() as u32).clamp(1, 3);
        (sw, sh, factor)
    } else if height < 360 || width < 900 {
        let scale = 2.0_f64
            .min(max_content as f64 / width as f64)
            .min(max_content as f64 / height as f64)
            .max(1.0);
        let sw = ((width as f64 * scale).round() as u32).clamp(1, max_dim);
        let sh = ((height as f64 * scale).round() as u32).clamp(1, max_dim);
        let factor = (scale.round() as u32).clamp(1, 2);
        (sw, sh, factor)
    } else {
        (width, height, 1u32)
    };

    let resampled = bilinear_resize_bgra(width, height, &opaque, scaled_w, scaled_h);
    let scale_x = scaled_w as f32 / width.max(1) as f32;
    let scale_y = scaled_h as f32 / height.max(1) as f32;

    let pad_x = desired_pad.min(max_dim.saturating_sub(scaled_w) / 2);
    let pad_y = desired_pad.min(max_dim.saturating_sub(scaled_h) / 2);
    let out_w = scaled_w + pad_x * 2;
    let out_h = scaled_h + pad_y * 2;

    if pad_x == 0 && pad_y == 0 {
        return Pass1Image {
            width: out_w,
            height: out_h,
            orig_width: width,
            orig_height: height,
            pad_x: 0,
            pad_y: 0,
            scale_x,
            scale_y,
            upscale_factor,
            bgra: resampled,
        };
    }

    let mut padded = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    for px in padded.as_chunks_mut::<4>().0.iter_mut() {
        px.copy_from_slice(&border_color);
    }

    let src_stride = (scaled_w as usize) * 4;
    let dst_stride = (out_w as usize) * 4;
    let x_offset = (pad_x as usize) * 4;
    for y in 0..scaled_h as usize {
        let src_row = y * src_stride;
        let dst_row = (y + pad_y as usize) * dst_stride + x_offset;
        padded[dst_row..dst_row + src_stride]
            .copy_from_slice(&resampled[src_row..src_row + src_stride]);
    }

    Pass1Image {
        width: out_w,
        height: out_h,
        orig_width: width,
        orig_height: height,
        pad_x,
        pad_y,
        scale_x,
        scale_y,
        upscale_factor,
        bgra: padded,
    }
}

/// Converts a Pass 1 BGRA image to luminance (`0.299 R + 0.587 G + 0.114 B`), automatically
/// inverting when the border background is dark (mean border luminance < 128.0) so text is always
/// dark ink on a bright background.
pub(crate) fn extract_inverted_luma(img: &Pass1Image) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let mut luma = Vec::with_capacity(w * h);

    for px in img.bgra.as_chunks::<4>().0.iter() {
        let y = (0.114 * px[0] as f32 + 0.587 * px[1] as f32 + 0.299 * px[2] as f32)
            .round()
            .clamp(0.0, 255.0) as u8;
        luma.push(y);
    }

    let mut border_sum = 0u64;
    let mut border_count = 0u64;
    for &v in luma.iter().take(w) {
        border_sum += v as u64;
        border_count += 1;
    }
    if h > 1 {
        let bottom = (h - 1) * w;
        for x in 0..w {
            border_sum += luma[bottom + x] as u64;
            border_count += 1;
        }
    }
    for y in 1..h.saturating_sub(1) {
        border_sum += luma[y * w] as u64;
        border_count += 1;
        if w > 1 {
            border_sum += luma[y * w + (w - 1)] as u64;
            border_count += 1;
        }
    }

    let mean_border = if border_count > 0 {
        border_sum as f64 / border_count as f64
    } else {
        255.0
    };

    if mean_border < 128.0 {
        for v in &mut luma {
            *v = 255 - *v;
        }
    }

    luma
}

/// Pass 2 preprocessing: robust 1%..99% percentile contrast stretching (computed over the unpadded
/// content region via 256-bin histogram so colorful Emojis or isolated pixels do not collapse the
/// dynamic range), gentle gamma darkening for faint strokes, and a 3×3 unsharp mask (`amount = 0.6`).
pub(crate) fn prepare_pass2_contrast_bgra(img: &Pass1Image, luma: &[u8]) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let x_start = (img.pad_x as usize).min(w.saturating_sub(1));
    let x_end = w.saturating_sub(img.pad_x as usize).max(x_start + 1);
    let y_start = (img.pad_y as usize).min(h.saturating_sub(1));
    let y_end = h.saturating_sub(img.pad_y as usize).max(y_start + 1);

    let mut hist = [0u32; 256];
    let mut total = 0u32;
    let mut min_v = 255u8;
    let mut max_v = 0u8;
    for y in y_start..y_end {
        let row = y * w;
        for x in x_start..x_end {
            let v = luma[row + x];
            hist[v as usize] += 1;
            total += 1;
            if v < min_v {
                min_v = v;
            }
            if v > max_v {
                max_v = v;
            }
        }
    }

    // Uniform / near-uniform blank image: keep bright white to avoid amplifying sensor noise.
    if max_v.saturating_sub(min_v) < 4 || total == 0 {
        let mut out = vec![255u8; w * h * 4];
        for px in out.as_chunks_mut::<4>().0.iter_mut() {
            px[0] = 255;
            px[1] = 255;
            px[2] = 255;
            px[3] = 255;
        }
        return out;
    }

    let low_target = ((total as f64) * 0.01).ceil().max(1.0) as u32;
    let high_target = ((total as f64) * 0.99).ceil().max(1.0) as u32;

    let mut acc = 0u32;
    let mut p_low = min_v;
    let mut p_high = max_v;
    let mut found_low = false;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if !found_low && acc >= low_target {
            p_low = v as u8;
            found_low = true;
        }
        if acc >= high_target {
            p_high = v as u8;
            break;
        }
    }

    if p_high.saturating_sub(p_low) < 4 {
        p_low = min_v;
        p_high = max_v;
    }

    // Build 256-entry LUT combining percentile stretch and gentle gamma boost (1.6) for faint ink.
    let range = (p_high - p_low) as f32;
    let mut lut = [0.0f32; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let norm = ((v as f32 - p_low as f32) / range).clamp(0.0, 1.0);
        *slot = norm.powf(1.6) * 255.0;
    }

    let mut stretched = vec![0.0f32; w * h];
    for (i, &v) in luma.iter().enumerate() {
        stretched[i] = lut[v as usize];
    }

    // Subtle 3x3 Gaussian unsharp mask (amount = 0.6) to crisp thin anti-aliased strokes.
    const AMOUNT: f32 = 0.6;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let ym1 = y.saturating_sub(1) * w;
        let y0 = y * w;
        let yp1 = (y + 1).min(h - 1) * w;
        for x in 0..w {
            let xm1 = x.saturating_sub(1);
            let xp1 = (x + 1).min(w - 1);

            let blur = (stretched[ym1 + xm1]
                + 2.0 * stretched[ym1 + x]
                + stretched[ym1 + xp1]
                + 2.0 * stretched[y0 + xm1]
                + 4.0 * stretched[y0 + x]
                + 2.0 * stretched[y0 + xp1]
                + stretched[yp1 + xm1]
                + 2.0 * stretched[yp1 + x]
                + stretched[yp1 + xp1])
                * (1.0 / 16.0);

            let center = stretched[y0 + x];
            let sharp = (center + AMOUNT * (center - blur))
                .round()
                .clamp(0.0, 255.0) as u8;
            let d = (y0 + x) * 4;
            out[d] = sharp;
            out[d + 1] = sharp;
            out[d + 2] = sharp;
            out[d + 3] = 255;
        }
    }

    out
}

/// Pass 3 preprocessing: anti-Emoji O(W*H) local adaptive binarization using a summed-area table.
/// Marks a pixel as dark ink (`0`) when `luma + delta < local_mean` (`delta = 5`), otherwise white
/// (`255`), making faint gray text completely immune to nearby vivid colorful Emojis.
pub(crate) fn prepare_pass3_adaptive_bgra(img: &Pass1Image, luma: &[u8]) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let sat_w = w + 1;

    // Build summed-area table (integral image) in O(W*H).
    let mut sat = vec![0u64; sat_w * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        let src_row = y * w;
        let prev_sat_row = y * sat_w;
        let cur_sat_row = (y + 1) * sat_w;
        for x in 0..w {
            row_sum += luma[src_row + x] as u64;
            sat[cur_sat_row + x + 1] = sat[prev_sat_row + x + 1] + row_sum;
        }
    }

    // Window radius 9..=15px scaled with upscale factor (19x19 at 1x, 25x25 at 2x, 31x31 at 3x).
    let radius = match img.upscale_factor {
        0 | 1 => 9usize,
        2 => 12usize,
        _ => 15usize,
    };
    const DELTA: u64 = 5;

    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(h);
        let row_y0 = y0 * sat_w;
        let row_y1 = y1 * sat_w;
        let src_row = y * w;

        for x in 0..w {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(w);
            let area = ((x1 - x0) * (y1 - y0)) as u64;
            let sum = sat[row_y1 + x1] + sat[row_y0 + x0] - sat[row_y0 + x1] - sat[row_y1 + x0];

            let v = luma[src_row + x] as u64;
            let bin = if (v + DELTA) * area < sum { 0u8 } else { 255u8 };
            let d = (src_row + x) * 4;
            out[d] = bin;
            out[d + 1] = bin;
            out[d + 2] = bin;
            out[d + 3] = 255;
        }
    }

    out
}

/// Composites any transparent BGRA pixels over an opaque white background (valid for
/// `BitmapAlphaMode::Premultiplied` and ideal for OCR contrast) and scales the image down smoothly
/// with bilinear interpolation if either dimension exceeds `max_dim`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn prepare_ocr_bgra(
    width: u32,
    height: u32,
    bgra: &[u8],
    max_dim: u32,
) -> (u32, u32, Vec<u8>) {
    let max_dim = max_dim.max(1);
    let opaque = composite_alpha_over_white(bgra);
    if width <= max_dim && height <= max_dim {
        return (width, height, opaque);
    }

    let scale_w = max_dim as f64 / width as f64;
    let scale_h = max_dim as f64 / height as f64;
    let scale = scale_w.min(scale_h);
    let dst_w = ((width as f64 * scale).round() as u32).clamp(1, max_dim);
    let dst_h = ((height as f64 * scale).round() as u32).clamp(1, max_dim);
    let resized = bilinear_resize_bgra(width, height, &opaque, dst_w, dst_h);
    (dst_w, dst_h, resized)
}

/// Returns `true` if `c` is a CJK ideograph, Japanese kana, or Korean Hangul character.
pub(crate) fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF   // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x31F0..=0x31FF // Katakana Phonetic Extensions
        | 0x1100..=0x11FF // Hangul Jamo
        | 0xAC00..=0xD7AF // Hangul Syllables
        | 0x20000..=0x2FA1F // CJK Extensions B..F & Compatibility Supplement
    )
}

/// Returns `true` if `c` is fullwidth CJK punctuation/symbols that should not be separated by
/// artificial OCR spaces from neighboring CJK characters.
fn is_cjk_punct(c: char) -> bool {
    matches!(
        c as u32,
        0x3001..=0x303F   // CJK Symbols and Punctuation (excluding U+3000 ideographic space)
        | 0xFF01..=0xFF60 // Fullwidth ASCII variants & brackets
        | 0xFFE0..=0xFFE6 // Fullwidth symbol variants
    )
}

fn is_cjk_or_punct(c: char) -> bool {
    is_cjk_char(c) || is_cjk_punct(c)
}

/// Cleans a single OCR line by collapsing whitespace runs and removing bogus spaces inserted by
/// Windows OCR between adjacent CJK characters / CJK punctuation while preserving spaces between
/// Latin words and mixed CJK-Latin boundaries.
pub fn clean_ocr_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut prev_non_ws: Option<char> = None;
    let mut pending_space = false;

    for ch in line.chars() {
        if ch.is_whitespace() {
            if prev_non_ws.is_some() {
                pending_space = true;
            }
            continue;
        }

        if pending_space {
            if let Some(prev) = prev_non_ws {
                let drop_space = is_cjk_or_punct(prev) && is_cjk_or_punct(ch);
                if !drop_space {
                    out.push(' ');
                }
            }
            pending_space = false;
        }

        out.push(ch);
        prev_non_ws = Some(ch);
    }

    out
}

/// Formats OCR output lines cleanly with smart CJK word-spacing and blank-line removal.
pub fn format_ocr_lines<S: AsRef<str>>(lines: &[S]) -> String {
    let mut cleaned = Vec::with_capacity(lines.len());
    for line in lines {
        let s = clean_ocr_line(line.as_ref());
        if !s.is_empty() {
            cleaned.push(s);
        }
    }
    cleaned.join("\n")
}

/// Returns `true` if `word`'s bounding box intersects the normalized drag selection rectangle
/// spanned by `start` and `end`.
pub fn word_intersects_selection(word: &OcrWordBox, start: (f32, f32), end: (f32, f32)) -> bool {
    let min_x = start.0.min(end.0);
    let max_x = start.0.max(end.0);
    let min_y = start.1.min(end.1);
    let max_y = start.1.max(end.1);

    let wx1 = word.x + word.w.max(0.0);
    let wy1 = word.y + word.h.max(0.0);
    wx1 >= min_x && word.x <= max_x && wy1 >= min_y && word.y <= max_y
}

/// Extracts all OCR words intersecting the normalized drag rectangle between `start` and `end`,
/// preserving line breaks between distinct `OcrLineBox`es and joining words within a line via
/// [`clean_ocr_line`] (removing bogus spaces between CJK characters while keeping Latin spaces).
pub fn extract_selected_text(lines: &[OcrLineBox], start: (f32, f32), end: (f32, f32)) -> String {
    let mut out_lines = Vec::new();

    for line in lines {
        let mut selected_words: Vec<&str> = Vec::new();
        for word in &line.words {
            if word_intersects_selection(word, start, end) {
                selected_words.push(word.text.as_str());
            }
        }
        if !selected_words.is_empty() {
            let joined = selected_words.join(" ");
            let cleaned = clean_ocr_line(&joined);
            if !cleaned.is_empty() {
                out_lines.push(cleaned);
            }
        }
    }

    out_lines.join("\n")
}

pub fn display_result(result: Result<String, String>, translate: bool) -> (String, bool) {
    match result {
        Ok(text) if !text.trim().is_empty() => (text, translate),
        Ok(_) => ("未识别到文字".into(), false),
        Err(err) => (format!("OCR 识别失败：{err}"), false),
    }
}

#[test]
fn auto_translate_only_recognized_text() {
    assert!(!display_result(Err("failed".into()), true).1);
    assert!(!display_result(Ok(" ".into()), true).1);
    assert!(display_result(Ok("文字".into()), true).1);
    assert!(!display_result(Ok("文字".into()), false).1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ocr_lines_strips_bogus_cjk_spaces() {
        let lines = vec![
            "你 好 世 界".to_string(),
            "这 是 一 段 测 试 文 本 ， 包 含 标 点 ！".to_string(),
        ];
        assert_eq!(
            format_ocr_lines(&lines),
            "你好世界\n这是一段测试文本，包含标点！"
        );
    }

    #[test]
    fn format_ocr_lines_preserves_latin_and_mixed_spacing() {
        let lines = vec![
            "Hello   world   from   Rust".to_string(),
            "欢 迎 使 用 HG Jietu 截 图 工 具".to_string(),
            "  版 本 v1.2 已 发 布  ".to_string(),
        ];
        assert_eq!(
            format_ocr_lines(&lines),
            "Hello world from Rust\n欢迎使用 HG Jietu 截图工具\n版本 v1.2 已发布"
        );
    }

    #[test]
    fn format_ocr_lines_handles_japanese_korean_and_empty_lines() {
        let lines = vec![
            "   ".to_string(),
            "".to_string(),
            "こ ん に ち は 世 界".to_string(),
            "\t\n".to_string(),
            "안 녕 하 세 요".to_string(),
        ];
        assert_eq!(format_ocr_lines(&lines), "こんにちは世界\n안녕하세요");

        let empty: Vec<String> = Vec::new();
        assert_eq!(format_ocr_lines(&empty), "");
    }

    #[test]
    fn recognize_image_rejects_empty_and_malformed_images() {
        let zero_w = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 0,
            height: 10,
            bgra: Vec::new(),
        };
        assert!(recognize_image(&zero_w, "auto").is_err());

        let zero_h = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 10,
            height: 0,
            bgra: Vec::new(),
        };
        assert!(recognize_image(&zero_h, "auto").is_err());

        let malformed = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 4,
            height: 4,
            bgra: vec![0u8; 10],
        };
        assert!(recognize_image(&malformed, "zh-CN").is_err());
    }

    #[test]
    fn prepare_ocr_bgra_composites_alpha_and_downscales() {
        // 2x1: first pixel fully transparent black -> becomes opaque white; second opaque red -> unchanged.
        let src = vec![0, 0, 0, 0, 0, 0, 255, 255];
        let (w, h, out) = prepare_ocr_bgra(2, 1, &src, 2600);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
        assert_eq!(&out[4..8], &[0, 0, 255, 255]);

        // 4000x2000 downscaled to max_dim=2000 -> 2000x1000
        let big = vec![255u8; 40 * 20 * 4];
        let (dw, dh, dout) = prepare_ocr_bgra(40, 20, &big, 20);
        assert_eq!((dw, dh), (20, 10));
        assert_eq!(dout.len(), 20 * 10 * 4);
    }

    #[test]
    fn recognize_image_blank_image_completes_without_deadlock() {
        let blank = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: 64,
            height: 32,
            bgra: vec![255u8; 64 * 32 * 4],
        };
        match recognize_image(&blank, "auto") {
            Ok(text) => assert!(text.trim().is_empty()),
            Err(msg) => assert!(!msg.is_empty()),
        }
    }

    #[test]
    fn pass1_upscales_small_images_pads_border_and_interpolates_smoothly() {
        // 40x20 narrow strip -> 3x upscale (120x60) + 24px border padding -> 168x108.
        let mut small = vec![0u8; 40 * 20 * 4];
        for y in 0..20usize {
            for x in 0..40usize {
                let d = (y * 40 + x) * 4;
                // Dark border, bright right half interior to verify bilinear transition.
                let v = if x < 20 || x == 39 || y == 0 || y == 19 {
                    32u8
                } else {
                    240u8
                };
                small[d] = v;
                small[d + 1] = v;
                small[d + 2] = v;
                small[d + 3] = 255;
            }
        }
        let p1 = prepare_pass1_bgra(40, 20, &small, 2600);
        assert_eq!((p1.width, p1.height), (168, 108));
        assert_eq!((p1.pad_x, p1.pad_y), (24, 24));
        assert_eq!(p1.upscale_factor, 3);
        // Padded corner should match estimated dark border color [32, 32, 32, 255].
        assert_eq!(&p1.bgra[0..4], &[32, 32, 32, 255]);

        // Verify bilinear smoothness across the vertical step edge (intermediate values exist).
        let mid_y = (p1.height / 2) as usize;
        let row_start = mid_y * (p1.width as usize) * 4;
        let mut has_intermediate = false;
        for x in (p1.pad_x as usize)..(p1.width - p1.pad_x) as usize {
            let v = p1.bgra[row_start + x * 4];
            if v > 40 && v < 230 {
                has_intermediate = true;
                break;
            }
        }
        assert!(
            has_intermediate,
            "expected bilinear upscaling to produce smooth intermediate transition values"
        );

        // 300x100 medium-small image -> 2x upscale (600x200) + 24px pad -> 648x248.
        let med = vec![255u8; 300 * 100 * 4];
        let p1_med = prepare_pass1_bgra(300, 100, &med, 2600);
        assert_eq!((p1_med.width, p1_med.height), (648, 248));
        assert_eq!(p1_med.upscale_factor, 2);
    }

    #[test]
    fn pass2_inverts_dark_background_and_stretches_faint_gray_text() {
        // 80x30 dark background (#202020) with faint gray horizontal stroke (#484848).
        let w = 80usize;
        let h = 30usize;
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let d = (y * w + x) * 4;
                let is_stroke = (12..=17).contains(&y) && (15..=65).contains(&x);
                let v = if is_stroke { 0x48u8 } else { 0x20u8 };
                bgra[d] = v;
                bgra[d + 1] = v;
                bgra[d + 2] = v;
                bgra[d + 3] = 255;
            }
        }

        let p1 = prepare_pass1_bgra(w as u32, h as u32, &bgra, 2600);
        let luma = extract_inverted_luma(&p1);
        // Dark background should be inverted to bright (> 200).
        assert!(luma[0] > 200, "expected inverted dark border to be bright");

        let p2 = prepare_pass2_contrast_bgra(&p1, &luma);
        let pw = p1.width as usize;
        let ph = p1.height as usize;

        // Background pixel in corner should be near pure white.
        let bg_v = p2[0];
        assert!(bg_v >= 250, "expected white background, got {bg_v}");

        // Center pixel (inside the faint gray stroke) should be stretched to dark ink.
        let center_idx = ((ph / 2) * pw + (pw / 2)) * 4;
        let stroke_v = p2[center_idx];
        assert!(
            stroke_v <= 30,
            "expected faint dark-mode stroke to become dark ink, got {stroke_v}"
        );
    }

    #[test]
    fn pass3_adaptive_binarization_extracts_faint_text_next_to_colorful_emoji() {
        // 120x32 white background with a vivid colorful Emoji block on the left and very faint
        // #C8C8C8 gray text stroke on the right.
        let w = 120usize;
        let h = 32usize;
        let mut bgra = vec![255u8; w * h * 4];

        // Vivid Emoji block: x in 8..26, y in 7..25 (saturated orange-red + dark outline).
        for y in 7..25 {
            for x in 8..26 {
                let d = (y * w + x) * 4;
                let is_outline = x == 8 || x == 25 || y == 7 || y == 24;
                if is_outline {
                    bgra[d] = 20;
                    bgra[d + 1] = 20;
                    bgra[d + 2] = 20;
                } else {
                    bgra[d] = 10; // B
                    bgra[d + 1] = 140; // G
                    bgra[d + 2] = 250; // R
                }
                bgra[d + 3] = 255;
            }
        }

        // Faint #C8C8C8 (200) vertical stroke at x in 78..80, y in 8..24.
        for y in 8..24 {
            for x in 78..80 {
                let d = (y * w + x) * 4;
                bgra[d] = 0xC8;
                bgra[d + 1] = 0xC8;
                bgra[d + 2] = 0xC8;
                bgra[d + 3] = 255;
            }
        }

        let p1 = prepare_pass1_bgra(w as u32, h as u32, &bgra, 2600);
        let luma = extract_inverted_luma(&p1);
        let p3 = prepare_pass3_adaptive_bgra(&p1, &luma);

        let pw = p1.width as usize;
        // Sample the upscaled faint stroke center: x = pad_x + 79*3, y = pad_y + 16*3.
        let sx = (p1.pad_x as usize) + 79 * (p1.upscale_factor as usize);
        let sy = (p1.pad_y as usize) + 16 * (p1.upscale_factor as usize);
        let stroke_val = p3[(sy * pw + sx) * 4];
        assert_eq!(
            stroke_val, 0,
            "expected faint #C8C8C8 stroke next to vivid emoji to binarize to black ink (0)"
        );

        // Sample clean white background away from stroke: x = pad_x + 100*3, y = sy.
        let bx = (p1.pad_x as usize) + 100 * (p1.upscale_factor as usize);
        let bg_val = p3[(sy * pw + bx) * 4];
        assert_eq!(
            bg_val, 255,
            "expected white background to remain white (255)"
        );
    }

    #[test]
    fn recognize_image_live_small_faint_gray_text_via_gdi() {
        use windows::core::w;
        use windows::Win32::Foundation::{COLORREF, RECT};
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
            GdiFlush, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO,
            BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
            DIB_RGB_COLORS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL,
            OUT_DEFAULT_PRECIS, TRANSPARENT,
        };

        let w_px: i32 = 160;
        let h_px: i32 = 32;
        let mut bgra = vec![255u8; (w_px * h_px * 4) as usize];

        unsafe {
            let hdc = CreateCompatibleDC(None);
            assert!(!hdc.is_invalid());

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w_px,
                    biHeight: -h_px, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("CreateDIBSection failed");
            assert!(!bits.is_null());

            let old_bmp = SelectObject(hdc, hbmp);

            // Fill background with pure white #FFFFFF.
            let slice = std::slice::from_raw_parts_mut(bits as *mut u8, (w_px * h_px * 4) as usize);
            slice.fill(255);

            // Small 14px Segoe UI font in faint gray #B0B0B0.
            let hfont = CreateFontW(
                -14,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(hdc, hfont);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(0x00B0_B0B0));

            let mut text_utf16: Vec<u16> = "Hello 2026".encode_utf16().collect();
            let mut rect = RECT {
                left: 8,
                top: 0,
                right: w_px - 8,
                bottom: h_px,
            };
            DrawTextW(
                hdc,
                &mut text_utf16,
                &mut rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            let _ = GdiFlush();

            bgra.copy_from_slice(slice);
            // GDI DrawTextW zeroes the alpha byte of drawn pixels; restore opaque alpha.
            for px in bgra.as_chunks_mut::<4>().0.iter_mut() {
                px[3] = 255;
            }

            SelectObject(hdc, old_font);
            SelectObject(hdc, old_bmp);
            let _ = DeleteObject(hfont);
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(hdc);
        }

        let img = CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: w_px as u32,
            height: h_px as u32,
            bgra,
        };

        match recognize_image(&img, "en-US") {
            Ok(recognized) => {
                let upper = recognized.to_ascii_uppercase();
                assert!(
                    upper.contains("HELLO") && upper.contains("2026"),
                    "expected OCR to recognize small faint #B0B0B0 text 'Hello 2026', got: {recognized:?}"
                );
            }
            Err(msg) => {
                // Gracefully accept environments without installed Windows OCR language packs.
                assert!(!msg.is_empty());
            }
        }
    }

    #[test]
    fn unmap_ocr_rect_inverts_padding_scaling_and_clamps_bounds() {
        // 3x upscale with 24px padding on a 100x50 image:
        // Original word at (10, 5, 20, 12) -> OCR bitmap rect at (24 + 30, 24 + 15, 60, 36).
        let (x, y, w, h) = unmap_ocr_rect(54.0, 39.0, 60.0, 36.0, 24, 24, 3.0, 3.0, 100, 50);
        assert!((x - 10.0).abs() < 1e-4);
        assert!((y - 5.0).abs() < 1e-4);
        assert!((w - 20.0).abs() < 1e-4);
        assert!((h - 12.0).abs() < 1e-4);

        // Downscaled 0.5x with 0 padding on a 4000x2000 image:
        let (dx, dy, dw, dh) = unmap_ocr_rect(100.0, 50.0, 40.0, 20.0, 0, 0, 0.5, 0.5, 4000, 2000);
        assert!((dx - 200.0).abs() < 1e-4);
        assert!((dy - 100.0).abs() < 1e-4);
        assert!((dw - 80.0).abs() < 1e-4);
        assert!((dh - 40.0).abs() < 1e-4);

        // Out-of-bounds rect starting inside padding and extending past image edge gets clamped.
        let (cx, cy, cw, ch) = unmap_ocr_rect(10.0, 10.0, 500.0, 300.0, 24, 24, 2.0, 2.0, 100, 50);
        assert_eq!((cx, cy, cw, ch), (0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn extract_selected_text_handles_cjk_latin_multiline_and_reversed_drag() {
        let lines = vec![
            OcrLineBox {
                text: "你好世界".to_string(),
                x: 10.0,
                y: 10.0,
                w: 80.0,
                h: 20.0,
                words: vec![
                    OcrWordBox { text: "你".into(), x: 10.0, y: 10.0, w: 18.0, h: 20.0 },
                    OcrWordBox { text: "好".into(), x: 30.0, y: 10.0, w: 18.0, h: 20.0 },
                    OcrWordBox { text: "世".into(), x: 50.0, y: 10.0, w: 18.0, h: 20.0 },
                    OcrWordBox { text: "界".into(), x: 70.0, y: 10.0, w: 18.0, h: 20.0 },
                ],
            },
            OcrLineBox {
                text: "Hello Rust world".to_string(),
                x: 10.0,
                y: 40.0,
                w: 150.0,
                h: 20.0,
                words: vec![
                    OcrWordBox { text: "Hello".into(), x: 10.0, y: 40.0, w: 40.0, h: 20.0 },
                    OcrWordBox { text: "Rust".into(), x: 58.0, y: 40.0, w: 36.0, h: 20.0 },
                    OcrWordBox { text: "world".into(), x: 102.0, y: 40.0, w: 48.0, h: 20.0 },
                ],
            },
        ];

        // Select middle of line 1 ("好世") using reversed drag (bottom-right to top-left).
        assert_eq!(
            extract_selected_text(&lines, (60.0, 25.0), (35.0, 12.0)),
            "好世"
        );

        // Select across both lines: "你好" on line 1 and "Hello Rust" on line 2.
        assert_eq!(
            extract_selected_text(&lines, (12.0, 15.0), (45.0, 50.0)),
            "你好\nHello"
        );
        assert_eq!(
            extract_selected_text(&lines, (12.0, 15.0), (65.0, 50.0)),
            "你好世\nHello Rust"
        );

        // Selection outside all words returns empty string.
        assert_eq!(
            extract_selected_text(&lines, (200.0, 200.0), (250.0, 250.0)),
            ""
        );
    }
}
