//! Native settings dialog. Coordinates are dialog units so Windows scales the form.
use crate::config::AppConfig;
use crate::platform::tray;
use crate::translate::TARGET_LANGUAGES;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const FORMATS: &[(&str, &str)] = &[("png", "PNG"), ("jpg", "JPEG")];
const DELAYS: &[(&str, &str)] = &[
    ("0", "立即截图"),
    ("3", "3 秒"),
    ("5", "5 秒"),
    ("10", "10 秒"),
];

const AUTO: i32 = 10;
const DIRECTORY: i32 = 11;
const BROWSE: i32 = 12;
const LIGHT: i32 = 53;
const DARK: i32 = 54;
const SYSTEM: i32 = 55;
const THEMES: [(i32, &str, &str); 3] = [
    (LIGHT, "light", "浅色"),
    (DARK, "dark", "深色"),
    (SYSTEM, "system", "跟随系统"),
];
const FORMAT: i32 = 13;
const QUALITY: i32 = 14;
const DELAY: i32 = 15;
const COLOR: i32 = 16;
const STROKE: i32 = 17;
const FONT: i32 = 18;
const MOSAIC: i32 = 19;
const ZOOM: i32 = 20;
const OPACITY: i32 = 21;
const FRAMES: i32 = 22;
const INTERVAL: i32 = 23;
const OCR: i32 = 24;
const ENGINE: i32 = 25;
const TARGET: i32 = 26;
const UPDATES: i32 = 27;
const STARTUP: i32 = 28;
const RESET: i32 = 29;
const HOTKEYS: i32 = 30;

const OCR_URL: i32 = 31;
const OCR_MODEL: i32 = 32;
const OCR_KEY: i32 = 33;
const OCR_SHOW: i32 = 34;
const OCR_CLEAR: i32 = 35;
const TRANS_URL: i32 = 36;
const TRANS_MODEL: i32 = 37;
const TRANS_KEY: i32 = 38;
const TRANS_SHOW: i32 = 39;
const TRANS_CLEAR: i32 = 40;
const LOCAL: i32 = 41;
const VISION: i32 = 42;
const NETWORK: i32 = 43;
const CUSTOM: i32 = 44;
const TEST_OCR: i32 = 45;
const TEST_TRANS: i32 = 46;
const PROVIDER_OCR: i32 = 47;
const PROVIDER_TRANS: i32 = 48;
const MODELS_OCR: i32 = 49;
const MODELS_TRANS: i32 = 50;
const HISTORY: i32 = 51;
const RESTORE: i32 = 52;
const NAV: i32 = 100;
const PAGES: [&str; 8] = [
    "通用",
    "快捷键",
    "截图与保存",
    "标注工具",
    "桌面贴图",
    "文字识别",
    "翻译服务",
    "关于 AureSnap",
];
const EDIT_PAGES: [&[i32]; 8] = [
    &[STARTUP, UPDATES, HISTORY, RESTORE, LIGHT, DARK, SYSTEM],
    &[HOTKEYS],
    &[
        AUTO, DIRECTORY, BROWSE, FORMAT, QUALITY, DELAY, FRAMES, INTERVAL,
    ],
    &[COLOR, STROKE, FONT, MOSAIC],
    &[ZOOM, OPACITY],
    &[
        PROVIDER_OCR,
        MODELS_OCR,
        TEST_OCR,
        LOCAL,
        VISION,
        OCR,
        OCR_URL,
        OCR_MODEL,
        OCR_KEY,
        OCR_SHOW,
        OCR_CLEAR,
    ],
    &[
        PROVIDER_TRANS,
        MODELS_TRANS,
        TEST_TRANS,
        TARGET,
        NETWORK,
        CUSTOM,
        ENGINE,
        TRANS_URL,
        TRANS_MODEL,
        TRANS_KEY,
        TRANS_SHOW,
        TRANS_CLEAR,
    ],
    &[],
];
const PAGE_MASK: isize = 7;
const AI: isize = 8;
const TRANSLATOR: isize = 16;
const DIRTY: isize = 32;
const READY: isize = 64;
const NIGHT: isize = 128;
const BUILTINS: &[(&str, &str)] = &[
    ("auto", "自动优选"),
    ("google", "Google 翻译"),
    ("youdao", "有道翻译"),
    ("mymemory", "MyMemory"),
    ("deepl", "DeepL API"),
];

pub(super) mod paint;

