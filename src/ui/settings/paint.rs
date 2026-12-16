//! Direct2D surfaces with native text, animated portraits and GDI fallback.
use super::*;
use crate::types::CapturedImage;
use std::time::Instant;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;

use crate::ui::theme::{
    self, ACCENT, BG, FIELD, GOLD, INK, LINE, LINK, MUTED, ON_PRIMARY, PRESSED, PRIMARY, RIM,
    SELECTED, SELECTED_EDGE, SHADOW, SIDE, SURFACE, TRACK, WARN,
};
use std::cell::RefCell;
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
};
const WHITE: u32 = 0xffffff;

struct Layer {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}
thread_local! {
    static LAYER: RefCell<Option<Layer>> = const { RefCell::new(None) };
    static ART: RefCell<Option<CapturedImage>> = const { RefCell::new(None) };
}

pub(super) fn release_art() {
    ART.with_borrow_mut(|image| *image = None);
}
impl Layer {
    unsafe fn new() -> Option<Self> {
        let factory = crate::render::d2d::get_or_create_d2d_factory().ok()?;
        let target = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            })
            .ok()?;
        let brush = target
            .CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)
            .ok()?;
        Some(Self { target, brush })
    }
    unsafe fn tint(&self, v: u32) {
        self.brush.SetColor(&D2D1_COLOR_F {
            r: (v >> 16) as f32 / 255.,
            g: ((v >> 8) & 255) as f32 / 255.,
            b: (v & 255) as f32 / 255.,
            a: 1.,
        });
    }
    unsafe fn shape(&self, r: RECT, bg: u32, edge: u32, d: i32) {
        self.tint(bg);
        let mut rect = D2D_RECT_F {
            left: r.left as _,
            top: r.top as _,
            right: r.right as _,
            bottom: r.bottom as _,
        };
        if d == 0 {
            self.target.FillRectangle(&rect, &self.brush);
            return;
        }
        rect.left += 0.5;
        rect.top += 0.5;
        rect.right -= 0.5;
        rect.bottom -= 0.5;
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: d as f32 / 2.,
            radiusY: d as f32 / 2.,
        };
        self.target.FillRoundedRectangle(&rr, &self.brush);
        self.tint(edge);
        self.target.DrawRoundedRectangle(&rr, &self.brush, 1., None);
    }
}

// Bind in physical pixels. Finish the background before drawing native glyphs.
unsafe fn paint(hwnd: HWND, dc: HDC, area: RECT, settings: bool, draw: impl Fn(&Canvas)) {
    let client = theme::bounds(hwnd);
    let dpi = GetDpiForWindow(hwnd).max(96);
    let night = if settings {
        state(hwnd) & NIGHT != 0
    } else {
        theme::dark()
    };
    let dpi = if settings {
        // Scale the typography with the client area as well as the monitor.
        let fit = (client.right * 96 / 944).min(client.bottom * 96 / 626);
        (fit.max(80) as u32).min(dpi * 3 / 2)
    } else {
        dpi
    };
    let complete = LAYER.with(|cache| {
        let Ok(mut slot) = cache.try_borrow_mut() else {
            return false;
        };
        if slot.is_none() {
            *slot = Layer::new();
        }
        let Some(layer) = slot.as_ref() else {
            return false;
        };
        if layer.target.BindDC(dc, &area).is_ok() {
            layer.target.BeginDraw();
            draw(&Canvas {
                dc,
                client,
                dpi,
                night,
                layer: Some(layer),
                foreground: false,
            });
            if layer.target.EndDraw(None, None).is_ok() {
                return true;
            }
        }
        *slot = None;
        false
    });
    draw(&Canvas {
        dc,
        client,
        dpi,
        night,
        layer: None,
        foreground: complete,
    });
}
fn color(value: u32, night: bool) -> COLORREF {
    COLORREF(theme::resolve(value, night).swap_bytes() >> 8)
}

pub(super) unsafe fn control(hwnd: HWND, wp: WPARAM, edit: bool) -> isize {
    let dc = HDC(wp.0 as _);
    let night = state(hwnd) & NIGHT != 0;
    let bg = color(if edit { FIELD } else { SURFACE }, night);
    SetTextColor(dc, color(INK, night));
    SetBkColor(dc, bg);
    SetDCBrushColor(dc, bg);
    GetStockObject(DC_BRUSH).0 as isize
}

