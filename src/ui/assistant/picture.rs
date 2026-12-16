//! Selection-only image preview. Only flattened results can leave this dialog.
use super::{dialog_template, enable, set, AppConfig, Arc, CapturedImage, RefCell, COPY, STATUS};
use crate::{
    annotation::raster::picture::{redact, translated},
    platform::{clipboard, tray},
    translate::{
        self,
        ai::picture::{analyze, Analysis, Operation},
        TARGET_LANGUAGES,
    },
    types::RectI,
    ui::{settings, theme},
};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{BeginPaint, DrawFocusRect, EndPaint, InvalidateRect, PAINTSTRUCT},
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
};

const SIZE: (u16, u16) = (490, 323);
const METHOD: i32 = 21;
const LANGUAGE: i32 = 22;
const SAVE: i32 = 23;
const COMPARE: i32 = 24;
const UNDO: i32 = 25;
const TIMER: usize = 308;

enum Product {
    Masks(Vec<RectI>),
    Translation(CapturedImage, usize),
}

struct Editor {
    source: Arc<CapturedImage>,
    cfg: AppConfig,
    job: Operation,
    vision: bool,
    pending: Option<Receiver<Result<Product, String>>>,
    result: Option<Arc<CapturedImage>>,
    masks: Vec<RectI>,
    original: bool,
    drag: Option<RectI>,
}

impl Editor {
    fn new(source: Arc<CapturedImage>, cfg: AppConfig, redaction: bool) -> Self {
        let code = TARGET_LANGUAGES
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&cfg.translate_target_lang))
            .map_or("auto", |entry| entry.0);
        Self {
            source,
            vision: cfg.ai_ocr,
            cfg,
            job: if redaction {
                Operation::Redact
            } else {
                Operation::Translate(code)
            },
            pending: None,
            result: None,
            masks: Vec::new(),
            original: false,
            drag: None,
        }
    }
    fn visible(&self) -> &CapturedImage {
        if self.original {
            &self.source
        } else {
            self.result.as_deref().unwrap_or(&self.source)
        }
    }
    fn export(&self) -> Option<Arc<CapturedImage>> {
        if self.pending.is_some() || self.original || self.drag.is_some() {
            None
        } else {
            self.result.clone()
        }
    }
    fn rebuild_masks(&mut self) {
        self.original = false;
        self.result = if self.masks.is_empty() {
            None
        } else {
            let mut image = (*self.source).clone();
            for r in &self.masks {
                redact(&mut image, *r);
            }
            Some(Arc::new(image))
        };
    }
    fn mask_status(&self) -> String {
        if self.masks.is_empty() {
            "当前没有遮盖区域。可在图中拖动补框，导出前请检查隐私信息。".into()
        } else {
            format!(
                "已遮盖 {} 处。拖动补框，点击色块可移除。请检查漏打后再导出。",
                self.masks.len()
            )
        }
    }
    fn apply(&mut self, product: Product) -> String {
        self.original = false;
        match product {
            Product::Masks(rects) => {
                for r in rects {
                    if !self.masks.contains(&r) {
                        self.masks.push(r);
                    }
                }
                self.rebuild_masks();
                self.mask_status()
            }
            Product::Translation(image, n) => {
                self.result = Some(Arc::new(image));
                format!("已在原图中替换 {n} 个文字区域。请对照原图核对译文和排版。")
            }
        }
    }
    fn input(&self) -> Arc<CapturedImage> {
        // A second privacy pass may only see the already masked pixels.
        if self.job == Operation::Redact {
            if let Some(current) = &self.result {
                return current.clone();
            }
        }
        self.source.clone()
    }
    fn consent(&self) -> Result<Option<String>, String> {
        let cfg = &self.cfg;
        if self.vision {
            if !cfg.ai_ocr {
                return Err(
                    "请返回「模型设置」，在「文字识别」页启用自定义视觉模型并保存。".into(),
                );
            }
            translate::validate_ai(&cfg.ocr_api_url, &cfg.ocr_model, &cfg.ocr_api_key)?;
            let details = if self.masks.is_empty() {
                "原始选区图片"
            } else {
                "已应用现有遮盖的选区图片"
            };
            return Ok(Some(format!(
                "将发送{details}（{} × {} 像素）给视觉模型。尚未遮盖的隐私信息也会一同发送，可能产生费用。\n\n服务地址：{}\n模型：{}\n\n是否继续？",
                self.source.width,self.source.height,cfg.ocr_api_url,cfg.ocr_model
            )));
        }
        if self.job == Operation::Redact {
            return Ok(None);
        }
        let service = match translate::resolve_engine_choice(cfg, None) {
            "openai" => {
                translate::validate_ai(
                    &cfg.translate_api_url,
                    &cfg.translate_model,
                    &cfg.translate_api_key,
                )?;
                format!("{}（{}）", cfg.translate_api_url, cfg.translate_model)
            }
            "auto" => "自动优选（可能依次尝试 Google、有道、MyMemory 和 Lingva）".to_owned(),
            other => other.to_owned(),
        };
        Ok(Some(format!("将在本机识别图片，仅将识别到的文字发送到以下翻译服务，可能包含隐私信息并产生费用。\n\n{service}\n\n是否继续？")))
    }
}