// Standard DLGTEMPLATE and DLGITEMTEMPLATE use WORD strings and DWORD alignment.
pub(super) fn dialog_template(
    title: &str,
    width: u16,
    height: u16,
    controls: impl FnOnce(&mut super::theme::AddControl<'_>),
) -> Vec<u32> {
    let style = WS_POPUP.0
        | WS_CLIPCHILDREN.0
        | WS_THICKFRAME.0
        | WS_MAXIMIZEBOX.0
        | WS_CAPTION.0
        | WS_SYSMENU.0
        | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    let mut words = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        0,
        0,
        0,
        width,
        height,
        0,
        0,
    ];
    words.extend(title.encode_utf16().chain([0]));
    let screen_height = unsafe {
        GetSystemMetrics(SM_CYSCREEN) * 96 / windows::Win32::UI::HiDpi::GetDpiForSystem() as i32
    };
    words.push(if screen_height < 820 { 8 } else { 9 });
    words.extend("Microsoft YaHei UI\0".encode_utf16());
    let mut add = |id: i32, class: u16, flags: i32, rect: [u16; 4], title: &str| {
        if words.len() % 2 != 0 {
            words.push(0);
        }
        words[4] += 1;
        let style = WS_CHILD.0
            | WS_VISIBLE.0
            | flags as u32
            | if id > 0 && class != 0x82 {
                WS_TABSTOP.0
            } else {
                0
            };
        words.extend([style as u16, (style >> 16) as u16, 0, 0]);
        words.extend(rect);
        words.extend([id as u16, 0xffff, class]);
        words.extend(title.encode_utf16());
        words.extend([0, 0]);
    };
    controls(&mut add);
    words
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | (u32::from(*pair.get(1).unwrap_or(&0)) << 16))
        .collect()
}

const SIZE: (u16, u16) = (534, 354);
fn template() -> Vec<u32> {
    dialog_template("AureSnap · 设置中心", SIZE.0, SIZE.1, controls)
}

fn controls(add: &mut super::theme::AddControl<'_>) {
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    for (i, name) in PAGES.iter().enumerate() {
        add(
            NAV + i as i32,
            BUTTON,
            BS_OWNERDRAW,
            [8, 74 + i as u16 * 24, 115, 23],
            name,
        );
    }
    for (id, x, y, label) in [
        (STARTUP, 139, 86, "开机自动启动"),
        (UPDATES, 336, 86, "启动时检查更新"),
        (HISTORY, 139, 129, "记录截图历史"),
        (RESTORE, 336, 129, "下次启动时恢复贴图"),
    ] {
        add(id, BUTTON, BS_OWNERDRAW, [x, y, 187, 35], label);
    }
    for (index, (id, _, label)) in THEMES.iter().enumerate() {
        add(
            *id,
            BUTTON,
            BS_OWNERDRAW,
            [145 + index as u16 * 127, 208, 118, 90],
            label,
        );
    }
    add(
        AUTO,
        BUTTON,
        BS_OWNERDRAW,
        [155, 63, 345, 16],
        "复制或贴出截图时自动保存（含长截图）",
    );
    add(
        HOTKEYS,
        BUTTON,
        BS_OWNERDRAW,
        [155, 243, 122, 21],
        "保存并设置快捷键…",
    );
    add(DIRECTORY, EDIT, ES_AUTOHSCROLL, [156, 87, 275, 14], "");
    add(BROWSE, BUTTON, BS_OWNERDRAW, [441, 84, 59, 20], "浏览…");
    for (id, y) in [(FORMAT, 115), (DELAY, 174), (TARGET, 54), (ENGINE, 128)] {
        add(id, BUTTON, BS_OWNERDRAW, [359, y - 1, 141, 19], "");
    }
    for (id, y) in [
        (QUALITY, 146),
        (FRAMES, 227),
        (INTERVAL, 259),
        (COLOR, 61),
        (STROKE, 94),
        (FONT, 127),
        (MOSAIC, 160),
        (ZOOM, 61),
        (OPACITY, 94),
        (OCR, 130),
    ] {
        add(id, EDIT, ES_AUTOHSCROLL, [363, y, 133, 14], "");
    }
    for (id, x, label) in [
        (LOCAL, 359, "本地识别"),
        (VISION, 430, "自定义"),
        (NETWORK, 359, "内置联网"),
        (CUSTOM, 430, "自定义"),
    ] {
        add(id, BUTTON, BS_OWNERDRAW, [x, 86, 70, 20], label);
    }
    for (url, model, key, show, clear) in [
        (OCR_URL, OCR_MODEL, OCR_KEY, OCR_SHOW, OCR_CLEAR),
        (TRANS_URL, TRANS_MODEL, TRANS_KEY, TRANS_SHOW, TRANS_CLEAR),
    ] {
        add(url, EDIT, ES_AUTOHSCROLL, [223, 157, 273, 14], "");
        add(model, EDIT, ES_AUTOHSCROLL, [223, 188, 195, 14], "");
        add(
            key,
            EDIT,
            ES_AUTOHSCROLL | ES_PASSWORD,
            [223, 219, 183, 14],
            "",
        );
        add(show, BUTTON, BS_OWNERDRAW, [414, 216, 41, 20], "查看");
        add(clear, BUTTON, BS_OWNERDRAW, [459, 216, 41, 20], "清除");
    }
    for id in [PROVIDER_OCR, PROVIDER_TRANS] {
        add(id, BUTTON, BS_OWNERDRAW, [350, 128, 74, 19], "服务商预设");
    }
    for id in [MODELS_OCR, MODELS_TRANS] {
        add(id, BUTTON, BS_OWNERDRAW, [430, 185, 70, 20], "获取模型");
    }
    for id in [TEST_OCR, TEST_TRANS] {
        add(id, BUTTON, BS_OWNERDRAW, [430, 128, 70, 19], "测试连接");
    }
    add(
        RESET,
        BUTTON,
        BS_OWNERDRAW,
        [139, 324, 89, 21],
        "恢复本页默认",
    );
    add(2, BUTTON, BS_OWNERDRAW, [383, 324, 65, 21], "取消");
    add(1, BUTTON, BS_OWNERDRAW, [457, 324, 66, 21], "保存");
}

