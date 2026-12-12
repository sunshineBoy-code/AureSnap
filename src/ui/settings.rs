//! Native settings dialog. Coordinates are dialog units so Windows scales the form.
use crate::config::AppConfig;
use crate::platform::tray;
use crate::translate::{TARGET_LANGUAGES, TRANSLATE_ENGINES};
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

// Standard DLGTEMPLATE and DLGITEMTEMPLATE use WORD strings and DWORD alignment.
fn template() -> Vec<u32> {
    let style =
        WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    let mut words = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        0,
        0,
        0,
        408,
        300,
        0,
        0,
    ];
    words.extend(
        concat!(
            "HG Prism   ·   设置中心    v",
            env!("CARGO_PKG_VERSION"),
            "\0"
        )
        .encode_utf16(),
    );
    words.push(9);
    words.extend("Microsoft YaHei UI\0".encode_utf16());
    let mut add = |id: i32, class: u16, flags: i32, rect: [u16; 4], title: &str| {
        if words.len() % 2 != 0 {
            words.push(0);
        }
        words[4] += 1;
        let style =
            WS_CHILD.0 | WS_VISIBLE.0 | flags as u32 | if id > 0 { WS_TABSTOP.0 } else { 0 };
        let edge = if class == 0x81 {
            WS_EX_CLIENTEDGE.0 as u16
        } else {
            0
        };
        words.extend([style as u16, (style >> 16) as u16, edge, 0]);
        words.extend(rect);
        words.extend([id as u16, 0xffff, class]);
        words.extend(title.encode_utf16());
        words.extend([0, 0]);
    };
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    const LABEL: u16 = 0x82;
    const COMBO: u16 = 0x85;
    add(-1, BUTTON, BS_GROUPBOX, [10, 6, 388, 73], " 截图与保存 ");
    add(
        AUTO,
        BUTTON,
        BS_AUTOCHECKBOX,
        [20, 19, 192, 14],
        "复制或贴出截图时自动保存（含长截图）",
    );
    add(-1, LABEL, 0, [226, 21, 50, 12], "截图延迟");
    add(DELAY, COMBO, CBS_DROPDOWNLIST, [278, 18, 108, 100], "");
    add(DIRECTORY, EDIT, ES_AUTOHSCROLL, [20, 37, 305, 16], "");
    add(BROWSE, BUTTON, 0, [330, 36, 56, 18], "选择目录…");
    add(-1, LABEL, 0, [20, 60, 48, 12], "保存格式");
    add(FORMAT, COMBO, CBS_DROPDOWNLIST, [72, 57, 91, 80], "");
    add(-1, LABEL, 0, [226, 60, 102, 12], "JPEG 质量（1–100）");
    add(QUALITY, EDIT, ES_AUTOHSCROLL, [330, 57, 56, 16], "");
    add(-1, BUTTON, BS_GROUPBOX, [10, 84, 190, 98], " 标注 ");
    add(
        -1,
        BUTTON,
        BS_GROUPBOX,
        [208, 84, 190, 98],
        " 贴图与滚动截图 ",
    );
    for (id, x, y, label) in [
        (COLOR, 20, 97, "颜色（#RRGGBB）"),
        (STROKE, 20, 117, "线宽（1–24）"),
        (FONT, 20, 137, "字号（10–96）"),
        (MOSAIC, 20, 157, "马赛克块大小"),
        (ZOOM, 218, 97, "缩放步长（%）"),
        (OPACITY, 218, 117, "透明度步长（%）"),
        (FRAMES, 218, 137, "最大帧数（2–200）"),
        (INTERVAL, 218, 157, "滚动间隔（毫秒）"),
    ] {
        add(-1, LABEL, 0, [x, y + 3, 94, 12], label);
        add(id, EDIT, ES_AUTOHSCROLL, [x + 96, y, 72, 16], "");
    }
    add(
        -1,
        BUTTON,
        BS_GROUPBOX,
        [10, 187, 388, 50],
        " 文字识别与翻译 ",
    );
    for (id, x, label) in [
        (OCR, 20, "识别语言（auto 或语言代码）"),
        (ENGINE, 150, "翻译引擎"),
        (TARGET, 280, "目标语言"),
    ] {
        add(-1, LABEL, 0, [x, 199, 128, 12], label);
        if id == OCR {
            add(id, EDIT, ES_AUTOHSCROLL, [x, 214, 116, 16], "");
        } else {
            add(id, COMBO, CBS_DROPDOWNLIST, [x, 214, 106, 120], "");
        }
    }
    add(
        STARTUP,
        BUTTON,
        BS_AUTOCHECKBOX,
        [15, 244, 108, 15],
        "开机自动启动",
    );
    add(
        UPDATES,
        BUTTON,
        BS_AUTOCHECKBOX,
        [148, 244, 140, 15],
        "启动时检查更新",
    );
    add(RESET, BUTTON, 0, [10, 271, 73, 19], "恢复默认");
    add(HOTKEYS, BUTTON, 0, [90, 271, 120, 19], "保存并设置快捷键…");
    add(1, BUTTON, BS_DEFPUSHBUTTON, [262, 271, 65, 19], "保存");
    add(2, BUTTON, 0, [333, 271, 65, 19], "取消");
    words
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | (u32::from(*pair.get(1).unwrap_or(&0)) << 16))
        .collect()
}