fn controls(add: &mut theme::AddControl<'_>) {
    const BUTTON: u16 = 0x80;
    for (id, rect, label) in [
        (METHOD, [13, 10, 111, 22], "本机 OCR"),
        (LANGUAGE, [130, 10, 112, 22], "目标语言"),
        (1, [383, 10, 94, 22], "开始处理"),
        (COMPARE, [13, 292, 85, 21], "查看原图"),
        (UNDO, [104, 292, 81, 21], "撤销遮盖"),
        (COPY, [225, 292, 81, 21], "复制图片"),
        (SAVE, [312, 292, 81, 21], "另存为…"),
        (2, [399, 292, 78, 21], "关闭"),
    ] {
        add(id, BUTTON, BS_OWNERDRAW, rect, label);
    }
    add(STATUS, 0x82, 0x80, [14, 266, 462, 21], "");
}

fn viewport(client: RECT, image: &CapturedImage) -> RectI {
    let area = theme::scale(client, SIZE, 13, 40, 464, 219);
    let scale = ((area.right - area.left) as f64 / image.width as f64)
        .min((area.bottom - area.top) as f64 / image.height as f64);
    let width = (image.width as f64 * scale).round().max(1.) as i32;
    let height = (image.height as f64 * scale).round().max(1.) as i32;
    RectI::from_xywh(
        (area.left + area.right - width) / 2,
        (area.top + area.bottom - height) / 2,
        width,
        height,
    )
}
fn native(r: RectI) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

unsafe fn paint(hwnd: HWND, cell: &RefCell<Editor>) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let state = cell.borrow();
    let image = state.visible();
    let rect = viewport(theme::bounds(hwnd), image);
    settings::paint::stretch(
        dc,
        native(rect),
        &image.bgra,
        image.width as i32,
        0,
        image.width as i32,
        image.height as i32,
    );
    if let Some(drag) = state.drag {
        let _ = DrawFocusRect(dc, &native(drag.normalized().intersect(&rect)));
    }
    let _ = EndPaint(hwnd, &ps);
}

fn change_mask(state: &mut Editor, view: RectI, selection: RectI) {
    let x = |v: i32| f64::from(v - view.left) * state.source.width as f64 / f64::from(view.width());
    let y =
        |v: i32| f64::from(v - view.top) * state.source.height as f64 / f64::from(view.height());
    let normalized = selection.normalized();
    let r = normalized.intersect(&view);
    if normalized.width().max(normalized.height()) < 4 {
        let (u, v) = (
            x(selection.left).floor() as i32,
            y(selection.top).floor() as i32,
        );
        if let Some(index) = state.masks.iter().rposition(|m| m.contains(u, v)) {
            state.masks.remove(index);
        }
    } else if !r.is_empty() {
        state.masks.push(RectI::new(
            x(r.left).floor() as i32,
            y(r.top).floor() as i32,
            x(r.right).ceil() as i32,
            y(r.bottom).ceil() as i32,
        ));
    }
    state.rebuild_masks();
}

fn target_index(job: Operation) -> usize {
    TARGET_LANGUAGES
        .iter()
        .position(|(id, _)| job == Operation::Translate(id))
        .unwrap_or(0)
}