pub(super) fn set(hwnd: HWND, id: i32, value: impl ToString) {
    unsafe {
        let _ = SetDlgItemTextW(hwnd, id, &HSTRING::from(value.to_string()));
    }
}
pub(super) fn text(hwnd: HWND, id: i32) -> String {
    let len = unsafe {
        GetDlgItem(hwnd, id)
            .map(|h| GetWindowTextLengthW(h))
            .unwrap_or(0)
    };
    let mut buf = vec![0u16; (len as usize).min(32767) + 1];
    let len = unsafe { GetDlgItemTextW(hwnd, id, &mut buf) };
    String::from_utf16_lossy(&buf[..len as usize])
        .trim()
        .to_string()
}
fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe {
        GetDlgItem(hwnd, id).is_ok_and(|button| GetWindowLongPtrW(button, GWLP_USERDATA) != 0)
    }
}
fn set_checked(hwnd: HWND, id: i32, value: bool) {
    unsafe {
        if let Ok(button) = GetDlgItem(hwnd, id) {
            SetWindowLongPtrW(button, GWLP_USERDATA, value as isize);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(button, None, false);
        }
    }
}
fn populate(hwnd: HWND, c: &AppConfig, startup: bool) {
    populate_page(hwnd, c, startup, None);
}

fn populate_page(hwnd: HWND, c: &AppConfig, startup: bool, page: Option<usize>) {
    let include = |id| page.is_none_or(|p| EDIT_PAGES[p].contains(&id));
    let custom = c.translate_engine == "openai"
        || (c.translate_engine == "auto" && !c.translate_api_url.is_empty());
    let mut flags = state(hwnd);
    if include(OCR) {
        flags = (flags & !AI) | if c.ai_ocr { AI } else { 0 };
    }
    if include(ENGINE) {
        flags = (flags & !TRANSLATOR) | if custom { TRANSLATOR } else { 0 };
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags);
    }
    macro_rules! field {
        ($id:expr,$value:expr) => {
            if include($id) {
                set(hwnd, $id, $value);
            }
        };
    }
    field!(OCR_URL, &c.ocr_api_url);
    field!(OCR_MODEL, &c.ocr_model);
    field!(OCR_KEY, &c.ocr_api_key);
    field!(TRANS_URL, &c.translate_api_url);
    field!(TRANS_MODEL, &c.translate_model);
    field!(TRANS_KEY, &c.translate_api_key);
    for (id, value) in [
        (AUTO, c.auto_save),
        (HISTORY, c.capture_history),
        (RESTORE, c.restore_pins),
        (UPDATES, c.auto_check_updates),
        (STARTUP, startup),
    ] {
        if !include(id) {
            continue;
        }
        set_checked(hwnd, id, value);
    }
    field!(DIRECTORY, &c.save_directory);
    field!(QUALITY, c.jpeg_quality);
    field!(COLOR, &c.default_color);
    field!(STROKE, c.default_stroke_width);
    field!(FONT, c.default_font_size);
    field!(MOSAIC, c.mosaic_block_size);
    field!(ZOOM, c.pin_zoom_step * 100.0);
    field!(OPACITY, c.pin_opacity_step * 100.0);
    field!(FRAMES, c.scroll_max_frames);
    field!(INTERVAL, c.scroll_delay_ms);
    field!(OCR, &c.ocr_language);
    let delay = c.capture_delay_secs.to_string();
    let format = if c.default_save_format.eq_ignore_ascii_case("jpeg") {
        "jpg"
    } else {
        &c.default_save_format
    };
    if include(SYSTEM) {
        let id = THEMES
            .iter()
            .find(|(_, key, _)| c.theme.eq_ignore_ascii_case(key))
            .map_or(SYSTEM, |t| t.0);
        choose_theme(hwnd, id);
    }
    for (id, values, current) in [
        (DELAY, DELAYS, delay.as_str()),
        (FORMAT, FORMATS, format),
        (ENGINE, BUILTINS, c.translate_engine.as_str()),
        (TARGET, TARGET_LANGUAGES, c.translate_target_lang.as_str()),
    ] {
        if include(id) {
            let index = values
                .iter()
                .position(|(key, _)| key.eq_ignore_ascii_case(current));
            let index = index.unwrap_or(if id == TARGET { values.len() } else { 0 });
            select(hwnd, id, index, values.get(index).map_or(current, |v| v.1));
        }
    }
}

