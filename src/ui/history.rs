//! Encrypted, bounded local screenshot history.
use super::settings::{dialog_template, set};
use crate::{
    config::{self, AppConfig},
    platform::{clipboard, tray},
    types::CapturedImage,
};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
};
use windows::core::{w, HSTRING};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Gdi::*,
    UI::{Controls::DRAWITEMSTRUCT, WindowsAndMessaging::*},
};

const LIST: i32 = 10;
const PREVIEW: i32 = 11;
const INFO: i32 = 12;
const COPY: i32 = 13;
const PIN: i32 = 14;
const SAVE: i32 = 15;
const DELETE: i32 = 16;
const CLEAR: i32 = 17;
const MAX_ENTRIES: usize = 30;
const MAX_BYTES: u64 = 256 * 1024 * 1024;

fn directory() -> PathBuf {
    config::config_path().with_file_name("history")
}
fn entries(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        if file.file_type()?.is_file()
            && name
                .strip_prefix("HGPrism_")
                .and_then(|s| s.strip_suffix(".hgc"))
                .is_some_and(|v| {
                    v.len() == 19
                        && v.bytes().enumerate().all(|(i, b)| {
                            if i == 8 || i == 15 {
                                b == b'_'
                            } else {
                                b.is_ascii_digit()
                            }
                        })
                })
        {
            paths.push(file.path());
        }
    }
    paths.sort_unstable_by(|a, b| b.cmp(a));
    Ok(paths)
}

