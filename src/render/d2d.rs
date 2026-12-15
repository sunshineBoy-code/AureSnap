//! Direct2D / DirectWrite hardware-accelerated renderer wrapper.
//!
//! Explicitly configures DPI to `(96.0, 96.0)` so Direct2D coordinates match
//! physical virtual-screen pixels 1:1 with zero HiDPI blurriness or drift.

use std::cell::RefCell;
use std::ffi::c_void;

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1Factory1, ID2D1HwndRenderTarget,
    ID2D1Layer, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_BITMAP_PROPERTIES,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::types::{CapturedImage, ColorRgba, PointF, RectI};

thread_local! {
    static CACHED_D2D_FACTORY: RefCell<Option<ID2D1Factory1>> = const { RefCell::new(None) };
    static CACHED_DWRITE_FACTORY: RefCell<Option<IDWriteFactory>> = const { RefCell::new(None) };
}

pub(crate) fn get_or_create_d2d_factory() -> Result<ID2D1Factory1, String> {
    CACHED_D2D_FACTORY.with(|cell| {
        if let Some(ref existing) = *cell.borrow() {
            return Ok(existing.clone());
        }
        let factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?
        };
        *cell.borrow_mut() = Some(factory.clone());
        Ok(factory)
    })
}

fn get_or_create_dwrite_factory() -> Result<IDWriteFactory, String> {
    CACHED_DWRITE_FACTORY.with(|cell| {
        if let Some(ref existing) = *cell.borrow() {
            return Ok(existing.clone());
        }
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?
        };
        *cell.borrow_mut() = Some(dwrite.clone());
        Ok(dwrite)
    })
}

/// Hardware-accelerated Direct2D + DirectWrite renderer bound to an HWND.
pub struct D2DRenderer {
    pub factory: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub rt: ID2D1HwndRenderTarget,
    pub brush: ID2D1SolidColorBrush,
    pub layer: Option<ID2D1Layer>,
    pub ui_text_format: IDWriteTextFormat,
    pub ui_text_center: IDWriteTextFormat,
    pub ui_text_bold_center: IDWriteTextFormat,
    pub ui_small_format: IDWriteTextFormat,
    pub ui_tooltip_format: IDWriteTextFormat,
    pub round_stroke: ID2D1StrokeStyle,
    annotation_font_cache: Option<(u32, IDWriteTextFormat)>,
    step_number_font_cache: Option<(u32, IDWriteTextFormat)>,
}

impl D2DRenderer {
    /// Creates an HWND render target pinned to `96.0 x 96.0` DPI for 1:1 physical
    /// pixel rendering, reusing thread-local cached Direct2D 1.1 and DirectWrite factories.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        let factory = get_or_create_d2d_factory()?;
        let dwrite = get_or_create_dwrite_factory()?;