fn choose_theme(hwnd: HWND, selected: i32) {
    for (id, _, _) in THEMES {
        set_checked(hwnd, id, id == selected);
    }
    preview_theme(hwnd);
}

// Keep previews local to this dialog. The controller applies a saved theme on reload.
fn preview_theme(hwnd: HWND) {
    let night = checked(hwnd, DARK) || (checked(hwnd, SYSTEM) && super::theme::system_dark());
    let flags = state(hwnd);
    let previous = if flags & READY == 0 {
        super::theme::dark()
    } else {
        flags & NIGHT != 0
    };
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (flags & !NIGHT) | if night { NIGHT } else { 0 },
        );
        if night != previous {
            super::theme::apply_mode(hwnd, night);
        }
    }
}

fn select(hwnd: HWND, id: i32, index: usize, label: &str) {
    unsafe {
        if let Ok(button) = GetDlgItem(hwnd, id) {
            SetWindowLongPtrW(button, GWLP_USERDATA, index as isize);
            set(hwnd, id, label);
        }
    }
}

fn selected(hwnd: HWND, id: i32, options: &[(&str, &str)]) -> String {
    let index = unsafe {
        GetDlgItem(hwnd, id)
            .map(|h| GetWindowLongPtrW(h, GWLP_USERDATA))
            .unwrap_or(0)
    };
    options
        .get(index as usize)
        .map(|item| item.0.to_string())
        .unwrap_or_else(|| text(hwnd, id))
}

unsafe fn pick(hwnd: HWND, id: i32) {
    let options = match id {
        FORMAT => FORMATS,
        DELAY => DELAYS,
        ENGINE => BUILTINS,
        _ => TARGET_LANGUAGES,
    };
    let Ok(button) = GetDlgItem(hwnd, id) else {
        return;
    };
    let active = GetWindowLongPtrW(button, GWLP_USERDATA) as usize;
    if let Some(i) = popup(hwnd, id, options.iter().map(|v| v.1), Some(active)) {
        if i != active {
            select(hwnd, id, i, options[i].1);
            dirty(hwnd);
        }
    }
}

pub(super) unsafe fn popup<'a>(
    hwnd: HWND,
    id: i32,
    labels: impl Iterator<Item = &'a str>,
    active: Option<usize>,
) -> Option<usize> {
    let Ok(button) = GetDlgItem(hwnd, id) else {
        return None;
    };
    let mut rect = windows::Win32::Foundation::RECT::default();
    if GetWindowRect(button, &mut rect).is_err() {
        return None;
    }
    let Ok(menu) = CreatePopupMenu() else {
        return None;
    };

    for (i, label) in labels.enumerate() {
        let flags = if active == Some(i) {
            MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, flags, i + 1, &HSTRING::from(label.replace('&', "&&")));
    }
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTALIGN,
        rect.right,
        rect.bottom,
        0,
        hwnd,
        None,
    )
    .0;
    let _ = DestroyMenu(menu);
    (cmd as usize).checked_sub(1)
}

fn invalid(hwnd: HWND, id: i32, message: String) -> String {
    if let Some(page) = EDIT_PAGES.iter().position(|ids| ids.contains(&id)) {
        show_page(hwnd, (state(hwnd) & !PAGE_MASK) | page as isize);
        unsafe {
            if let Ok(control) = GetDlgItem(hwnd, id) {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(control);
                SendDlgItemMessageW(
                    hwnd,
                    id,
                    windows::Win32::UI::Controls::EM_SETSEL,
                    WPARAM(0),
                    LPARAM(-1),
                );
            }
        }
    }
    message
}

fn validate_profile(hwnd: HWND, url_id: i32) -> Result<(), String> {
    let model = text(hwnd, url_id + 1);
    let key = text(hwnd, url_id + 2);
    crate::translate::validate_ai(&text(hwnd, url_id), &model, &key).map_err(|e| {
        let field = if model.is_empty() {
            url_id + 1
        } else if key.chars().any(char::is_control) {
            url_id + 2
        } else {
            url_id
        };
        invalid(hwnd, field, e)
    })
}