pub(crate) fn clear() -> Result<(), String> {
    clear_in(&directory())
}
fn clear_in(dir: &Path) -> Result<(), String> {
    for path in entries(dir).map_err(|e| e.to_string())? {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn store(dir: &Path, img: &CapturedImage) -> Result<(), String> {
    if img.bgra.len() > 128 * 1024 * 1024 {
        return Err("图片超过 128 MiB，已跳过历史记录".into());
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let encrypted = config::secrets::transform(&img.encode_png()?, true)?;
    let stem = tray::default_save_stem();
    // Never reuse a deleted low suffix while newer entries exist in this second.
    let next = entries(dir)
        .map_err(|e| e.to_string())?
        .iter()
        .filter_map(|p| {
            p.file_stem()?
                .to_str()?
                .strip_prefix(&stem)?
                .strip_prefix('_')?
                .parse::<usize>()
                .ok()
        })
        .max()
        .map_or(0, |i| i + 1);
    for index in next..1000 {
        let path = dir.join(format!("{stem}_{index:03}.hgc"));
        if path.try_exists().map_err(|e| e.to_string())? {
            continue;
        }
        match crate::platform::write_atomic(&path, &encrypted, false) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
            Ok(()) => {}
        }
        let mut total = 0;
        for (i, p) in entries(dir)
            .map_err(|e| e.to_string())?
            .into_iter()
            .enumerate()
        {
            total += p.metadata().map_err(|e| e.to_string())?.len();
            if i >= MAX_ENTRIES || total > MAX_BYTES {
                fs::remove_file(p).map_err(|e| e.to_string())?;
            }
        }
        return Ok(());
    }
    Err("写入历史记录失败，请稍后重试".into())
}

pub(crate) fn record(hwnd: HWND, img: &CapturedImage, cfg: &AppConfig) {
    if cfg.capture_history {
        if let Err(err) = store(&directory(), img) {
            tray::show_balloon_tip(hwnd, "历史记录未保存", &err);
        }
    }
}

fn load(path: &Path) -> Result<CapturedImage, String> {
    if path.metadata().map_err(|e| e.to_string())?.len() > MAX_BYTES {
        return Err("记录过大".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let png = config::secrets::transform(&bytes, false).map_err(|_| "无法解密此记录")?;
    CapturedImage::decode_png(&png)
}

struct History {
    dir: PathBuf,
    paths: Vec<PathBuf>,
    selected: usize,
    image: Option<CapturedImage>,
    format: String,
    quality: u8,
    pin: Option<CapturedImage>,
}

unsafe fn select(hwnd: HWND, cell: &RefCell<History>, index: usize) {
    let info = {
        let mut h = cell.borrow_mut();
        h.selected = index;
        h.image = None;
        match h.paths.get(index).map(|p| load(p)) {
            Some(Ok(image)) => {
                let status = format!(
                    "{} × {} 像素   ·   共 {} 张",
                    image.width,
                    image.height,
                    h.paths.len()
                );
                h.image = Some(image);
                status
            }
            Some(Err(e)) => e,
            None => {
                "暂无历史记录。在设置中心 → 通用中开启记录后，复制、保存或贴出截图即可查看。".into()
            }
        }
    };
    set(hwnd, INFO, info);
    if let Ok(child) = GetDlgItem(hwnd, PREVIEW) {
        let _ = InvalidateRect(child, None, true);
    }
    for id in [COPY, SAVE, PIN, DELETE, CLEAR] {
        if let Ok(child) = GetDlgItem(hwnd, id) {
            let enabled = if matches!(id, DELETE | CLEAR) {
                !cell.borrow().paths.is_empty()
            } else {
                cell.borrow().image.is_some()
            };
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(child, enabled);
        }
    }
}
unsafe fn refresh(hwnd: HWND, cell: &RefCell<History>) {
    SendDlgItemMessageW(hwnd, LIST, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
    let paths = match entries(&cell.borrow().dir) {
        Ok(paths) => paths,
        Err(e) => {
            set(hwnd, INFO, e);
            return;
        }
    };
    for p in &paths {
        let name = p.file_stem().unwrap_or_default().to_string_lossy();
        let label = HSTRING::from(format!(
            "{}-{}-{}  {}:{}:{}  #{}",
            &name[8..12],
            &name[12..14],
            &name[14..16],
            &name[17..19],
            &name[19..21],
            &name[21..23],
            &name[24..]
        ));
        SendDlgItemMessageW(
            hwnd,
            LIST,
            LB_ADDSTRING,
            WPARAM(0),
            LPARAM(label.as_ptr() as isize),
        );
    }
    cell.borrow_mut().paths = paths;
    SendDlgItemMessageW(hwnd, LIST, LB_SETCURSEL, WPARAM(0), LPARAM(0));
    select(hwnd, cell, 0);
}

unsafe fn draw(dis: &DRAWITEMSTRUCT, image: Option<&CapturedImage>) {
    let dc = dis.hDC;
    let r = dis.rcItem;
    FillRect(
        dc,
        &r,
        super::theme::brush(dc, super::theme::SURFACE, super::theme::INK),
    );
    if let Some(img) = image {
        let (w, h) = (img.width as i32, img.height as i32);
        let scale = ((r.right - r.left) as f64 / w as f64)
            .min((r.bottom - r.top) as f64 / h as f64)
            .min(1.);
        let (dw, dh) = (
            ((w as f64 * scale) as i32).max(1),
            ((h as f64 * scale) as i32).max(1),
        );
        let info = BITMAPINFO {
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
        SetStretchBltMode(dc, HALFTONE);
        StretchDIBits(
            dc,
            (r.right + r.left - dw) / 2,
            (r.bottom + r.top - dh) / 2,
            dw,
            dh,
            0,
            0,
            w,
            h,
            Some(img.bgra.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = super::theme::dialog(hwnd, msg, wp, lp, SIZE, controls)
        .or_else(|| super::theme::auxiliary(hwnd, msg, wp, lp))
    {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<History>;
    if ptr.is_null() {
        return 0;
    }
    let cell = &*ptr;
    match msg {
        WM_INITDIALOG => refresh(hwnd, cell),
        WM_DRAWITEM if wp.0 == PREVIEW as usize => {
            if let Ok(h) = cell.try_borrow() {
                draw(&*(lp.0 as *const DRAWITEMSTRUCT), h.image.as_ref());
            }
        }
        WM_COMMAND => match (wp.0 & 0xffff) as i32 {
            2 => {
                let _ = EndDialog(hwnd, 2);
            }
            LIST if wp.0 >> 16 == LBN_SELCHANGE as usize => {
                let i = SendDlgItemMessageW(hwnd, LIST, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                if i >= 0 {
                    select(hwnd, cell, i as usize);
                }
            }
            COPY => {
                let result = cell
                    .borrow()
                    .image
                    .as_ref()
                    .map(clipboard::copy_image_to_clipboard);
                if let Some(result) = result {
                    set(
                        hwnd,
                        INFO,
                        result.err().unwrap_or_else(|| "已复制图片".into()),
                    );
                }
            }
            PIN => {
                let mut h = cell.borrow_mut();
                h.pin = h.image.take();
                drop(h);
                let _ = EndDialog(hwnd, PIN as isize);
            }
            SAVE => {
                let h = cell.borrow();
                if let Some(img) = &h.image {
                    tray::save_with_retry(hwnd, img, &h.format, h.quality);
                }
            }
            id @ (DELETE | CLEAR) => {
                let prompt = if id == CLEAR {
                    w!("确定清空全部截图历史吗？")
                } else {
                    w!("确定删除选中记录吗？")
                };
                if MessageBoxW(hwnd, prompt, w!("截图历史"), MB_YESNO | MB_DEFBUTTON2) == IDYES
                {
                    let result = if id == CLEAR {
                        clear_in(&cell.borrow().dir)
                    } else {
                        let h = cell.borrow();
                        h.paths
                            .get(h.selected)
                            .map_or(Ok(()), |p| fs::remove_file(p).map_err(|e| e.to_string()))
                    };
                    refresh(hwnd, cell);
                    if let Err(e) = result {
                        set(hwnd, INFO, e);
                    }
                }
            }
            _ => return 0,
        },
        _ => return 0,
    }
    1
}

const SIZE: (u16, u16) = (440, 282);
fn template() -> Vec<u32> {
    dialog_template("HG Prism · 截图历史", SIZE.0, SIZE.1, controls)
}

fn controls(add: &mut super::theme::AddControl<'_>) {
    add(
        LIST,
        0x83,
        LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | WS_VSCROLL.0 as i32 | WS_BORDER.0 as i32,
        [12, 12, 143, 204],
        "",
    );
    add(PREVIEW, 0x82, 13, [162, 12, 266, 204], "");
    add(INFO, 0x82, 0, [12, 222, 416, 15], "");
    for (id, x, label) in [
        (COPY, 12, "复制"),
        (PIN, 81, "贴图"),
        (SAVE, 150, "另存为"),
        (DELETE, 219, "删除"),
        (CLEAR, 288, "清空历史"),
        (2, 364, "关闭"),
    ] {
        add(id, 0x80, BS_OWNERDRAW, [x, 247, 64, 22], label);
    }
}

fn new_state(dir: PathBuf, cfg: &AppConfig) -> RefCell<History> {
    RefCell::new(History {
        dir,
        paths: vec![],
        selected: 0,
        image: None,
        pin: None,
        format: cfg.default_save_format.clone(),
        quality: cfg.jpeg_quality,
    })
}

pub(crate) fn show(owner: HWND, cfg: &AppConfig) -> Option<CapturedImage> {
    let data = template();
    let state = new_state(directory(), cfg);
    unsafe {
        let result = DialogBoxIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            owner,
            Some(dialog),
            LPARAM(&state as *const _ as isize),
        );
        if result == -1 {
            tray::show_balloon_tip(owner, "截图历史", "无法打开历史窗口");
        }
    }
    state.into_inner().pin
}

#[test]
fn encrypted_history_roundtrip_and_retention() {
    let dir = std::env::temp_dir().join(format!("prism-history-{}", std::process::id()));
    let mut img = CapturedImage {
        width: 2,
        height: 2,
        origin_x: 0,
        origin_y: 0,
        bgra: vec![255; 16],
    };
    for i in 0..32 {
        img.bgra[0] = i;
        store(&dir, &img).unwrap();
    }
    let paths = entries(&dir).unwrap();
    assert_eq!(paths.len(), 30);
    assert_eq!(load(&paths[0]).unwrap().bgra, img.bgra);
    assert_ne!(fs::read(&paths[0]).unwrap(), img.encode_png().unwrap());
    let data = template();
    let state = new_state(dir.clone(), &AppConfig::default());
    unsafe {
        let hwnd = CreateDialogIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            HWND::default(),
            Some(dialog),
            LPARAM(&state as *const _ as isize),
        )
        .unwrap();
        assert_eq!(
            SendDlgItemMessageW(hwnd, LIST, LB_GETCOUNT, WPARAM(0), LPARAM(0)).0,
            30
        );
        assert_eq!(state.borrow().image.as_ref().unwrap().bgra[0], 31);
        select(hwnd, &state, 29);
        assert_eq!(state.borrow().image.as_ref().unwrap().bgra[0], 2);
        DestroyWindow(hwnd).unwrap();
    }
    let unrelated = dir.join("keep.hgc");
    fs::write(&unrelated, b"other").unwrap();
    clear_in(&dir).unwrap();
    assert!(entries(&dir).unwrap().is_empty());
    fs::remove_file(unrelated).unwrap();
    fs::remove_dir(dir).unwrap();
}