struct Canvas<'a> {
    dc: HDC,
    client: RECT,
    dpi: u32,
    night: bool,
    layer: Option<&'a Layer>,
    foreground: bool,
}
impl Canvas<'_> {
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        theme::scale(self.client, SIZE, x, y, w, h)
    }
    fn fill(&self, r: RECT, bg: u32) {
        if self.foreground {
            return;
        }
        unsafe {
            if let Some(layer) = self.layer {
                let bg = theme::resolve(bg, self.night);
                return layer.shape(r, bg, bg, 0);
            }
            SetDCBrushColor(self.dc, color(bg, self.night));
            FillRect(self.dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
        }
    }
    fn rounded(&self, r: RECT, bg: u32, edge: u32, radius: i32) {
        unsafe {
            if self.foreground {
                return;
            }
            let d = radius * self.dpi as i32 / 64;
            if let Some(layer) = self.layer {
                return layer.shape(
                    r,
                    theme::resolve(bg, self.night),
                    theme::resolve(edge, self.night),
                    d,
                );
            }
            let brush = SelectObject(self.dc, GetStockObject(DC_BRUSH));
            let pen = SelectObject(self.dc, GetStockObject(DC_PEN));
            SetDCBrushColor(self.dc, color(bg, self.night));
            SetDCPenColor(self.dc, color(edge, self.night));
            let _ = RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d);
            SelectObject(self.dc, brush);
            SelectObject(self.dc, pen);
        }
    }
    fn text(&self, mut rect: RECT, label: &str, size: i32, ink: u32, center: bool) {
        if self.layer.is_some() {
            return;
        }
        unsafe {
            let heading = size >= 20;
            let face = if label == "AureSnap" {
                w!("Georgia")
            } else if heading {
                w!("SimSun")
            } else {
                w!("Microsoft YaHei UI")
            };
            let font = CreateFontW(
                -((size * self.dpi as i32 + 48) / 96),
                0,
                0,
                0,
                if heading { 700 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as _,
                OUT_DEFAULT_PRECIS.0 as _,
                CLIP_DEFAULT_PRECIS.0 as _,
                CLEARTYPE_QUALITY.0 as _,
                0,
                face,
            );
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let _ = SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, color(ink, self.night));
            let mut s: Vec<u16> = label.encode_utf16().collect();
            DrawTextW(
                self.dc,
                &mut s,
                &mut rect,
                DT_VCENTER
                    | DT_SINGLELINE
                    | DT_NOPREFIX
                    | DT_END_ELLIPSIS
                    | if center { DT_CENTER } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }
    fn symbol(&self, mut r: RECT, code: u16, size: i32, ink: u32) {
        if self.layer.is_some() {
            return;
        }
        unsafe {
            let font = CreateFontW(
                -(size * self.dpi as i32 / 96),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as _,
                OUT_DEFAULT_PRECIS.0 as _,
                CLIP_DEFAULT_PRECIS.0 as _,
                CLEARTYPE_QUALITY.0 as _,
                0,
                windows::core::w!("Segoe MDL2 Assets"),
            );
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let _ = SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, color(ink, self.night));
            DrawTextW(
                self.dc,
                &mut [code],
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(self.dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }
    fn label(&self, y: i32, label: &str) {
        self.text(self.rect(155, y - 2, 192, 18), label, 15, INK, false);
    }
    fn note(&self, y: i32, label: &str) {
        self.text(self.rect(154, y, 360, 16), label, 13, MUTED, false);
    }
    fn card(&self, y: i32, h: i32) {
        self.rounded(self.rect(142, y + 1, 374, h), SHADOW, SHADOW, 16);
        self.rounded(self.rect(142, y, 374, h), SURFACE, LINE, 16);
    }
    fn edit(&self, x: i32, y: i32, w: i32) {
        self.rounded(self.rect(x - 4, y - 3, w + 8, 20), FIELD, LINE, 7);
    }
    fn rows(&self, items: &[(i32, &str)]) {
        for &(y, label) in items {
            self.label(y, label);
            self.edit(363, y, 133);
        }
    }
    // The two full-width headers are stacked above two side-by-side pine trees.
    // Keep the bitmap on the native pass so D2D never covers it on EndDraw.
    fn landscape(&self, r: RECT, sidebar: bool) {
        if self.layer.is_some() {
            return;
        }
        ART.with_borrow_mut(|slot| {
            let image = slot.get_or_insert_with(|| {
                CapturedImage::decode_png(include_bytes!("../../../assets/settings-landscapes.png"))
                    .expect("embedded settings artwork")
            });
            let w = image.width as i32;
            let h = image.height as i32;
            let (x, y, sw, sh) = if sidebar {
                (i32::from(self.night) * w / 2, h / 2, w / 2, h / 2)
            } else {
                // Compact pages use a lower strip of the mountains instead of
                // squeezing the whole banner into half the height.
                let height = (w * (r.bottom - r.top) / (r.right - r.left).max(1)).clamp(1, h / 4);
                let top = i32::from(self.night) * h / 4 + (h / 4 - height) * 2 / 3;
                (0, top, w, height)
            };
            // Point at the first top-down scanline of this strip, preserving its stride.
            let pixels = &image.bgra[(y * w * 4) as usize..];
            stretch(self.dc, r, pixels, w, x, sw, sh);
        });
    }
    fn rule(&self, y: i32, ornament: bool) {
        let mut line = self.rect(139, y, 384, 1);
        line.bottom = line.top + (self.dpi as i32 / 96).max(1);
        if ornament {
            let mid = (line.left + line.right) / 2;
            let gap = self.rect(0, 0, 5, 0).right;
            self.fill(
                RECT {
                    right: mid - gap,
                    ..line
                },
                RIM,
            );
            self.fill(
                RECT {
                    left: mid + gap,
                    ..line
                },
                RIM,
            );
            self.text(self.rect(324, y - 6, 14, 12), "◇", 14, RIM, true);
        } else {
            self.fill(line, RIM);
        }
    }
}

fn square(r: RECT) -> RECT {
    let side = (r.right - r.left).min(r.bottom - r.top);
    let left = (r.right + r.left - side) / 2;
    let top = (r.bottom + r.top - side) / 2;
    RECT {
        left,
        top,
        right: left + side,
        bottom: top + side,
    }
}

// Both artworks are top-down 32-bit DIBs. The source may be a strip of a wider bitmap.
pub(in crate::ui) fn stretch(
    dc: HDC,
    r: RECT,
    pixels: &[u8],
    stride: i32,
    x: i32,
    width: i32,
    height: i32,
) {
    assert!(pixels.len() >= stride as usize * height as usize * 4);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: stride,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let saved = SaveDC(dc);
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        StretchDIBits(
            dc,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            x,
            0,
            width,
            height,
            Some(pixels.as_ptr().cast()),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        let _ = RestoreDC(dc, saved);
    }
}

pub(super) const PORTRAIT_TIMER: usize = 302;
const FRAME_MS: u32 = 40;

pub(super) struct Portrait {
    strip: CapturedImage,
    pixels: Vec<u8>,
    started: Option<Instant>,
}

impl Portrait {
    pub(super) fn new() -> Self {
        let strip =
            CapturedImage::decode_png(include_bytes!("../../../assets/settings-portrait.png"))
                .expect("embedded settings portrait");
        let pixels = vec![0; strip.width as usize * strip.width as usize * 4];
        Self {
            strip,
            pixels,
            started: None,
        }
    }

    // Consecutive PNG scanlines hold the same row across time, so the
    // PNG Up filter compresses stationary details without a video decoder.
    fn compose(&mut self, elapsed_ms: u128, backdrop: u32) -> &[u8] {
        let side = self.strip.width as usize;
        let frames = self.strip.height as usize / side;
        let index = (elapsed_ms / u128::from(FRAME_MS) % frames as u128) as usize;
        let row = side * 4;
        let bg = backdrop.to_le_bytes();
        for (src, dst) in self
            .strip
            .bgra
            .chunks_exact(frames * row)
            .zip(self.pixels.chunks_exact_mut(row))
        {
            let line = &src[index * row..][..row];
            dst.copy_from_slice(line);
            for px in dst.as_chunks_mut::<4>().0 {
                let alpha = u16::from(px[3]);
                if alpha != 255 {
                    for i in 0..3 {
                        px[i] =
                            ((u16::from(px[i]) * alpha + u16::from(bg[i]) * (255 - alpha) + 127)
                                / 255) as u8;
                    }
                }
            }
        }
        &self.pixels
    }
}

pub(super) unsafe fn playback(hwnd: HWND, visible: bool) {
    let mut enabled = windows::Win32::Foundation::BOOL::default();
    let play = visible
        && !IsIconic(hwnd).as_bool()
        && SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            Default::default(),
        )
        .is_ok()
        && enabled.as_bool();
    INITIAL.with_borrow_mut(|windows| {
        if let Some(window) = windows.get_mut(&(hwnd.0 as usize)) {
            let start = &mut window.portrait.started;
            if play && start.is_none() && SetTimer(hwnd, PORTRAIT_TIMER, FRAME_MS, None) != 0 {
                *start = Some(Instant::now());
            } else if !play && start.take().is_some() {
                let _ = KillTimer(hwnd, PORTRAIT_TIMER);
            }
        }
    });
}

unsafe fn portraits(hwnd: HWND, dc: HDC) {
    let flags = state(hwnd);
    let client = theme::bounds(hwnd);
    INITIAL.with_borrow_mut(|windows| {
        let Some(window) = windows.get_mut(&(hwnd.0 as usize)) else {
            return;
        };
        let portrait = &mut window.portrait;
        let elapsed = portrait.started.map_or(0, |t| t.elapsed().as_millis());
        let side = portrait.strip.width as i32;
        let mut draw = |x, y, size, bg| {
            let rect = square(theme::scale(client, SIZE, x, y, size, size));
            let pixels = portrait.compose(elapsed, theme::resolve(bg, flags & NIGHT != 0));
            stretch(dc, rect, pixels, side, 0, side, side);
        };
        draw(9, 10, 55, SIDE);
        if flags & PAGE_MASK == 7 {
            draw(155, 55, 44, SURFACE);
        }
    });
}

// Blit only the two opaque squares. A full WM_PAINT also restores the current frame.
pub(super) unsafe fn tick(hwnd: HWND) {
    let dc = GetDC(hwnd);
    if !dc.is_invalid() {
        portraits(hwnd, dc);
        ReleaseDC(hwnd, dc);
    }
}

pub(super) unsafe fn window(hwnd: HWND) -> isize {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    background(hwnd, dc);
    let _ = EndPaint(hwnd, &ps);
    1
}

unsafe fn background(hwnd: HWND, dc: HDC) {
    paint(hwnd, dc, theme::bounds(hwnd), true, |c| draw_page(hwnd, c));
    portraits(hwnd, dc);
}
fn draw_page(hwnd: HWND, c: &Canvas) {
    let flags = state(hwnd);
    let page = (flags & PAGE_MASK) as usize;
    c.fill(c.client, BG);
    c.fill(c.rect(0, 0, 130, 354), SIDE);
    let heading = if c.night { GOLD } else { INK };
    c.text(c.rect(67, 22, 62, 20), "AureSnap", 20, heading, false);
    c.text(c.rect(68, 42, 60, 14), "设置中心", 15, INK, false);
    c.landscape(c.rect(0, 269, 130, 85), true);

    let header = if page == 0 { 71 } else { 37 };
    c.landscape(c.rect(130, 0, 404, header), false);
    c.rule(header, true);
    let h = if page == 0 { 28 } else { 19 };
    let top = (header - h) / 2;
    if c.layer.is_none() {
        unsafe {
            SetDCBrushColor(c.dc, color(RIM, c.night));
            FillRect(
                c.dc,
                &c.rect(144, top, 1, h),
                HBRUSH(GetStockObject(DC_BRUSH).0),
            );
        }
    }
    c.text(
        c.rect(157, top - 2, 220, h + 4),
        PAGES[page],
        if page == 0 { 36 } else { 25 },
        heading,
        false,
    );
    match page {
        0 => {
            c.fill(c.rect(142, 181, 1, 15), RIM);
            c.text(c.rect(150, 178, 80, 21), "界面主题", 23, heading, false);
            let clearing = INITIAL.with_borrow(|cache| {
                cache.get(&(hwnd.0 as usize)).is_some_and(|initial| {
                    (initial.capture_history && !checked(hwnd, HISTORY))
                        || (initial.restore_pins && !checked(hwnd, RESTORE))
                })
            });
            if clearing {
                c.text(
                    c.rect(235, 179, 285, 19),
                    "保存后将清除已关闭选项的本地记录",
                    13,
                    WARN,
                    false,
                );
            }
        }
        1 => {
            c.card(43, 231);
            c.text(c.rect(155, 51, 326, 18), "全局与选区快捷键", 17, INK, false);
            let hotkeys = INITIAL
                .with(|cache| {
                    cache
                        .borrow()
                        .get(&(hwnd.0 as usize))
                        .map(|v| v.hotkeys.clone())
                })
                .unwrap_or_default();
            for (i, row) in super::super::hotkey_window::HOTKEY_ROWS.iter().enumerate() {
                let x = 155 + ((i / 6) * 177) as i32;
                let y = 75 + ((i % 6) * 26) as i32;
                c.text(c.rect(x, y, 91, 18), row.label, 13, INK, false);
                c.rounded(c.rect(x + 92, y, 68, 18), FIELD, LINE, 6);
                c.text(
                    c.rect(x + 92, y, 68, 18),
                    hotkeys.get(i).map_or("", String::as_str),
                    13,
                    MUTED,
                    true,
                );
            }
            c.note(280, "点击上方按钮打开快捷键录制窗口。");
        }
        2 => {
            c.card(43, 158);
            c.edit(156, 87, 275);
            c.label(115, "图片格式");
            c.label(174, "普通截图延迟");
            c.rows(&[(146, "JPEG 质量（1–100）")]);
            c.card(210, 78);
            c.rows(&[
                (227, "长截图最大帧数（2–200）"),
                (259, "自动滚动间隔（毫秒）"),
            ]);
            c.note(292, "自动保存的文件不会自动清理，请注意隐私和可用空间。");
        }
        3 => {
            c.card(43, 150);
            c.rows(&[
                (61, "画笔颜色（#RRGGBB）"),
                (94, "线宽（1–24）"),
                (127, "字号（10–96）"),
                (160, "马赛克块大小（2–256）"),
            ]);
        }
        4 => {
            c.card(43, 82);
            c.rows(&[(61, "缩放步长（2–50%）"), (94, "透明度步长（2–50%）")]);
            c.note(136, "修改后对新创建的贴图生效。");
        }
        5 | 6 => {
            let vision = page == 5;
            let custom = flags & if vision { AI } else { TRANSLATOR } != 0;
            c.card(43, 73);
            if vision {
                c.label(55, "识别范围");
                c.text(
                    c.rect(350, 53, 150, 17),
                    "主动识别的截图或贴图",
                    13,
                    MUTED,
                    true,
                );
            } else {
                c.label(55, "目标语言");
            }
            c.fill(c.rect(155, 77, 345, 1), LINE);
            c.label(
                89,
                if vision {
                    "识别服务"
                } else {
                    "翻译服务"
                },
            );
            if custom {
                c.card(124, 124);
                c.text(c.rect(155, 128, 185, 20), "OpenAI 兼容服务", 17, INK, false);
                for (y, title) in [(157, "请求地址"), (188, "模型名称"), (219, "API Key")] {
                    c.label(y, title);
                    c.edit(
                        223,
                        y,
                        match y {
                            219 => 183,
                            188 => 195,
                            _ => 273,
                        },
                    );
                }
                c.rounded(c.rect(142, 252, 374, 19), 0xfff2e2, 0xfff2e2, 9);
                c.symbol(c.rect(146, 252, 15, 19), 0xe72e, 14, 0x995218);
                c.text(
                    c.rect(164, 253, 349, 17),
                    "API Key 可留空。密钥由 Windows 当前用户加密保护，请勿分享配置。",
                    13,
                    0x88450e,
                    false,
                );
                c.note(
                    273,
                    if vision {
                        "使用支持图片的模型。主动识别时会将图片发送到指定服务。"
                    } else {
                        "仅翻译时发送文字。自定义接口失败后不会切换到公共服务。"
                    },
                );
                c.note(
                    290,
                    "请求地址示例：https://api.openai.com/v1/chat/completions",
                );
            } else {
                c.card(121, 42);
                if vision {
                    c.rows(&[(130, "本地识别语言")]);
                    c.note(
                        173,
                        "默认 auto 跟随系统语言，也可填写 zh-Hans-CN 或 en-US。",
                    );
                    c.note(
                        192,
                        "识别使用 Windows 本地 OCR。贴图的后台文字定位始终在本机完成。",
                    );
                } else {
                    c.label(130, "内置翻译引擎");
                    c.note(173, "仅在翻译时联网。自动优选会尝试多个内置服务。");
                }
            }
        }
        _ => {
            c.card(43, 126);
            c.text(c.rect(205, 64, 270, 19), "AureSnap", 20, INK, false);
            c.text(
                c.rect(205, 85, 257, 16),
                concat!("Windows  ·  v", env!("CARGO_PKG_VERSION")),
                14,
                MUTED,
                false,
            );
            c.label(113, "截图、标注、贴图与文字识别");
            c.note(139, "MIT License   ·   AureSnap contributors");
        }
    }
    c.rule(316, false);
    if flags & DIRTY != 0 {
        c.rounded(c.rect(231, 332, 4, 3), 0xe58b23, 0xe58b23, 4);
        c.text(
            c.rect(238, 324, 140, 20),
            "有未保存的修改",
            13,
            MUTED,
            false,
        );
    }
}

pub(super) unsafe fn button(hwnd: HWND, lp: LPARAM) -> isize {
    let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
    paint(hwnd, dis.hDC, dis.rcItem, true, |c| {
        draw_button(hwnd, dis, c)
    });
    focus(dis);
    1
}
// Paint the miniature as one native pass so the system preview can clip both
// palettes along a diagonal, including the landscape, text bars and toggles.
fn miniature(c: &Canvas, id: i32) {
    if c.layer.is_some() {
        return;
    }
    let r = c.rect(8, 9, 102, 58);
    let draw = |night| {
        let mini = Canvas {
            night,
            foreground: false,
            ..*c
        };
        mini.fill(r, BG);
        mini.fill(mini.rect(8, 9, 26, 58), SIDE);
        mini.landscape(mini.rect(34, 9, 76, 22), false);
        let muted = if night { 0x435860 } else { 0xcfc6ba };
        for (i, width) in [19, 14, 16, 12].into_iter().enumerate() {
            let selected = i == 0;
            let tint = if selected { PRIMARY } else { muted };
            mini.rounded(
                mini.rect(12, 25 + 8 * i as i32, width, if selected { 4 } else { 3 }),
                tint,
                tint,
                2,
            );
        }
        for y in [35, 47] {
            mini.rounded(mini.rect(37, y, 70, 10), SURFACE, LINE, 3);
            mini.rounded(mini.rect(41, y + 4, 24, 2), muted, muted, 2);
            let bar = mini.rect(94, y + 2, 10, 6);
            mini.rounded(bar, PRIMARY, PRIMARY, 8);
            let padding = ((bar.bottom - bar.top) / 6).max(1);
            let dot = RECT {
                left: bar.right - (bar.bottom - bar.top) + padding,
                top: bar.top + padding,
                right: bar.right - padding,
                bottom: bar.bottom - padding,
            };
            mini.rounded(dot, ON_PRIMARY, ON_PRIMARY, 8);
        }
    };
    unsafe {
        let saved = SaveDC(c.dc);
        let radius = c.rect(0, 0, 5, 0).right;
        let frame = CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        ExtSelectClipRgn(c.dc, frame, RGN_AND);
        let _ = DeleteObject(frame);
        draw(id == DARK);
        if id == SYSTEM {
            let points = [(67, 9), (110, 9), (110, 67), (49, 67)].map(|(x, y)| {
                let pt = c.rect(x, y, 0, 0);
                windows::Win32::Foundation::POINT {
                    x: pt.left,
                    y: pt.top,
                }
            });
            let half = CreatePolygonRgn(&points, WINDING);
            ExtSelectClipRgn(c.dc, half, RGN_AND);
            let _ = DeleteObject(half);
            draw(true);
        }
        let _ = RestoreDC(c.dc, saved);
    }
}

fn appearance(c: &Canvas, r: RECT, id: i32, selected: bool, pressed: bool, label: &str) {
    c.fill(r, BG);
    let edge = if selected || pressed { PRIMARY } else { LINE };
    let paper = if pressed { SELECTED } else { BG };
    c.rounded(r, paper, edge, 8);
    if selected {
        let mut inner = r;
        unsafe {
            let _ = InflateRect(&mut inner, -1, -1);
        }
        c.rounded(inner, paper, edge, 7);
    }
    c.rounded(c.rect(7, 8, 104, 60), LINE, LINE, 6);
    miniature(c, id);
    let x = if id == SYSTEM { 31 } else { 40 };
    let mark = square(c.rect(x, 73, 10, 10));
    if selected {
        c.rounded(mark, PRIMARY, PRIMARY, 18);
        c.symbol(mark, 0xe73e, 11, ON_PRIMARY);
    } else {
        c.rounded(mark, paper, INK, 18);
    }
    c.text(c.rect(x + 15, 69, 68, 18), label, 16, INK, false);
}

fn draw_button(hwnd: HWND, dis: &DRAWITEMSTRUCT, c: &Canvas) {
    let id = dis.CtlID as i32;
    let r = dis.rcItem;
    let flags = state(hwnd);
    let nav = (NAV..NAV + 8).contains(&id);
    let active = id == 1 || (nav && id - NAV == (flags & PAGE_MASK) as i32);
    let segment = matches!(id, LOCAL | VISION | NETWORK | CUSTOM);
    let chosen = match id {
        LOCAL => flags & AI == 0,
        VISION => flags & AI != 0,
        NETWORK => flags & TRANSLATOR == 0,
        CUSTOM => flags & TRANSLATOR != 0,
        _ => false,
    };
    let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
    if matches!(id, LIGHT | DARK | SYSTEM) {
        appearance(c, r, id, checked(hwnd, id), pressed, &text(hwnd, id));
        return;
    }
    let footer = matches!(id, 1 | 2 | RESET);
    let bg = if pressed {
        PRESSED
    } else if id == 1 {
        PRIMARY
    } else if active {
        ACCENT
    } else if nav {
        SIDE
    } else if footer {
        BG
    } else if chosen {
        SELECTED
    } else if segment {
        FIELD
    } else {
        SURFACE
    };
    let ink = if id == 1 && !pressed {
        ON_PRIMARY
    } else if active || pressed {
        WHITE
    } else if nav {
        INK
    } else if chosen {
        LINK
    } else if matches!(id, OCR_CLEAR | TRANS_CLEAR) {
        WARN
    } else if segment {
        MUTED
    } else {
        INK
    };
    c.fill(
        r,
        if nav {
            SIDE
        } else if footer {
            BG
        } else {
            SURFACE
        },
    );
    let edge = if nav || active || pressed || id == RESET {
        bg
    } else if id == 2 {
        INK
    } else if chosen {
        SELECTED_EDGE
    } else {
        LINE
    };
    let toggle = matches!(id, STARTUP | UPDATES | AUTO | HISTORY | RESTORE);
    if !toggle {
        c.rounded(r, bg, edge, if nav || footer { 8 } else { 11 });
    }
    if toggle {
        let on = checked(hwnd, id);
        if id == AUTO {
            c.text(c.rect(0, 0, 310, 16), &text(hwnd, id), 15, INK, false);
        } else {
            c.fill(r, BG);
            c.rounded(r, if pressed { SELECTED } else { SURFACE }, LINE, 8);
            let glyph = match id {
                STARTUP => 0xe7e8,
                UPDATES => 0xe895,
                HISTORY => 0xe81c,
                _ => 0xe718,
            };
            c.symbol(
                c.rect(9, 0, 20, 35),
                glyph,
                23,
                if c.night { PRIMARY } else { INK },
            );
            c.text(c.rect(36, 0, 109, 35), &text(hwnd, id), 16, INK, false);
        }
        let track = if pressed {
            MUTED
        } else if on {
            PRIMARY
        } else {
            TRACK
        };
        let h = (13 * c.client.bottom / 354)
            .min(24 * c.dpi as i32 / 96)
            .min(r.right / 12);
        let right = r.right
            - if id == AUTO {
                2
            } else {
                c.rect(0, 0, 10, 0).right
            };
        let top = (r.bottom - h) / 2;
        let bar = RECT {
            left: right - 2 * h,
            top,
            right,
            bottom: top + h,
        };
        c.rounded(bar, track, track, 18);
        let gap = (h / 7).max(2);
        let x = if on { right - h } else { bar.left };
        c.rounded(
            RECT {
                left: x + gap,
                top: top + gap,
                right: x + h - gap,
                bottom: top + h - gap,
            },
            if on && !pressed { ON_PRIMARY } else { WHITE },
            if on && !pressed { ON_PRIMARY } else { WHITE },
            18,
        );
    } else if nav {
        let i = (id - NAV) as usize;
        let glyph = [
            0xe713, 0xe765, 0xe722, 0xe70f, 0xe718, 0xe8d2, 0xe8c1, 0xe946,
        ][i];
        c.symbol(
            c.rect(8, 0, 18, 23),
            glyph,
            21,
            if active || pressed {
                0xffe2a5
            } else if c.night {
                PRIMARY
            } else {
                INK
            },
        );
        c.text(c.rect(33, 0, 81, 23), PAGES[i], 16, ink, false);
    } else if id == RESET {
        c.symbol(c.rect(1, 0, 15, 21), 0xe7a7, 17, ink);
        c.text(c.rect(20, 0, 69, 21), &text(hwnd, id), 15, ink, false);
    } else if matches!(id, FORMAT | TARGET | DELAY | ENGINE) {
        c.text(c.rect(8, 0, 109, 19), &text(hwnd, id), 14, ink, false);
        c.symbol(
            c.rect(121, 0, 15, 19),
            0xe70d,
            12,
            if pressed { WHITE } else { MUTED },
        );
    } else {
        c.text(r, &text(hwnd, id), if footer { 17 } else { 14 }, ink, true);
    }
}

pub(crate) unsafe fn action(hwnd: HWND, lp: LPARAM, primary: i32) -> isize {
    use windows::Win32::UI::Controls::ODS_DISABLED;
    let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
    let id = dis.CtlID as i32;
    let label = text(hwnd, id);
    let (bg, ink) = if dis.itemState.0 & ODS_DISABLED.0 != 0 {
        (FIELD, MUTED)
    } else if dis.itemState.0 & ODS_SELECTED.0 != 0 {
        (PRESSED, WHITE)
    } else if id == primary {
        (PRIMARY, ON_PRIMARY)
    } else {
        (SURFACE, INK)
    };
    paint(hwnd, dis.hDC, dis.rcItem, false, |c| {
        c.fill(dis.rcItem, BG);
        c.rounded(
            dis.rcItem,
            bg,
            if ink == WHITE || ink == ON_PRIMARY {
                bg
            } else {
                LINE
            },
            10,
        );
        c.text(dis.rcItem, &label, 14, ink, true);
    });
    focus(dis);
    1
}
unsafe fn focus(dis: &DRAWITEMSTRUCT) {
    let r = dis.rcItem;
    if dis.itemState.0 & ODS_FOCUS.0 != 0
        && dis.itemState.0 & windows::Win32::UI::Controls::ODS_NOFOCUSRECT.0 == 0
    {
        let mut focus = r;
        let _ = InflateRect(&mut focus, -4, -4);
        let _ = DrawFocusRect(dis.hDC, &focus);
    }
}

#[cfg(test)]
#[test]
fn portrait_loops_and_blends_with_the_active_panel() {
    let mut portrait = Portrait::new();
    let first = portrait.compose(0, SIDE).to_vec();
    assert_eq!(&first[..3], &SIDE.to_le_bytes()[..3]);
    assert!(portrait.compose(39, SIDE) == first);
    assert!(portrait.compose(40, SIDE) != first);
    assert!(portrait.compose(5280, SIDE) == first);
    let night = theme::resolve(SIDE, true);
    let center = first.len() / 2 + 2 * portrait.strip.width as usize;
    let dark = portrait.compose(0, night);
    assert_eq!(&dark[..3], &night.to_le_bytes()[..3]);
    // The portrait itself is slightly translucent, unlike the fully clear corners.
    for i in center..center + 3 {
        assert!(dark[i].abs_diff(first[i]) <= 3);
    }
}

#[cfg(test)]
#[test]
fn direct2d_paints_native_surface() {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, 80, 50);
        let old = SelectObject(dc, bitmap);
        let layer = Layer::new().unwrap();
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 80,
            bottom: 50,
        };
        layer.target.BindDC(dc, &bounds).unwrap();
        layer.target.BeginDraw();
        layer.shape(bounds, BG, BG, 0);
        layer.shape(
            RECT {
                left: 5,
                top: 5,
                right: 75,
                bottom: 45,
            },
            ACCENT,
            LINE,
            10,
        );
        layer.target.EndDraw(None, None).unwrap();
        assert_eq!(GetPixel(dc, 1, 1), color(BG, false));
        assert_eq!(GetPixel(dc, 40, 25), color(ACCENT, false));
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
}