fn read_form(hwnd: HWND, mut c: AppConfig) -> Result<AppConfig, String> {
    macro_rules! number {
        ($id:expr, $min:expr, $max:expr, $name:literal) => {
            text(hwnd, $id)
                .parse()
                .ok()
                .filter(|v| ($min..=$max).contains(v))
                .ok_or_else(|| {
                    invalid(
                        hwnd,
                        $id,
                        format!("{}请输入 {} 到 {} 之间的数值", $name, $min, $max),
                    )
                })?
        };
    }
    c.theme = THEMES
        .iter()
        .find(|(id, _, _)| checked(hwnd, *id))
        .map_or("system", |t| t.1)
        .to_owned();
    c.capture_history = checked(hwnd, HISTORY);
    c.restore_pins = checked(hwnd, RESTORE);
    c.auto_save = checked(hwnd, AUTO);
    c.save_directory = text(hwnd, DIRECTORY);
    let dir = std::path::Path::new(&c.save_directory);
    if c.auto_save && !(dir.is_absolute() && dir.is_dir()) {
        return Err(invalid(
            hwnd,
            DIRECTORY,
            "开启自动保存前，请选择可用的文件夹".into(),
        ));
    }
    c.auto_check_updates = checked(hwnd, UPDATES);
    c.default_save_format = selected(hwnd, FORMAT, FORMATS);
    c.capture_delay_secs = selected(hwnd, DELAY, DELAYS).parse().unwrap_or(0);
    c.jpeg_quality = number!(QUALITY, 1u8, 100, "JPEG 质量");
    c.default_color = text(hwnd, COLOR);
    if !c.default_color.is_ascii() || crate::types::ColorRgba::from_hex(&c.default_color).is_none()
    {
        return Err(invalid(
            hwnd,
            COLOR,
            "请使用十六进制颜色，例如 #FF3B30".into(),
        ));
    }
    c.default_stroke_width = number!(STROKE, 1.0f32, 24.0, "线宽");
    c.default_font_size = number!(FONT, 10.0f32, 96.0, "字号");
    c.mosaic_block_size = number!(MOSAIC, 2u32, 256, "马赛克块大小");
    c.pin_zoom_step = number!(ZOOM, 2.0f32, 50.0, "缩放步长") / 100.0;
    c.pin_opacity_step = number!(OPACITY, 2.0f32, 50.0, "透明度步长") / 100.0;
    c.scroll_max_frames = number!(FRAMES, 2usize, 200, "最大帧数");
    c.scroll_delay_ms = number!(INTERVAL, 120u32, 1000, "滚动间隔");
    c.ocr_language = text(hwnd, OCR);
    if c.ocr_language.is_empty() {
        c.ocr_language = "auto".into();
    }
    c.ai_ocr = state(hwnd) & AI != 0;
    c.ocr_api_url = text(hwnd, OCR_URL);
    c.ocr_model = text(hwnd, OCR_MODEL);
    c.ocr_api_key = text(hwnd, OCR_KEY);
    c.translate_api_url = text(hwnd, TRANS_URL);
    c.translate_model = text(hwnd, TRANS_MODEL);
    c.translate_api_key = text(hwnd, TRANS_KEY);
    if c.ai_ocr {
        validate_profile(hwnd, OCR_URL).map_err(|e| format!("文字识别：{e}"))?;
    }
    c.translate_engine = if state(hwnd) & TRANSLATOR != 0 {
        validate_profile(hwnd, TRANS_URL).map_err(|e| format!("翻译服务：{e}"))?;
        "openai".into()
    } else {
        let engine = selected(hwnd, ENGINE, BUILTINS);
        if engine == "auto" && !c.translate_api_url.is_empty() {
            "builtin".into()
        } else {
            engine
        }
    };
    c.translate_target_lang = selected(hwnd, TARGET, TARGET_LANGUAGES);
    Ok(c)
}

