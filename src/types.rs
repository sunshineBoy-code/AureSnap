//! Core shared geometry, color, and captured image types for `jietu`.

use std::io::Cursor;

/// Axis-aligned integer rectangle in half-open coordinates `[left, right) x [top, bottom)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    /// Creates a new rectangle from its edge coordinates.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Creates a new rectangle from origin `(x, y)` and dimensions `(width, height)`.
    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        }
    }

    /// Returns the non-negative width of the rectangle.
    pub fn width(&self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }

    /// Returns the non-negative height of the rectangle.
    pub fn height(&self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }

    /// Returns `true` if the rectangle has zero or negative width or height.
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    /// Returns a copy with `left <= right` and `top <= bottom`.
    pub fn normalized(&self) -> Self {
        Self {
            left: self.left.min(self.right),
            top: self.top.min(self.bottom),
            right: self.left.max(self.right),
            bottom: self.top.max(self.bottom),
        }
    }

    /// Returns `true` if `(x, y)` lies within `[left, right) x [top, bottom)`.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// Returns the intersection of `self` and `other`, or an empty `RectI::default()` if disjoint.
    pub fn intersect(&self, other: &Self) -> Self {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        if right <= left || bottom <= top {
            Self::default()
        } else {
            Self {
                left,
                top,
                right,
                bottom,
            }
        }
    }

    /// Clamps `self` (after normalizing) to lie within `bounds`.
    /// Returns an empty `RectI::default()` if `bounds` is empty.
    pub fn clamp_to(&self, bounds: &Self) -> Self {
        if bounds.is_empty() {
            return Self::default();
        }
        let n = self.normalized();
        Self {
            left: n.left.clamp(bounds.left, bounds.right),
            top: n.top.clamp(bounds.top, bounds.bottom),
            right: n.right.clamp(bounds.left, bounds.right),
            bottom: n.bottom.clamp(bounds.top, bounds.bottom),
        }
    }

    /// Returns the non-negative area in pixels as `i64`.
    pub fn area(&self) -> i64 {
        (self.width() as i64) * (self.height() as i64)
    }
}

/// 2D integer point in screen or image coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointI {
    pub x: i32,
    pub y: i32,
}

impl PointI {
    /// Creates a new integer point.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// 2D floating-point coordinate for vector annotations and Direct2D rendering.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    /// Creates a new floating-point coordinate.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Straight-alpha 8-bit RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    pub const RED: Self = Self::rgb(0xFF, 0x3B, 0x30);
    pub const ORANGE: Self = Self::rgb(0xFF, 0x95, 0x00);
    pub const YELLOW: Self = Self::rgb(0xFF, 0xCC, 0x00);
    pub const GREEN: Self = Self::rgb(0x34, 0xC7, 0x59);
    pub const BLUE: Self = Self::rgb(0x00, 0x7A, 0xFF);
    pub const PURPLE: Self = Self::rgb(0xAF, 0x52, 0xDE);
    pub const WHITE: Self = Self::rgb(0xFF, 0xFF, 0xFF);
    pub const BLACK: Self = Self::rgb(0x00, 0x00, 0x00);
    pub const TRANSPARENT: Self = Self::new(0x00, 0x00, 0x00, 0x00);

    /// Default annotation color palette.
    pub const PALETTE: [Self; 8] = [
        Self::RED,
        Self::ORANGE,
        Self::YELLOW,
        Self::GREEN,
        Self::BLUE,
        Self::PURPLE,
        Self::WHITE,
        Self::BLACK,
    ];

    /// Creates a color from RGBA components.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates an opaque color from RGB components.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Creates a color from Win32/DXGI BGRA byte order.
    pub const fn from_bgra(b: u8, g: u8, r: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses `#RRGGBB` or `#RRGGBBAA` (with or without leading `#`).
    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
        match s.len() {
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self::rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                let a = u8::from_str_radix(&s[6..8], 16).ok()?;
                Some(Self::new(r, g, b, a))
            }
            _ => None,
        }
    }

    /// Formats the RGB channels as an uppercase `#RRGGBB` string.
    pub fn to_hex(&self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Formats the RGB channels as `"R, G, B"`.
    pub fn to_rgb_string(&self) -> String {
        format!("{}, {}, {}", self.r, self.g, self.b)
    }

    /// Converts to normalized `[0.0, 1.0]` RGBA tuple suitable for Direct2D `D2D1_COLOR_F`.
    pub fn to_d2d_rgba(&self) -> (f32, f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        )
    }
}