#[cfg(test)]
#[test]
fn portrait_preview() {
    unsafe {
        let data = template();
        let cfg = AppConfig {
            theme: "light".into(),
            capture_history: true,
            ..Default::default()
        };
        let hwnd = CreateDialogIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            HWND::default(),
            Some(dialog),
            LPARAM(&cfg as *const AppConfig as isize),
        )
        .unwrap();
        // Preview only: no writes to startup settings or the user's configuration.
        set_checked(hwnd, STARTUP, true);
        let client = theme::bounds(hwnd);
        let mut window = RECT::default();
        GetWindowRect(hwnd, &mut window).unwrap();
        let border_w = window.right - window.left - client.right;
        let border_h = window.bottom - window.top - client.bottom;
        let output = std::path::Path::new("target/settings-preview");
        std::fs::create_dir_all(output).unwrap();
        for (id, mode, width, height) in [
            (LIGHT, "light", 1440, 960),
            (DARK, "dark", 1440, 960),
            (SYSTEM, "system", 801, 590),
        ] {
            choose_theme(hwnd, id);
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                width + border_w,
                height + border_h,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE,
            )
            .unwrap();
            let r = theme::bounds(hwnd);
            let (w, h) = (r.right, r.bottom);
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let b = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, b);
            background(hwnd, dc);
            controls(&mut |id, _, _, [x, y, bw, bh], _| {
                let child = GetDlgItem(hwnd, id).unwrap();
                if GetWindowLongW(child, GWL_STYLE) as u32 & WS_VISIBLE.0 == 0 {
                    return;
                }
                let pos = theme::scale(r, SIZE, x.into(), y.into(), bw.into(), bh.into());
                let local = CreateCompatibleDC(dc);
                let bitmap = CreateCompatibleBitmap(dc, pos.right - pos.left, pos.bottom - pos.top);
                let prev = SelectObject(local, bitmap);
                let dis = DRAWITEMSTRUCT {
                    CtlID: id as u32,
                    hDC: local,
                    rcItem: theme::bounds(child),
                    hwndItem: child,
                    ..Default::default()
                };
                button(hwnd, LPARAM(&dis as *const _ as isize));
                BitBlt(
                    dc,
                    pos.left,
                    pos.top,
                    pos.right - pos.left,
                    pos.bottom - pos.top,
                    local,
                    0,
                    0,
                    SRCCOPY,
                )
                .unwrap();
                SelectObject(local, prev);
                let _ = DeleteObject(bitmap);
                let _ = DeleteDC(local);
            });
            let _ = GdiFlush();
            assert_eq!(GetPixel(dc, 2, 2), color(SIDE, state(hwnd) & NIGHT != 0));
            let mut bgra =
                std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            for p in bgra.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
            let img = CapturedImage {
                origin_x: 0,
                origin_y: 0,
                width: w as u32,
                height: h as u32,
                bgra,
            };
            std::fs::write(
                output.join(format!("settings-{mode}.png")),
                img.encode_png().unwrap(),
            )
            .unwrap();
            SelectObject(dc, old);
            let _ = DeleteObject(b);
            let _ = DeleteDC(dc);
        }
        DestroyWindow(hwnd).unwrap();
    }
}