fn choose_directory(hwnd: HWND) -> windows::core::Result<()> {
    unsafe {
        let picker: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        picker.SetOptions(picker.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        picker.Show(hwnd)?;
        let path = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let result = SetDlgItemTextW(hwnd, DIRECTORY, path);
        CoTaskMemFree(Some(path.0.cast()));
        result
    }
}

fn warning(hwnd: HWND, message: &str) {
    unsafe {
        MessageBoxW(
            hwnd,
            &HSTRING::from(message),
            w!("AureSnap · 设置"),
            MB_ICONWARNING | MB_OK,
        );
    }
}

fn state(hwnd: HWND) -> isize {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
}

fn visible(id: i32, flags: isize) -> bool {
    match id {
        OCR => flags & AI == 0,
        ENGINE => flags & TRANSLATOR == 0,
        PROVIDER_OCR | MODELS_OCR | TEST_OCR | OCR_URL..=OCR_CLEAR => flags & AI != 0,
        PROVIDER_TRANS | MODELS_TRANS | TEST_TRANS | TRANS_URL..=TRANS_CLEAR => {
            flags & TRANSLATOR != 0
        }
        _ => true,
    }
}

fn show_page(hwnd: HWND, flags: isize) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags | READY);
        let page = (flags & PAGE_MASK) as usize;
        for (i, ids) in EDIT_PAGES.iter().enumerate() {
            for &id in *ids {
                if let Ok(child) = GetDlgItem(hwnd, id) {
                    let show = page == i && visible(id, flags);
                    let _ = ShowWindow(child, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
                    if !show && matches!(id, OCR_KEY | TRANS_KEY) {
                        mask(hwnd, id, true);
                    }
                }
            }
        }
        if let Ok(reset) = GetDlgItem(hwnd, RESET) {
            let _ = ShowWindow(
                reset,
                if matches!(page, 1 | 7) {
                    SW_HIDE
                } else {
                    SW_SHOWNOACTIVATE
                },
            );
        }
        use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE};
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}
fn mask(hwnd: HWND, id: i32, hidden: bool) {
    unsafe {
        SendDlgItemMessageW(
            hwnd,
            id,
            windows::Win32::UI::Controls::EM_SETPASSWORDCHAR,
            WPARAM(if hidden { 0x25cf } else { 0 }),
            LPARAM(0),
        );
        set(hwnd, id + 1, if hidden { "查看" } else { "隐藏" });
        for key in [id, id + 1] {
            if let Ok(child) = GetDlgItem(hwnd, key) {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(child, None, true);
            }
        }
    }
}
// Compare displayed values, including temporarily invalid numeric edits, without
// validating the form or reading the configuration file on each keystroke.
#[derive(PartialEq)]
struct Snapshot {
    mode: isize,
    fields: Vec<String>,
}
impl Snapshot {
    fn read(hwnd: HWND) -> Self {
        let mut fields = Vec::new();
        controls(&mut |id, class, _, _, _| {
            if class == 0x81 || matches!(id, DELAY | ENGINE | TARGET | FORMAT) {
                fields.push(text(hwnd, id));
            } else if matches!(
                id,
                STARTUP | UPDATES | HISTORY | RESTORE | AUTO | LIGHT | DARK | SYSTEM
            ) {
                fields.push(checked(hwnd, id).to_string());
            }
        });
        Self {
            mode: state(hwnd) & (AI | TRANSLATOR),
            fields,
        }
    }
}
struct Initial {
    form: Snapshot,
    hotkeys: Vec<String>,
    capture_history: bool,
    restore_pins: bool,
    portrait: paint::Portrait,
}
thread_local! {
    static INITIAL: std::cell::RefCell<std::collections::HashMap<usize,Initial>> = std::cell::RefCell::default();
}
fn dirty(hwnd: HWND) {
    let flags = state(hwnd);
    if flags & READY == 0 {
        return;
    }
    let current = Snapshot::read(hwnd);
    let changed = INITIAL.with(|cache| {
        cache
            .borrow()
            .get(&(hwnd.0 as usize))
            .is_some_and(|v| v.form != current)
    });
    if changed != (flags & DIRTY != 0) {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags ^ DIRTY);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
        }
    }
}
mod probe;

