//! GDI painting for the dialog and its owner-drawn navigation buttons.
use super::*;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;

const INK: u32 = 0x1b2536;
const MUTED: u32 = 0x606b7b;
const BG: u32 = 0xf6f7f9;
const SIDE: u32 = 0xe9edf3;
const WHITE: u32 = 0xffffff;
const LINE: u32 = 0xdde2eb;
const BLUE: u32 = 0x087df4;
const FIELD: u32 = 0xf1f3f7;
const WARN: u32 = 0xc42b33;
fn color(rgb: u32) -> COLORREF {
    COLORREF(rgb.swap_bytes() >> 8)
}

pub(super) unsafe fn control(wp: WPARAM, edit: bool) -> isize {
    let dc = HDC(wp.0 as _);
    let bg = color(if edit { FIELD } else { WHITE });
    SetTextColor(dc, color(INK));
    SetBkColor(dc, bg);
    SetDCBrushColor(dc, bg);
    GetStockObject(DC_BRUSH).0 as isize
}

struct Canvas {
    dc: HDC,
    dialog: HWND,
}
impl Canvas {
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        let mut r = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            let _ = MapDialogRect(self.dialog, &mut r);
        }
        r
    }
    fn fill(&self, r: RECT, bg: u32) {
        unsafe {
            SetDCBrushColor(self.dc, color(bg));
            FillRect(self.dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
        }
    }
    fn rounded(&self, r: RECT, bg: u32, edge: u32, radius: i32) {
        unsafe {
            let brush = SelectObject(self.dc, GetStockObject(DC_BRUSH));
            let pen = SelectObject(self.dc, GetStockObject(DC_PEN));
            SetDCBrushColor(self.dc, color(bg));
            SetDCPenColor(self.dc, color(edge));
            let d = self.rect(0, 0, radius, radius).right;
            let _ = RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d);
            SelectObject(self.dc, brush);
            SelectObject(self.dc, pen);
        }
    }
    fn text(&self, mut rect: RECT, label: &str, size: i32, ink: u32, center: bool) {
        unsafe {
            let font = super::super::hotkey_window::create_ui_font(
                GetDpiForWindow(self.dialog),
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
    fn label(&self, y: i32, label: &str) {
        self.text(self.rect(155, y - 2, 192, 18), label, 14, INK, false);
    }
    fn note(&self, y: i32, label: &str) {
        self.text(self.rect(154, y, 360, 16), label, 13, MUTED, false);
    }
    fn card(&self, y: i32, h: i32) {
        self.rounded(self.rect(142, y, 374, h), WHITE, LINE, 16);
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
        unsafe {
            let module =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
            let size = rect.right - rect.left;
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
    let c = Canvas { dc, dialog: hwnd };
    let flags = state(hwnd);
    let page = (flags & PAGE_MASK) as usize;
    c.fill(c.rect(0, 0, 534, 354), BG);
    c.fill(c.rect(0, 0, 124, 354), SIDE);
    c.fill(c.rect(123, 0, 1, 354), LINE);
    c.text(c.rect(12, 11, 103, 28), "设置中心", 19, INK, false);
    c.icon(c.rect(11, 317, 23, 23));
    c.text(c.rect(40, 314, 80, 16), "HG Prism", 17, INK, false);
    c.text(
        c.rect(40, 331, 80, 13),
        concat!("v", env!("CARGO_PKG_VERSION")),
        13,
        MUTED,
        false,
    );
    c.text(c.rect(142, 10, 360, 26), PAGES[page], 23, INK, false);
    match page {
        0 => {
            c.card(43, 83);
            c.fill(c.rect(155, 86, 344, 1), LINE);
            c.note(135, "开机启动和更新设置将在保存后生效。");
        }
        1 => {
            c.card(43, 231);
            c.text(c.rect(155, 51, 326, 18), "全局与选区快捷键", 17, INK, false);
            let cfg = AppConfig::load().unwrap_or_default();
            for (i, row) in super::super::hotkey_window::HOTKEY_ROWS.iter().enumerate() {
                let x = 155 + ((i / 6) * 177) as i32;
                let y = 75 + ((i % 6) * 26) as i32;
                c.text(c.rect(x, y, 91, 18), row.label, 13, INK, false);
                c.rounded(c.rect(x + 92, y, 68, 18), FIELD, LINE, 6);
                c.text(
                    c.rect(x + 92, y, 68, 18),
                    row.field.read_from(&cfg),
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
                c.text(c.rect(155, 128, 335, 20), "OpenAI 兼容服务", 17, INK, false);
                for (y, title) in [(157, "请求地址"), (188, "模型名称"), (219, "API Key")] {
                    c.label(y, title);
                    c.edit(223, y, if y == 219 { 183 } else { 273 });
                }
                c.text(
                    c.rect(153, 253, 363, 17),
                    "API Key 可留空。填写后明文保存在 config.toml，请勿分享该文件。",
                    13,
                    WARN,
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
            c.icon(c.rect(158, 62, 34, 34));
            c.text(c.rect(205, 64, 270, 19), "HG Prism   棱镜", 20, INK, false);
            c.text(
                c.rect(205, 85, 257, 16),
                concat!("Windows  ·  v", env!("CARGO_PKG_VERSION")),
                14,
                MUTED,
                false,
            );
            c.label(113, "截图、标注、贴图与文字识别");
            c.note(139, "MIT License   ·   HG Prism contributors");
        }
    }
    c.fill(c.rect(124, 313, 410, 1), LINE);
    if flags & DIRTY != 0 {
        c.text(
            c.rect(231, 324, 164, 20),
            "有未保存的修改",
            13,
            MUTED,
            false,
        );
    }
    let _ = EndPaint(hwnd, &ps);
    1
}

pub(super) unsafe fn button(hwnd: HWND, lp: LPARAM) -> isize {
    let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
    let id = dis.CtlID as i32;
    let c = Canvas {
        dc: dis.hDC,
        dialog: hwnd,
    };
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
    let bg = if dis.itemState.0 & ODS_SELECTED.0 != 0 {
        0x1664be
    } else if active {
        BLUE
    } else if nav {
        SIDE
    } else if segment && !chosen {
        FIELD
    } else {
        WHITE
    };
    c.fill(r, if nav { SIDE } else { BG });
    c.rounded(
        r,
        bg,
        if active || nav {
            bg
        } else if chosen {
            BLUE
        } else {
            LINE
        },
        9,
    );
    let ink = if active || dis.itemState.0 & ODS_SELECTED.0 != 0 {
        WHITE
    } else if matches!(id, OCR_CLEAR | TRANS_CLEAR) {
        WARN
    } else if segment && !chosen {
        MUTED
    } else {
        INK
    };
    if nav {
        let i = (id - NAV) as usize;
        let glyph = ["⚙", "⌨", "▣", "✎", "◆", "T", "译", "i"][i];
        let accent = [
            0x808ba0, 0x715ee8, 0x1785eb, 0xed9028, 0xe64e65, 0x0aa992, 0x965be2, 0x2998dc,
        ][i];
        let icon = c.rect(6, 5, 14, 14);
        c.rounded(icon, accent, accent, 5);
        c.text(icon, glyph, 14, WHITE, true);
        c.text(c.rect(26, 0, 84, 24), PAGES[i], 15, ink, false);
    } else if matches!(id, FORMAT | TARGET | DELAY | ENGINE) {
        c.text(c.rect(8, 0, 109, 19), &text(hwnd, id), 14, ink, false);
        let chip = c.rect(124, 4, 12, 11);
        c.rounded(chip, BLUE, BLUE, 5);
        c.text(chip, "⌄", 15, WHITE, true);
    } else {
        c.text(r, &text(hwnd, id), 14, ink, true);
    }
    if dis.itemState.0 & ODS_FOCUS.0 != 0 {
        let _ = DrawFocusRect(dis.hDC, &r);
    }
    1
}