        unsafe {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };

            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: width.max(1),
                    height: height.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };

            let rt = factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
                .map_err(|e| format!("CreateHwndRenderTarget failed: {e}"))?;

            // Explicitly lock DPI to 96.0 so D2D DIPs == physical pixels 1:1.
            rt.SetDpi(96.0, 96.0);

            let brush = rt
                .CreateSolidColorBrush(&color_to_d2d(ColorRgba::WHITE), None)
                .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

            let layer = rt.CreateLayer(None).ok();

            let ui_text_format = dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (ui) failed: {e}"))?;

            let ui_text_center = dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (ui_center) failed: {e}"))?;
            let _ = ui_text_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = ui_text_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let ui_text_bold_center = dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    13.0,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (ui_bold_center) failed: {e}"))?;
            let _ = ui_text_bold_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = ui_text_bold_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let ui_small_format = dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    10.5,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (ui_small) failed: {e}"))?;

            let ui_tooltip_format = dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    11.5,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (ui_tooltip) failed: {e}"))?;
            let _ = ui_tooltip_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = ui_tooltip_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = ID2D1Factory::CreateStrokeStyle(&factory, &stroke_props, None)
                .map_err(|e| format!("CreateStrokeStyle failed: {e}"))?;

            Ok(Self {
                factory,
                dwrite,
                rt,
                brush,
                layer,
                ui_text_format,
                ui_text_center,
                ui_text_bold_center,
                ui_small_format,
                ui_tooltip_format,
                round_stroke,
                annotation_font_cache: None,
                step_number_font_cache: None,
            })
        }
    }

    /// Resizes the render target backing store while preserving 96.0 DPI.
    pub fn resize(&self, width: u32, height: u32) -> Result<(), String> {
        unsafe {
            self.rt
                .Resize(&D2D_SIZE_U {
                    width: width.max(1),
                    height: height.max(1),
                })
                .map_err(|e| format!("RenderTarget::Resize failed: {e}"))?;
            self.rt.SetDpi(96.0, 96.0);
        }
        Ok(())
    }

    /// Uploads a top-down 32-bit BGRA `CapturedImage` to a GPU `ID2D1Bitmap`.
    pub fn create_bitmap_from_bgra(&self, img: &CapturedImage) -> Result<ID2D1Bitmap, String> {
        if img.width == 0 || img.height == 0 {
            return Err("cannot create D2D bitmap from empty image".to_string());
        }
        let pitch = img.stride();
        let required = pitch
            .checked_mul(img.height as usize)
            .ok_or_else(|| "bitmap dimensions overflow".to_string())?;
        if img.bgra.len() < required {
            return Err(format!(
                "BGRA buffer too small: need {required}, got {}",
                img.bgra.len()
            ));
        }

        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };

        unsafe {
            self.rt
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: img.width,
                        height: img.height,
                    },
                    Some(img.bgra.as_ptr() as *const c_void),
                    pitch as u32,
                    &props,
                )
                .map_err(|e| format!("CreateBitmap failed: {e}"))
        }
    }

    /// Updates the reusable solid color brush from a `ColorRgba`.
    #[inline]
    pub fn set_brush_color(&self, color: ColorRgba) {
        let c = color_to_d2d(color);
        unsafe {
            self.brush.SetColor(&c);
        }
    }

    /// Updates the reusable solid color brush from normalized RGBA floats.
    #[inline]
    pub fn set_brush_rgba(&self, r: f32, g: f32, b: f32, a: f32) {
        let c = D2D1_COLOR_F { r, g, b, a };
        unsafe {
            self.brush.SetColor(&c);
        }
    }

    /// Returns a cached `IDWriteTextFormat` for annotation text at `font_size`.
    pub fn annotation_text_format(&mut self, font_size: f32) -> Result<IDWriteTextFormat, String> {
        let clamped = font_size.clamp(8.0, 128.0);
        let key = (clamped * 10.0).round() as u32;
        if let Some((cached_key, ref fmt)) = self.annotation_font_cache {
            if cached_key == key {
                return Ok(fmt.clone());
            }
        }
        let fmt = unsafe {
            self.dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    clamped,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (annotation) failed: {e}"))?
        };
        self.annotation_font_cache = Some((key, fmt.clone()));
        Ok(fmt)
    }

    /// Returns a cached centered bold `IDWriteTextFormat` for step-number badges at `font_size`.
    pub fn step_number_text_format(&mut self, font_size: f32) -> Result<IDWriteTextFormat, String> {
        let clamped = font_size.clamp(8.0, 128.0);
        let key = (clamped * 10.0).round() as u32;
        if let Some((cached_key, ref fmt)) = self.step_number_font_cache {
            if cached_key == key {
                return Ok(fmt.clone());
            }
        }
        let fmt = unsafe {
            let fmt = self
                .dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    clamped,
                    w!("zh-cn"),
                )
                .map_err(|e| format!("CreateTextFormat (step_number) failed: {e}"))?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            fmt
        };
        self.step_number_font_cache = Some((key, fmt.clone()));
        Ok(fmt)
    }

    /// Measures text dimensions `(width_including_trailing_ws, height)` using DirectWrite.
    pub fn measure_text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        max_width: f32,
        max_height: f32,
    ) -> (f32, f32) {
        let wide = to_wide(text);
        unsafe {
            if let Ok(layout) =
                self.dwrite
                    .CreateTextLayout(&wide, format, max_width.max(1.0), max_height.max(1.0))
            {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return (
                        metrics.widthIncludingTrailingWhitespace.max(metrics.width),
                        metrics.height,
                    );
                }
            }
        }
        (0.0, 16.0)
    }
}

/// Converts `ColorRgba` to `D2D1_COLOR_F`.
#[inline]
pub fn color_to_d2d(c: ColorRgba) -> D2D1_COLOR_F {
    let (r, g, b, a) = c.to_d2d_rgba();
    D2D1_COLOR_F { r, g, b, a }
}

/// Converts `RectI` to `D2D_RECT_F`.
#[inline]
pub fn rect_i_to_d2d(r: RectI) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left as f32,
        top: r.top as f32,
        right: r.right as f32,
        bottom: r.bottom as f32,
    }
}

/// Constructs a `D2D_RECT_F` from float edges.
#[inline]
pub fn rect_f(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// Converts `PointF` to `D2D_POINT_2F`.
#[inline]
pub fn point_f_to_d2d(p: PointF) -> D2D_POINT_2F {
    D2D_POINT_2F { x: p.x, y: p.y }
}

/// Encodes a Rust `&str` into UTF-16 code units (without a trailing NUL).
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn thread_local_factories_are_reused() {
        let f1 = get_or_create_d2d_factory().expect("d2d factory #1");
        let f2 = get_or_create_d2d_factory().expect("d2d factory #2");
        assert_eq!(f1.as_raw(), f2.as_raw());

        let dw1 = get_or_create_dwrite_factory().expect("dwrite factory #1");
        let dw2 = get_or_create_dwrite_factory().expect("dwrite factory #2");
        assert_eq!(dw1.as_raw(), dw2.as_raw());
    }
}