unsafe fn cancel(hwnd: HWND) {
    if state(hwnd) & DIRTY == 0
        || MessageBoxW(
            hwnd,
            w!("设置尚未保存，确定放弃修改吗？"),
            w!("AureSnap · 设置"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    {
        let _ = EndDialog(hwnd, 2);
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if matches!(msg, WM_SETTINGCHANGE | super::theme::CHANGED) && state(hwnd) & READY != 0 {
        preview_theme(hwnd);
        if msg == WM_SETTINGCHANGE {
            paint::playback(hwnd, IsWindowVisible(hwnd).as_bool());
        }
        return 1;
    }
    if let Some(result) = super::theme::dialog(hwnd, msg, wp, lp, SIZE, controls) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            let cfg = &*(lp.0 as *const AppConfig);
            // Dialog units depend on the system font. Trim excess height to the
            // artwork's 3:2 layout, keeping the native frame and resize limits.
            let client = super::theme::bounds(hwnd);
            let excess = client.bottom - client.right * 2 / 3;
            let mut window = windows::Win32::Foundation::RECT::default();
            if excess > 0 && GetWindowRect(hwnd, &mut window).is_ok() {
                window.top += excess / 2;
                window.bottom -= excess - excess / 2;
                super::theme::fit(hwnd, window);
            }
            populate(hwnd, cfg, tray::is_autostart_enabled());
            let form = Snapshot::read(hwnd);
            let hotkeys = super::hotkey_window::extract_form_values(cfg).to_vec();
            INITIAL.with(|cache| {
                cache.borrow_mut().insert(
                    hwnd.0 as usize,
                    Initial {
                        form,
                        hotkeys,
                        capture_history: cfg.capture_history,
                        restore_pins: cfg.restore_pins,
                        portrait: paint::Portrait::new(),
                    },
                )
            });
            show_page(hwnd, state(hwnd));
        }
        WM_CLOSE => cancel(hwnd),
        WM_SHOWWINDOW | WM_SIZE if state(hwnd) & READY != 0 => {
            let visible = if msg == WM_SHOWWINDOW {
                wp.0 != 0
            } else {
                IsWindowVisible(hwnd).as_bool()
            };
            paint::playback(hwnd, visible);
            return 0;
        }
        WM_TIMER if wp.0 == paint::PORTRAIT_TIMER => paint::tick(hwnd),
        WM_TIMER if wp.0 == probe::TIMER => probe::poll(hwnd),
        WM_DESTROY => {
            let _ = KillTimer(hwnd, paint::PORTRAIT_TIMER);
            INITIAL.with(|cache| cache.borrow_mut().remove(&(hwnd.0 as usize)));
            paint::release_art();
            probe::clear(hwnd);
            return 0;
        }
        WM_PAINT => return paint::window(hwnd),
        WM_ERASEBKGND => return 1,
        WM_DRAWITEM => return paint::button(hwnd, lp),
        WM_CTLCOLORBTN | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            return paint::control(hwnd, wp, msg == WM_CTLCOLOREDIT);
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xffff) as i32;
            match id {
                100..=107 => show_page(hwnd, (state(hwnd) & !PAGE_MASK) | (id - NAV) as isize),
                LOCAL | VISION | NETWORK | CUSTOM => {
                    let bit = if id == LOCAL || id == VISION {
                        AI
                    } else {
                        TRANSLATOR
                    };
                    let flags = if id == LOCAL || id == NETWORK {
                        state(hwnd) & !bit
                    } else {
                        state(hwnd) | bit
                    };
                    show_page(hwnd, flags);
                    dirty(hwnd);
                }
                OCR_SHOW | TRANS_SHOW => {
                    let shown = SendDlgItemMessageW(
                        hwnd,
                        id - 1,
                        windows::Win32::UI::Controls::EM_GETPASSWORDCHAR,
                        WPARAM(0),
                        LPARAM(0),
                    )
                    .0 == 0;
                    mask(hwnd, id - 1, shown);
                }
                OCR_CLEAR | TRANS_CLEAR => {
                    set(hwnd, id - 2, "");
                    mask(hwnd, id - 2, true);
                }
                PROVIDER_OCR | PROVIDER_TRANS => probe::preset(hwnd, id),
                MODELS_OCR | MODELS_TRANS | TEST_OCR | TEST_TRANS => probe::start(hwnd, id),
                RESET => {
                    populate_page(
                        hwnd,
                        &AppConfig::default(),
                        false,
                        Some((state(hwnd) & PAGE_MASK) as usize),
                    );
                    show_page(hwnd, state(hwnd));
                    dirty(hwnd);
                }
                LIGHT | DARK | SYSTEM => {
                    choose_theme(hwnd, id);
                    dirty(hwnd);
                }
                FORMAT | DELAY | ENGINE | TARGET => pick(hwnd, id),
                AUTO | UPDATES | STARTUP | HISTORY | RESTORE => {
                    set_checked(hwnd, id, !checked(hwnd, id));
                    dirty(hwnd);
                    if matches!(id, HISTORY | RESTORE) {
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
                    }
                }
                _ if (wp.0 >> 16) as u32 == EN_CHANGE => dirty(hwnd),
                BROWSE => {
                    if let Err(err) = choose_directory(hwnd) {
                        if err.code() != windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
                            warning(hwnd, &format!("无法选择目录：{err}"));
                        }
                    }
                }
                1 | HOTKEYS => {
                    let result = AppConfig::load().and_then(|cfg| {
                        let was_recording = cfg.capture_history;
                        let next = read_form(hwnd, cfg)?;
                        if was_recording
                            && !next.capture_history
                            && MessageBoxW(
                                hwnd,
                                w!("关闭截图历史将清空已记录的截图，是否继续？"),
                                w!("确认清空历史"),
                                MB_YESNO | MB_DEFBUTTON2,
                            ) != IDYES
                        {
                            return Ok(false);
                        }
                        next.save()?;
                        Ok(true)
                    });
                    if matches!(result, Ok(false)) {
                        return 1;
                    }
                    if let Err(err) = result {
                        warning(hwnd, &err);
                        return 1;
                    }
                    let startup = checked(hwnd, STARTUP);
                    if startup != tray::is_autostart_enabled() {
                        if let Err(err) = tray::set_autostart_enabled(startup) {
                            warning(hwnd, &format!("其他设置已保存，开机启动设置失败：{err}"));
                        }
                    }
                    let _ = EndDialog(hwnd, id as isize);
                }
                2 => cancel(hwnd),
                _ => return 0,
            }
        }
        _ => return 0,
    }
    1
}