unsafe fn refresh(hwnd: HWND, cell: &RefCell<Editor>) {
    let (job, vision, waiting, has_result, original) = {
        let state = cell.borrow();
        (
            state.job,
            state.vision,
            state.pending.is_some(),
            state.result.is_some(),
            state.original,
        )
    };
    let mask = job == Operation::Redact;
    for id in [1, METHOD, LANGUAGE] {
        enable(hwnd, id, !waiting);
    }
    for id in [COPY, SAVE, UNDO] {
        enable(hwnd, id, has_result && !waiting && !original);
    }
    enable(hwnd, COMPARE, has_result && !waiting);
    set(
        hwnd,
        METHOD,
        if vision {
            "识别方式 · 视觉模型 ▾"
        } else {
            "识别方式 · 本机 OCR ▾"
        },
    );
    set(
        hwnd,
        LANGUAGE,
        format!("目标 · {} ▾", TARGET_LANGUAGES[target_index(job)].1),
    );
    set(hwnd, 1, if mask { "智能打码" } else { "翻译图片" });
    set(
        hwnd,
        COMPARE,
        if original {
            "查看效果"
        } else {
            "查看原图"
        },
    );
    let _ = InvalidateRect(hwnd, None, false);
}

unsafe fn start(hwnd: HWND, cell: &RefCell<Editor>) -> Result<(), String> {
    if cell.borrow().pending.is_some() {
        return Ok(());
    }
    let prompt = cell.borrow().consent()?;
    if let Some(message) = prompt {
        if MessageBoxW(
            hwnd,
            &HSTRING::from(message),
            w!("确认发送"),
            MB_YESNO | MB_DEFBUTTON2,
        ) != IDYES
        {
            return Ok(());
        }
    }
    let (tx, rx) = mpsc::channel();
    if SetTimer(hwnd, TIMER, 100, None) == 0 {
        return Err("无法启动图片任务".into());
    }
    let (image, cfg, job, vision) = {
        let mut state = cell.borrow_mut();
        state.pending = Some(rx);
        state.original = false;
        (state.input(), state.cfg.clone(), state.job, state.vision)
    };
    refresh(hwnd, cell);
    set(
        hwnd,
        STATUS,
        if vision {
            "正在分析图片…"
        } else if job == Operation::Redact {
            "正在本机识别敏感文字…"
        } else {
            "正在识别并翻译图片文字…"
        },
    );
    std::thread::spawn(move || {
        let result = analyze(&cfg, &image, job, vision).and_then(|analysis| match analysis {
            Analysis::Masks(masks) => Ok(Product::Masks(masks)),
            Analysis::Translations(parts) => {
                translated(&image, &parts).map(|img| Product::Translation(img, parts.len()))
            }
        });
        let _ = tx.send(result);
    });
    Ok(())
}

unsafe fn poll(hwnd: HWND, cell: &RefCell<Editor>) {
    let message = {
        let mut state = cell.borrow_mut();
        let Some(receiver) = &state.pending else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("图片处理已中断".into()),
        };
        state.pending = None;
        match result {
            Ok(product) => state.apply(product),
            Err(e) => format!("处理失败，当前预览未更改。{e}"),
        }
    };
    let _ = KillTimer(hwnd, TIMER);
    refresh(hwnd, cell);
    set(hwnd, STATUS, message);
}

unsafe fn menu(hwnd: HWND, cell: &RefCell<Editor>, id: i32) {
    if id == METHOD {
        let active = usize::from(cell.borrow().vision);
        let Some(index) = settings::popup(
            hwnd,
            METHOD,
            ["本机 OCR", "AI 视觉模型"].into_iter(),
            Some(active),
        ) else {
            return;
        };
        if index == active {
            return;
        }
        if index == 1 && !cell.borrow().cfg.ai_ocr {
            set(
                hwnd,
                STATUS,
                "请关闭预览，点击「模型设置」并在「文字识别」页启用自定义视觉模型。",
            );
            return;
        }
        cell.borrow_mut().vision = index == 1;
    } else {
        let active = target_index(cell.borrow().job);
        let Some(index) = settings::popup(
            hwnd,
            LANGUAGE,
            TARGET_LANGUAGES.iter().map(|l| l.1),
            Some(active),
        ) else {
            return;
        };
        if index == active {
            return;
        }
        cell.borrow_mut().job = Operation::Translate(TARGET_LANGUAGES[index].0);
    }
    {
        let mut state = cell.borrow_mut();
        state.original = false;
        if state.job != Operation::Redact {
            state.result = None;
        }
    }
    refresh(hwnd, cell);
    set(hwnd, STATUS, hint(&cell.borrow()));
}
fn hint(state: &Editor) -> &'static str {
    match (state.job, state.vision) {
        (Operation::Redact, true) => {
            "视觉模型可查找头像、昵称、联系方式和地址。可先拖动遮盖隐私再发送。"
        }
        (Operation::Redact, false) => {
            "仅在本机检查电话、邮箱、账号等文字。拖动补框，点击色块可移除。"
        }
        (Operation::Translate(_), true) => "视觉模型将定位并翻译文字。确认发送后才会上传选区图片。",
        (Operation::Translate(_), false) => {
            "本机识别文字，确认后使用「翻译服务」中的引擎翻译，仅发送文字。"
        }
    }
}