fn set(hwnd: HWND, id: i32, value: impl ToString) {
    unsafe {
        let _ = SetDlgItemTextW(hwnd, id, &HSTRING::from(value.to_string()));
    }
}
fn text(hwnd: HWND, id: i32) -> String {
    let mut buf = [0u16; 32768];
    let len = unsafe { GetDlgItemTextW(hwnd, id, &mut buf) };
    String::from_utf16_lossy(&buf[..len as usize])
        .trim()
        .to_string()
}
fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe { SendDlgItemMessageW(hwnd, id, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 }
}
fn populate(hwnd: HWND, c: &AppConfig, startup: bool) {
    for (id, value) in [
        (AUTO, c.auto_save),
        (UPDATES, c.auto_check_updates),
        (STARTUP, startup),
    ] {
        unsafe {
            SendDlgItemMessageW(hwnd, id, BM_SETCHECK, WPARAM(value as usize), LPARAM(0));
        }
    }
    set(hwnd, DIRECTORY, &c.save_directory);
    set(hwnd, QUALITY, c.jpeg_quality);
    set(hwnd, COLOR, &c.default_color);
    set(hwnd, STROKE, c.default_stroke_width);
    set(hwnd, FONT, c.default_font_size);
    set(hwnd, MOSAIC, c.mosaic_block_size);
    set(hwnd, ZOOM, c.pin_zoom_step * 100.0);
    set(hwnd, OPACITY, c.pin_opacity_step * 100.0);
    set(hwnd, FRAMES, c.scroll_max_frames);
    set(hwnd, INTERVAL, c.scroll_delay_ms);
    set(hwnd, OCR, &c.ocr_language);
    let delay = c.capture_delay_secs.to_string();
    let format = if c.default_save_format.eq_ignore_ascii_case("jpeg") {
        "jpg"
    } else {
        &c.default_save_format
    };
    for (id, values, current) in [
        (DELAY, DELAYS, delay.as_str()),
        (FORMAT, FORMATS, format),
        (ENGINE, TRANSLATE_ENGINES, c.translate_engine.as_str()),
        (TARGET, TARGET_LANGUAGES, c.translate_target_lang.as_str()),
    ] {
        unsafe {
            SendDlgItemMessageW(hwnd, id, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for (_, label) in values {
                let wide = HSTRING::from(*label);
                SendDlgItemMessageW(
                    hwnd,
                    id,
                    CB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(wide.as_ptr() as isize),
                );
            }
            let index = if id == TARGET
                && !values
                    .iter()
                    .any(|(code, _)| code.eq_ignore_ascii_case(current))
            {
                // Preserve custom target codes from older or hand-edited configurations.
                let wide = HSTRING::from(current);
                SendDlgItemMessageW(
                    hwnd,
                    id,
                    CB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(wide.as_ptr() as isize),
                );
                values.len()
            } else {
                super::result_window::find_option_index(values, current)
            };
            SendDlgItemMessageW(hwnd, id, CB_SETCURSEL, WPARAM(index), LPARAM(0));
        }
    }
}

fn selected(hwnd: HWND, id: i32, options: &[(&str, &str)]) -> String {
    let index = unsafe { SendDlgItemMessageW(hwnd, id, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
    if id == TARGET && index == options.len() as isize {
        return text(hwnd, id);
    }
    options
        .get(index as usize)
        .unwrap_or(&options[0])
        .0
        .to_string()
}

fn read_form(hwnd: HWND, mut c: AppConfig) -> Result<AppConfig, String> {
    macro_rules! number {
        ($id:expr, $min:expr, $max:expr, $name:literal) => {
            text(hwnd, $id)
                .parse()
                .ok()
                .filter(|v| ($min..=$max).contains(v))
                .ok_or_else(|| format!("{}请输入 {} 到 {} 之间的数值", $name, $min, $max))?
        };
    }
    c.auto_save = checked(hwnd, AUTO);
    c.save_directory = text(hwnd, DIRECTORY);
    let dir = std::path::Path::new(&c.save_directory);
    if c.auto_save && !(dir.is_absolute() && dir.is_dir()) {
        return Err("开启自动保存前，请选择可用的文件夹".into());
    }
    c.auto_check_updates = checked(hwnd, UPDATES);
    c.default_save_format = selected(hwnd, FORMAT, FORMATS);
    c.capture_delay_secs = selected(hwnd, DELAY, DELAYS).parse().unwrap_or(0);
    c.jpeg_quality = number!(QUALITY, 1u8, 100, "JPEG 质量");
    c.default_color = text(hwnd, COLOR);
    if !c.default_color.is_ascii() || crate::types::ColorRgba::from_hex(&c.default_color).is_none()
    {
        return Err("请使用十六进制颜色，例如 #FF3B30".into());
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
    c.translate_engine = selected(hwnd, ENGINE, TRANSLATE_ENGINES);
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
            w!("HG Prism 设置"),
            MB_ICONWARNING | MB_OK,
        );
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            populate(
                hwnd,
                &*(lp.0 as *const AppConfig),
                tray::is_autostart_enabled(),
            );
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xffff) as i32;
            match id {
                RESET => populate(hwnd, &AppConfig::default(), false),
                BROWSE => {
                    if let Err(err) = choose_directory(hwnd) {
                        if err.code() != windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
                            warning(hwnd, &format!("无法选择目录：{err}"));
                        }
                    }
                }
                1 | HOTKEYS => {
                    let result = AppConfig::load()
                        .and_then(|cfg| read_form(hwnd, cfg))
                        .and_then(|cfg| cfg.save());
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
                2 => {
                    let _ = EndDialog(hwnd, 2);
                }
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
        let custom = AppConfig {
            translate_target_lang: "fr".into(),
            ..cfg.clone()
        };
        populate(hwnd, &custom, false);
        assert_eq!(read_form(hwnd, custom.clone()).unwrap(), custom);
        set(hwnd, QUALITY, "101");
        assert!(read_form(hwnd, cfg.clone()).is_err());
        set(hwnd, QUALITY, "90");
        set(hwnd, COLOR, "中文");
        assert!(read_form(hwnd, cfg.clone()).is_err());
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