pub fn show(owner: HWND) -> bool {
    let cfg = match AppConfig::load() {
        Ok(cfg) => cfg,
        Err(err) => {
            warning(owner, &err);
            return false;
        }
    };
    let data = template();
    let result = unsafe {
        DialogBoxIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            owner,
            Some(dialog),
            LPARAM(&cfg as *const AppConfig as isize),
        )
    };
    if result == -1 || result == 0 {
        warning(owner, "无法打开设置中心");
    }
    if result == HOTKEYS as isize {
        unsafe {
            let _ = PostMessageW(
                owner,
                WM_COMMAND,
                WPARAM(tray::IDM_HOTKEY_SETTINGS as usize),
                LPARAM(0),
            );
        }
    }
    result == 1 || result == HOTKEYS as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "native dialog resource stress"]
    fn stress_settings_dialog() {
        let cfg = AppConfig::default();
        let data = template();
        crate::stress_tests::measure("settings", 200, || unsafe {
            let hwnd = CreateDialogIndirectParamW(
                windows::Win32::Foundation::HINSTANCE::default(),
                data.as_ptr().cast(),
                HWND::default(),
                Some(dialog),
                LPARAM(&cfg as *const AppConfig as isize),
            )
            .unwrap();
            SendMessageW(hwnd, WM_PAINT, WPARAM(0), LPARAM(0));
            DestroyWindow(hwnd).unwrap();
            INITIAL.with(|cache| assert!(!cache.borrow().contains_key(&(hwnd.0 as usize))));
        });
    }

    #[test]
    fn native_dialog_round_trip_and_validation() {
        let cfg = AppConfig {
            capture_delay_secs: 5,
            translate_engine: "youdao".into(),
            translate_target_lang: "ja".into(),
            translate_api_key: "unchanged".into(),
            ..Default::default()
        };
        let data = template();
        let hwnd = unsafe {
            CreateDialogIndirectParamW(
                windows::Win32::Foundation::HINSTANCE::default(),
                data.as_ptr().cast(),
                HWND::default(),
                Some(dialog),
                LPARAM(&cfg as *const AppConfig as isize),
            )
            .unwrap()
        };
        assert_eq!(read_form(hwnd, cfg.clone()).unwrap(), cfg);
        assert!(checked(hwnd, SYSTEM));
        let choose = |id: i32| unsafe {
            SendMessageW(hwnd, WM_COMMAND, WPARAM(id as usize), LPARAM(0));
        };
        let saved_theme = super::super::theme::dark();
        choose(DARK);
        assert_ne!(state(hwnd) & NIGHT, 0);
        assert_ne!(state(hwnd) & DIRTY, 0);
        assert_eq!(read_form(hwnd, cfg.clone()).unwrap().theme, "dark");
        choose(LIGHT);
        assert_eq!(state(hwnd) & NIGHT, 0);
        assert_eq!(read_form(hwnd, cfg.clone()).unwrap().theme, "light");
        choose(SYSTEM);
        assert_eq!(state(hwnd) & NIGHT != 0, super::super::theme::system_dark());
        assert_eq!(super::super::theme::dark(), saved_theme);
        assert_eq!(state(hwnd) & DIRTY, 0);
        unsafe {
            use windows::Win32::Foundation::RECT;
            let mut sizes = Vec::new();
            for (w, h) in [(960, 720), (1440, 1080), (960, 720)] {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE,
                )
                .unwrap();
                let client = super::super::theme::bounds(hwnd);
                let mut r = RECT::default();
                GetWindowRect(GetDlgItem(hwnd, SYSTEM).unwrap(), &mut r).unwrap();
                sizes.push(r.right - r.left);
                assert!((r.right - r.left - client.right * 118 / 534).abs() <= 1);
            }
            assert!(sizes[1] > sizes[0]);
            assert_eq!(sizes[0], sizes[2]);
        }
        let click = |id: i32| unsafe {
            SendMessageW(hwnd, WM_COMMAND, WPARAM(id as usize), LPARAM(0));
        };
        assert_eq!(state(hwnd) & DIRTY, 0);
        for id in [STARTUP, UPDATES, AUTO, HISTORY, RESTORE] {
            let initial = checked(hwnd, id);
            click(id);
            assert_ne!(checked(hwnd, id), initial);
            assert_ne!(state(hwnd) & DIRTY, 0);
            click(id);
            assert_eq!(checked(hwnd, id), initial);
            assert_eq!(state(hwnd) & DIRTY, 0);
        }
        click(NAV + 5);
        assert!(!visible(TEST_OCR, state(hwnd)));
        click(VISION);
        assert!(visible(TEST_OCR, state(hwnd)));
        assert!(visible(MODELS_OCR, state(hwnd)));
        assert!(!visible(MODELS_TRANS, state(hwnd)));
        assert!(unsafe { GetDlgItem(hwnd, PROVIDER_OCR) }.is_ok());
        assert!(read_form(hwnd, cfg.clone()).is_err());
        set(hwnd, OCR_URL, "https://example.org/v1");
        set(hwnd, OCR_KEY, "test-key");
        assert!(read_form(hwnd, cfg.clone()).unwrap().ai_ocr);
        click(OCR_CLEAR);
        assert!(text(hwnd, OCR_KEY).is_empty());
        click(RESET);
        assert_eq!(read_form(hwnd, cfg.clone()).unwrap(), cfg);
        let custom = AppConfig {
            translate_target_lang: "fr".into(),
            ..cfg.clone()
        };
        populate(hwnd, &custom, false);
        assert_eq!(read_form(hwnd, custom.clone()).unwrap(), custom);
        set(hwnd, QUALITY, "101");
        assert!(read_form(hwnd, cfg.clone()).is_err());
        assert_eq!(state(hwnd) & PAGE_MASK, 2);
        set(hwnd, QUALITY, "90");
        set(hwnd, COLOR, "中文");
        assert!(read_form(hwnd, cfg.clone()).is_err());
        assert_eq!(state(hwnd) & PAGE_MASK, 3);
        populate(hwnd, &AppConfig::default(), false);
        assert_eq!(
            read_form(hwnd, AppConfig::default()).unwrap(),
            AppConfig::default()
        );
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
    }
}