unsafe fn command(hwnd: HWND, cell: &RefCell<Editor>, id: i32) {
    if id == 2 {
        let _ = EndDialog(hwnd, 2);
        return;
    }
    if cell.borrow().pending.is_some() {
        return;
    }
    match id {
        1 => {
            if let Err(e) = start(hwnd, cell) {
                set(hwnd, STATUS, e);
            }
        }
        METHOD | LANGUAGE => menu(hwnd, cell, id),
        COMPARE => {
            let mut state = cell.borrow_mut();
            if state.result.is_none() {
                return;
            }
            state.original = !state.original;
            let msg = if state.original {
                "当前查看原图。返回效果后才能复制或保存。".into()
            } else if state.job == Operation::Redact {
                state.mask_status()
            } else {
                "正在预览译图，请核对译文和排版。".into()
            };
            drop(state);
            refresh(hwnd, cell);
            set(hwnd, STATUS, msg);
        }
        UNDO => {
            let mut state = cell.borrow_mut();
            if state.original || state.masks.pop().is_none() {
                return;
            }
            state.rebuild_masks();
            let message = state.mask_status();
            drop(state);
            refresh(hwnd, cell);
            set(hwnd, STATUS, message);
        }
        COPY | SAVE => {
            let Some(image) = cell.borrow().export() else {
                return;
            };
            if id == COPY {
                set(
                    hwnd,
                    STATUS,
                    if clipboard::copy_image_to_clipboard(&image).is_ok() {
                        "已复制处理后的图片。"
                    } else {
                        "复制失败，请重试。"
                    },
                );
            } else {
                let quality = cell.borrow().cfg.jpeg_quality;
                if tray::save_with_retry(hwnd, &image, "png", quality) {
                    set(hwnd, STATUS, "图片已保存。");
                }
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::dialog(hwnd, msg, wp, lp, SIZE, controls)
        .or_else(|| theme::auxiliary(hwnd, msg, wp, lp))
    {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Editor>;
    if ptr.is_null() {
        return 0;
    }
    let cell = &*ptr;
    match msg {
        WM_INITDIALOG => {
            let mask = cell.borrow().job == Operation::Redact;
            if let Ok(unused) = GetDlgItem(hwnd, if mask { LANGUAGE } else { UNDO }) {
                let _ = ShowWindow(unused, SW_HIDE);
            }
            refresh(hwnd, cell);
            set(hwnd, STATUS, hint(&cell.borrow()));
        }
        WM_PAINT => paint(hwnd, cell),
        WM_TIMER if wp.0 == TIMER => poll(hwnd, cell),
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER);
            return 0;
        }
        WM_CLOSE => command(hwnd, cell, 2),
        WM_COMMAND if wp.0 >> 16 == 0 => command(hwnd, cell, wp.0 as i32),
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP => {
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            let mut state = cell.borrow_mut();
            if state.job != Operation::Redact || state.original || state.pending.is_some() {
                return 0;
            }
            let view = viewport(theme::bounds(hwnd), &state.source);
            if msg == WM_LBUTTONDOWN && view.contains(x, y) {
                state.drag = Some(RectI::new(x, y, x, y));
                drop(state);
                let _ = SetCapture(hwnd);
            } else if let Some(mut drag) = state.drag {
                drag.right = x;
                drag.bottom = y;
                if msg == WM_LBUTTONUP {
                    state.drag = None;
                    change_mask(&mut state, view, drag);
                    let message = state.mask_status();
                    drop(state);
                    let _ = ReleaseCapture();
                    refresh(hwnd, cell);
                    set(hwnd, STATUS, message);
                } else {
                    state.drag = Some(drag);
                    drop(state);
                    let _ = InvalidateRect(hwnd, Some(&native(view)), false);
                }
            }
        }
        WM_CAPTURECHANGED => {
            if cell.borrow_mut().drag.take().is_some() {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        _ => return 0,
    }
    1
}

pub(super) unsafe fn show(
    owner: HWND,
    image: Arc<CapturedImage>,
    redaction: bool,
) -> Result<(), String> {
    let state = RefCell::new(Editor::new(image, AppConfig::load()?, redaction));
    let title = if redaction {
        "AureSnap · 智能打码"
    } else {
        "AureSnap · 图片翻译"
    };
    let data = dialog_template(title, SIZE.0, SIZE.1, controls);
    let result = DialogBoxIndirectParamW(
        windows::Win32::Foundation::HINSTANCE::default(),
        data.as_ptr().cast(),
        owner,
        Some(dialog),
        LPARAM(&state as *const _ as isize),
    );
    if result == -1 {
        return Err("无法打开图片预览".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn editor(mask: bool) -> Editor {
        let source = CapturedImage {
            width: 200,
            height: 100,
            origin_x: -500,
            origin_y: 25,
            bgra: vec![255; 200 * 100 * 4],
        };
        Editor::new(Arc::new(source), AppConfig::default(), mask)
    }

    #[test]
    fn manual_masks_survive_detection_and_hide_original_from_export_and_resubmission() {
        let mut state = editor(true);
        assert!(state.consent().unwrap().is_none());
        let area = RectI::new(110, 20, 510, 220);
        change_mask(&mut state, area, RectI::new(501, 150, 450, 100));
        assert_eq!(state.masks, [RectI::new(170, 40, 196, 65)]);
        let masked = state.export().unwrap();
        assert_ne!(masked, state.source);
        state.original = true;
        assert!(state.export().is_none());
        assert_eq!(state.input(), masked);
        state.apply(Product::Masks(vec![RectI::new(0, 0, 50, 50)]));
        assert_eq!(state.masks.len(), 2);
        change_mask(&mut state, area, RectI::new(111, 21, 111, 21));
        assert_eq!(state.export().unwrap(), masked);
        change_mask(&mut state, area, RectI::new(480, 130, 480, 130));
        assert!(state.export().is_none());
        assert!(editor(false)
            .consent()
            .unwrap()
            .unwrap()
            .contains("仅将识别到的文字"));
    }

    #[test]
    fn native_preview_disables_export_while_pending_or_comparing() {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        let data = dialog_template("预览", SIZE.0, SIZE.1, controls);
        unsafe {
            for mask in [true, false] {
                let cell = RefCell::new(editor(mask));
                let hwnd = CreateDialogIndirectParamW(
                    windows::Win32::Foundation::HINSTANCE::default(),
                    data.as_ptr().cast(),
                    HWND::default(),
                    Some(dialog),
                    LPARAM(&cell as *const _ as isize),
                )
                .unwrap();
                let enabled = |id| IsWindowEnabled(GetDlgItem(hwnd, id).unwrap()).as_bool();
                assert!(!enabled(COPY) && !enabled(SAVE));
                let (tx, rx) = mpsc::channel();
                cell.borrow_mut().pending = Some(rx);
                refresh(hwnd, &cell);
                assert!(!enabled(1) && !enabled(COMPARE));
                let r = RectI::new(4, 10, 180, 42);
                let product = if mask {
                    Product::Masks(vec![r])
                } else {
                    Product::Translation(
                        translated(&cell.borrow().source, &[(r, "文字".into())]).unwrap(),
                        1,
                    )
                };
                tx.send(Ok(product)).unwrap();
                poll(hwnd, &cell);
                assert!(enabled(1) && enabled(COPY) && enabled(SAVE));
                command(hwnd, &cell, COMPARE);
                assert!(!enabled(COPY) && !enabled(SAVE));
                command(hwnd, &cell, COMPARE);
                assert!(enabled(COPY));
                if mask {
                    command(hwnd, &cell, UNDO);
                    assert!(!enabled(COPY));
                }
                DestroyWindow(hwnd).unwrap();
            }
        }
    }
}