/// Captured bitmap in top-down 32-bit BGRA pixel format, anchored at virtual desktop coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CapturedImage {
    /// Returns the number of bytes per row (`width * 4`).
    pub fn stride(&self) -> usize {
        (self.width as usize).saturating_mul(4)
    }

    /// Returns the color of the pixel at `(local_x, local_y)`, or `None` if out of bounds.
    pub fn sample_pixel(&self, local_x: i32, local_y: i32) -> Option<ColorRgba> {
        if local_x < 0 || local_y < 0 {
            return None;
        }
        let x = local_x as u32;
        let y = local_y as u32;
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.stride())?
            .checked_add((x as usize).checked_mul(4)?)?;
        if idx + 3 >= self.bgra.len() {
            return None;
        }
        Some(ColorRgba::from_bgra(
            self.bgra[idx],
            self.bgra[idx + 1],
            self.bgra[idx + 2],
            self.bgra[idx + 3],
        ))
    }

    /// Crops a sub-region in image-local coordinates, clamping to the image bounds.
    /// Returns `None` if the resulting crop is empty or the source buffer is malformed.
    pub fn crop(&self, local_rect: RectI) -> Option<CapturedImage> {
        let bounds = RectI::new(0, 0, self.width as i32, self.height as i32);
        let r = local_rect.normalized().intersect(&bounds);
        if r.is_empty() {
            return None;
        }
        let expected_len = self.stride().checked_mul(self.height as usize)?;
        if self.bgra.len() < expected_len {
            return None;
        }

        let new_w = r.width() as u32;
        let new_h = r.height() as u32;
        let new_stride = (new_w as usize) * 4;
        let src_stride = self.stride();
        let mut bgra = vec![0u8; new_stride * (new_h as usize)];

        for row in 0..(new_h as usize) {
            let src_y = (r.top as usize) + row;
            let src_start = src_y * src_stride + (r.left as usize) * 4;
            let dst_start = row * new_stride;
            bgra[dst_start..dst_start + new_stride]
                .copy_from_slice(&self.bgra[src_start..src_start + new_stride]);
        }

        Some(CapturedImage {
            origin_x: self.origin_x.saturating_add(r.left),
            origin_y: self.origin_y.saturating_add(r.top),
            width: new_w,
            height: new_h,
            bgra,
        })
    }

    /// Encodes the image as an 8-bit RGBA PNG byte buffer.
    pub fn encode_png(&self) -> Result<Vec<u8>, String> {
        if self.width == 0 || self.height == 0 {
            return Err("cannot encode empty image to PNG".to_string());
        }
        let expected = self
            .stride()
            .checked_mul(self.height as usize)
            .ok_or_else(|| "image dimensions overflow buffer size".to_string())?;
        if self.bgra.len() != expected {
            return Err(format!(
                "invalid BGRA buffer length: expected {expected}, got {}",
                self.bgra.len()
            ));
        }

        use std::io::Write;
        // Convert one scanline at a time instead of duplicating the whole capture.
        let mut rgba = vec![0; self.stride()];
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("PNG header error: {e}"))?;
            let mut stream = writer.stream_writer().map_err(|e| e.to_string())?;
            for row in self.bgra.chunks_exact(self.stride()) {
                rgba.copy_from_slice(row);
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                stream
                    .write_all(&rgba)
                    .map_err(|e| format!("PNG write error: {e}"))?;
            }
            stream.finish().map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    /// Encodes the image as an RGB JPEG byte buffer with `quality` clamped to `1..=100`.
    pub fn encode_jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        if self.width == 0 || self.height == 0 {
            return Err("cannot encode empty image to JPEG".to_string());
        }
        if self.width > u16::MAX as u32 || self.height > u16::MAX as u32 {
            return Err("image dimensions exceed JPEG maximum (65535)".to_string());
        }
        let expected = self
            .stride()
            .checked_mul(self.height as usize)
            .ok_or_else(|| "image dimensions overflow buffer size".to_string())?;
        if self.bgra.len() != expected {
            return Err(format!(
                "invalid BGRA buffer length: expected {expected}, got {}",
                self.bgra.len()
            ));
        }

        let pixel_count = (self.width as usize) * (self.height as usize);
        let mut rgb = Vec::with_capacity(pixel_count * 3);
        for px in self.bgra.as_chunks::<4>().0 {
            rgb.push(px[2]); // R
            rgb.push(px[1]); // G
            rgb.push(px[0]); // B
        }

        let mut out = Vec::new();
        let encoder = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
        encoder
            .encode(
                &rgb,
                self.width as u16,
                self.height as u16,
                jpeg_encoder::ColorType::Rgb,
            )
            .map_err(|e| format!("JPEG encode error: {e}"))?;
        Ok(out)
    }

    /// Decodes a PNG byte slice into a `CapturedImage` in BGRA format anchored at `(0, 0)`.
    pub fn decode_png(bytes: &[u8]) -> Result<CapturedImage, String> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|e| format!("PNG decode header error: {e}"))?;
        let mut raw = vec![0u8; reader.output_buffer_size()];
        let info = reader
            .next_frame(&mut raw)
            .map_err(|e| format!("PNG decode frame error: {e}"))?;
        raw.truncate(info.buffer_size());
        if info.color_type == png::ColorType::Rgba {
            for px in raw.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            return Ok(Self {
                origin_x: 0,
                origin_y: 0,
                width: info.width,
                height: info.height,
                bgra: raw,
            });
        }
        let pixels = &raw[..];
        let pixel_count = (info.width as usize)
            .checked_mul(info.height as usize)
            .ok_or_else(|| "decoded PNG dimensions overflow".to_string())?;
        let mut bgra = Vec::with_capacity(pixel_count * 4);

        match info.color_type {
            png::ColorType::Rgb => {
                for px in pixels.as_chunks::<3>().0 {
                    bgra.push(px[2]); // B
                    bgra.push(px[1]); // G
                    bgra.push(px[0]); // R
                    bgra.push(255); // A
                }
            }
            png::ColorType::Grayscale => {
                for &y in pixels {
                    bgra.push(y);
                    bgra.push(y);
                    bgra.push(y);
                    bgra.push(255);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for px in pixels.as_chunks::<2>().0 {
                    bgra.push(px[0]);
                    bgra.push(px[0]);
                    bgra.push(px[0]);
                    bgra.push(px[1]);
                }
            }
            other => {
                return Err(format!("unsupported decoded PNG color type: {other:?}"));
            }
        }

        Ok(CapturedImage {
            origin_x: 0,
            origin_y: 0,
            width: info.width,
            height: info.height,
            bgra,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_basic_geometry() {
        let r = RectI::new(10, 20, 110, 70);
        assert_eq!(r.width(), 100);
        assert_eq!(r.height(), 50);
        assert!(!r.is_empty());
        assert_eq!(r.area(), 5000);
        assert!(r.contains(10, 20));
        assert!(r.contains(109, 69));
        assert!(!r.contains(110, 69));
        assert!(!r.contains(109, 70));
        assert!(!r.contains(9, 20));
    }

    #[test]
    fn rect_normalize_intersect_and_clamp() {
        let inverted = RectI::new(50, 80, 10, 20);
        assert!(inverted.is_empty());
        assert_eq!(inverted.width(), 0);
        assert_eq!(inverted.area(), 0);

        let norm = inverted.normalized();
        assert_eq!(norm, RectI::new(10, 20, 50, 80));

        let other = RectI::new(30, 40, 100, 100);
        assert_eq!(norm.intersect(&other), RectI::new(30, 40, 50, 80));

        let disjoint = RectI::new(200, 200, 300, 300);
        assert!(norm.intersect(&disjoint).is_empty());

        let bounds = RectI::new(0, 0, 40, 60);
        assert_eq!(norm.clamp_to(&bounds), RectI::new(10, 20, 40, 60));
        assert_eq!(disjoint.clamp_to(&bounds), RectI::new(40, 60, 40, 60));
        assert!(norm.clamp_to(&RectI::default()).is_empty());
    }

    #[test]
    fn color_conversions_and_palette() {
        let c = ColorRgba::from_bgra(0x30, 0x3B, 0xFF, 0xFF);
        assert_eq!(c, ColorRgba::RED);
        assert_eq!(c.to_hex(), "#FF3B30");
        assert_eq!(c.to_rgb_string(), "255, 59, 48");
        assert_eq!(ColorRgba::from_hex("#FF3B30"), Some(ColorRgba::RED));
        assert_eq!(
            ColorRgba::from_hex("007AFF80"),
            Some(ColorRgba::new(0x00, 0x7A, 0xFF, 0x80))
        );
        assert_eq!(ColorRgba::from_hex("#ZZZZZZ"), None);

        let (r, g, b, a) = ColorRgba::WHITE.to_d2d_rgba();
        assert!((r - 1.0).abs() < 1e-6);
        assert!((g - 1.0).abs() < 1e-6);
        assert!((b - 1.0).abs() < 1e-6);
        assert!((a - 1.0).abs() < 1e-6);
        assert_eq!(ColorRgba::PALETTE.len(), 8);
    }

    fn make_test_image() -> CapturedImage {
        // 3x2 image with distinct colors at each pixel
        let pixels = [
            ColorRgba::RED,
            ColorRgba::GREEN,
            ColorRgba::BLUE,
            ColorRgba::YELLOW,
            ColorRgba::WHITE,
            ColorRgba::BLACK,
        ];
        let mut bgra = Vec::with_capacity(pixels.len() * 4);
        for c in pixels {
            bgra.push(c.b);
            bgra.push(c.g);
            bgra.push(c.r);
            bgra.push(c.a);
        }
        CapturedImage {
            origin_x: -100,
            origin_y: 50,
            width: 3,
            height: 2,
            bgra,
        }
    }

    #[test]
    fn captured_image_sample_and_crop() {
        let img = make_test_image();
        assert_eq!(img.stride(), 12);
        assert_eq!(img.sample_pixel(0, 0), Some(ColorRgba::RED));
        assert_eq!(img.sample_pixel(2, 0), Some(ColorRgba::BLUE));
        assert_eq!(img.sample_pixel(1, 1), Some(ColorRgba::WHITE));
        assert_eq!(img.sample_pixel(-1, 0), None);
        assert_eq!(img.sample_pixel(3, 0), None);
        assert_eq!(img.sample_pixel(0, 2), None);

        let cropped = img.crop(RectI::new(1, 0, 3, 2)).expect("valid crop");
        assert_eq!(cropped.origin_x, -99);
        assert_eq!(cropped.origin_y, 50);
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(cropped.sample_pixel(0, 0), Some(ColorRgba::GREEN));
        assert_eq!(cropped.sample_pixel(1, 0), Some(ColorRgba::BLUE));
        assert_eq!(cropped.sample_pixel(0, 1), Some(ColorRgba::WHITE));
        assert_eq!(cropped.sample_pixel(1, 1), Some(ColorRgba::BLACK));

        assert!(img.crop(RectI::new(10, 10, 20, 20)).is_none());
    }

    #[test]
    fn long_png_roundtrip_preserves_alpha_and_row_order() {
        let mut image = make_test_image();
        image.width = 113;
        image.height = 17001;
        image.bgra = (0..image.width * image.height * 4)
            .map(|i| i.wrapping_mul(71) as u8)
            .collect();
        let restored = CapturedImage::decode_png(&image.encode_png().unwrap()).unwrap();
        assert_eq!(restored.bgra, image.bgra);
    }

    #[test]
    fn captured_image_png_roundtrip_and_jpeg_encode() {
        let img = make_test_image();
        let png_bytes = img.encode_png().expect("png encode");
        assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");

        let decoded = CapturedImage::decode_png(&png_bytes).expect("png decode");
        assert_eq!(decoded.width, img.width);
        assert_eq!(decoded.height, img.height);
        assert_eq!(decoded.bgra, img.bgra);

        let jpg_bytes = img.encode_jpeg(92).expect("jpeg encode");
        // JPEG SOI marker: FF D8
        assert!(jpg_bytes.len() > 2);
        assert_eq!(&jpg_bytes[0..2], &[0xFF, 0xD8]);
    }
}
