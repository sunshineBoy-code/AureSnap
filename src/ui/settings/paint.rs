//! Direct2D surfaces with native text, icons and GDI fallback.
use super::*;
use windows::core::PCWSTR;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;

use crate::ui::theme::{
    self, color, ACCENT, BG, FIELD, GOLD, INK, LINE, LINK, MUTED, PRESSED, SELECTED, SELECTED_EDGE,
    SHADOW, SIDE, SURFACE, TRACK, WARN,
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
    static LAYER:RefCell<Option<Layer>>=const{RefCell::new(None)};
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
    unsafe fn tint(&self, value: u32) {
        let v = theme::rgb(value);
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
    let dpi = if settings {
        dpi.min((client.right * 96 / 850).max(80) as u32)
            .min((client.bottom * 96 / 640).max(80) as u32)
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
        layer: None,
        foreground: complete,
    });
}
pub(super) unsafe fn control(wp: WPARAM, edit: bool) -> isize {
    let dc = HDC(wp.0 as _);
    let bg = color(if edit { FIELD } else { SURFACE });
    SetTextColor(dc, color(INK));
    SetBkColor(dc, bg);
    SetDCBrushColor(dc, bg);
    GetStockObject(DC_BRUSH).0 as isize
}

struct Canvas<'a> {
    dc: HDC,
    client: RECT,
    dpi: u32,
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
                return layer.shape(r, bg, bg, 0);
            }
            SetDCBrushColor(self.dc, color(bg));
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
                return layer.shape(r, bg, edge, d);
            }
            let brush = SelectObject(self.dc, GetStockObject(DC_BRUSH));
            let pen = SelectObject(self.dc, GetStockObject(DC_PEN));
            SetDCBrushColor(self.dc, color(bg));
            SetDCPenColor(self.dc, color(edge));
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
            let font = super::super::hotkey_window::create_ui_font(
                self.dpi,
                size,
                if size >= 17 { 600 } else { 400 },
            );
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let _ = SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, color(ink));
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
            SetTextColor(self.dc, color(ink));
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
    fn icon(&self, rect: RECT) {
        if self.layer.is_some() {
            return;
        }
        unsafe {
            let module =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
            let size = (rect.right - rect.left).min(rect.bottom - rect.top);
            if let Ok(i) = LoadImageW(
                module,
                PCWSTR(tray::EMBEDDED_APP_ICON_ID as _),
                IMAGE_ICON,
                size,
                size,
                LR_SHARED,
            ) {
                let _ = DrawIconEx(
                    self.dc,
                    rect.left,
                    rect.top,
                    HICON(i.0),
                    size,
                    size,
                    0,
                    None,
                    DI_NORMAL,
                );
            }
        }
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
}
fn draw_page(hwnd: HWND, c: &Canvas) {
    let flags = state(hwnd);
    let page = (flags & PAGE_MASK) as usize;
    c.fill(c.rect(0, 0, 534, 354), BG);
    c.fill(c.rect(0, 0, 124, 354), SIDE);
    c.icon(c.rect(8, 6, 30, 30));
    c.text(c.rect(41, 9, 80, 16), "AureSnap", 19, GOLD, false);
    c.text(c.rect(41, 24, 80, 12), "设置中心", 13, 0xb6c9c6, false);
    for y in [42, 312] {
        c.fill(c.rect(13, y, 98, 1), 0x394854);
    }
    c.text(
        c.rect(14, 322, 96, 16),
        concat!("版本   ", env!("CARGO_PKG_VERSION")),
        13,
        0xb6c9c6,
        false,
    );
    let subtitle = [
        "管理启动、更新与本地记录",
        "查看和修改全局及选区快捷键",
        "设置保存位置、图片格式和滚动截图参数",
        "设置画笔、文字和马赛克的默认样式",
        "调整每次缩放和改变透明度的幅度",
        "选择本地识别或支持图片输入的 AI 服务",
        "选择目标语言，配置联网翻译或自定义模型",
        "查看应用版本和开源许可",
    ][page];
    c.text(c.rect(143, 5, 365, 19), PAGES[page], 24, INK, false);
    c.text(c.rect(144, 24, 365, 14), subtitle, 13, MUTED, false);
    match page {
        0 => {
            c.card(268, 37);
            c.label(278, "界面主题");
            c.card(43, 83);
            c.fill(c.rect(155, 86, 344, 1), LINE);
            c.card(137, 85);
            c.fill(c.rect(155, 179, 344, 1), LINE);
            c.note(
                230,
                "本地记录按 Windows 用户加密保存。关闭对应开关并保存会清除记录。",
            );
            c.note(248, "托盘菜单可查看、复制、贴出、另存或清空截图历史。");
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
            c.icon(c.rect(155, 55, 44, 44));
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
    c.fill(c.rect(124, 313, 410, 41), SURFACE);
    c.fill(c.rect(124, 313, 410, 1), LINE);
    if flags & DIRTY != 0 {
        c.rounded(c.rect(231, 332, 4, 3), 0xe58b23, 0xe58b23, 4);
        c.text(
            c.rect(238, 324, 164, 20),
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
    let footer = matches!(id, 1 | 2 | RESET);
    let bg = if pressed {
        PRESSED
    } else if active {
        ACCENT
    } else if nav {
        SIDE
    } else if chosen {
        SELECTED
    } else if segment {
        FIELD
    } else {
        SURFACE
    };
    let ink = if active || pressed {
        WHITE
    } else if nav {
        0xe0ebe6
    } else if chosen || id == RESET {
        LINK
    } else if matches!(id, OCR_CLEAR | TRANS_CLEAR) {
        WARN
    } else if segment {
        MUTED
    } else {
        INK
    };
    c.fill(r, if nav { SIDE } else { SURFACE });
    let edge = if nav || active || pressed || id == RESET {
        bg
    } else if chosen {
        SELECTED_EDGE
    } else {
        LINE
    };
    let toggle = matches!(id, STARTUP | UPDATES | AUTO | HISTORY | RESTORE);
    if !toggle {
        c.rounded(r, bg, edge, 11);
    }
    if toggle {
        let on = checked(hwnd, id);
        c.text(c.rect(0, 0, 310, 16), &text(hwnd, id), 15, INK, false);
        let track = if pressed {
            MUTED
        } else if on {
            ACCENT
        } else {
            TRACK
        };
        let h = (12 * c.client.bottom / 354)
            .min(24 * c.dpi as i32 / 96)
            .min(r.right / 24);
        let right = r.right - 2;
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
            WHITE,
            WHITE,
            18,
        );
    } else if nav {
        let i = (id - NAV) as usize;
        let glyph = [
            0xe713, 0xe765, 0xe722, 0xe70f, 0xe718, 0xe8d2, 0xe8c1, 0xe946,
        ][i];
        c.symbol(
            c.rect(6, 0, 18, 24),
            glyph,
            18,
            if active || pressed { GOLD } else { 0x99c7c0 },
        );
        c.text(c.rect(30, 0, 81, 24), PAGES[i], 15, ink, false);
    } else if matches!(id, THEME | FORMAT | TARGET | DELAY | ENGINE) {
        c.text(c.rect(8, 0, 109, 19), &text(hwnd, id), 14, ink, false);
        c.symbol(
            c.rect(121, 0, 15, 19),
            0xe70d,
            12,
            if pressed { WHITE } else { MUTED },
        );
    } else {
        c.text(r, &text(hwnd, id), if footer { 15 } else { 14 }, ink, true);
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
        (ACCENT, WHITE)
    } else {
        (SURFACE, INK)
    };
    paint(hwnd, dis.hDC, dis.rcItem, false, |c| {
        c.fill(dis.rcItem, BG);
        c.rounded(dis.rcItem, bg, if ink == WHITE { bg } else { LINE }, 10);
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
        assert_eq!(GetPixel(dc, 1, 1), color(BG));
        assert_eq!(GetPixel(dc, 40, 25), color(ACCENT));
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
}
