//! Encrypted, bounded local screenshot history.
use super::settings::{dialog_template, set};
use crate::{
    config::{self, AppConfig},
    platform::{clipboard, tray},
    types::CapturedImage,
};
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{sync_channel, SyncSender},
    },
    thread::{Builder, JoinHandle},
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

// The UI thread owns the queue. Closing it before clear, preview or exit
// drains all earlier writes so a deleted capture cannot reappear.
const PENDING_BYTES: usize = 128 * 1024 * 1024;
struct Writer {
    tx: SyncSender<(String, Arc<CapturedImage>)>,
    pending: Arc<AtomicUsize>,
    handle: JoinHandle<()>,
}
impl Writer {
    fn new(hwnd: HWND, dir: PathBuf) -> Result<Self, String> {
        let (tx, rx) = sync_channel::<(String, Arc<CapturedImage>)>(4);
        let pending = Arc::new(AtomicUsize::new(0));
        let bytes = pending.clone();
        let owner = hwnd.0 as usize;
        let handle = Builder::new()
            .name("history".into())
            .spawn(move || {
                for (stem, img) in rx {
                    let size = img.bgra.len();
                    let result = store(&dir, &img, &stem);
                    drop(img);
                    bytes.fetch_sub(size, Ordering::Relaxed);
                    if let Err(err) = result {
                        tray::show_balloon_tip(HWND(owner as _), "历史记录未保存", &err);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            pending,
            handle,
        })
    }
    fn push(&self, img: Arc<CapturedImage>) -> Result<(), String> {
        let size = img.bgra.len();
        if size > PENDING_BYTES {
            return Err("图片超过 128 MiB，已跳过历史记录".into());
        }
        if self.pending.load(Ordering::Relaxed) > PENDING_BYTES - size {
            return Err("后台保存队列已满，本次截图未加入历史".into());
        }
        self.pending.fetch_add(size, Ordering::Relaxed);
        self.tx
            .try_send((format!("HGPrism_{}", tray::capture_timestamp()), img))
            .map_err(|_| {
                self.pending.fetch_sub(size, Ordering::Relaxed);
                "后台保存队列不可用，本次截图未加入历史".into()
            })
    }
    fn finish(self) {
        drop(self.tx);
        let _ = self.handle.join();
    }
}
thread_local! {static WRITER:RefCell<Option<Writer>>=const{RefCell::new(None)};}
pub(crate) fn flush() {
    if let Some(writer) = WRITER.with(|w| w.take()) {
        writer.finish();
    }
}
pub(crate) fn cleanup_pending() -> bool {
    directory().join(".clear-pending").is_file()
}

pub(crate) fn clear() -> Result<(), String> {
    flush();
    clear_disabled(&directory())
}

fn clear_disabled(dir: &Path) -> Result<(), String> {
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let marker = dir.join(".clear-pending");
    // Only retry a requested purge. A missing or reset config is not consent.
    let marked = crate::platform::atomic_write(&marker, b"1");
    let result = clear_in(dir);
    match result {
        Ok(()) => {
            if marker.exists() {
                fs::remove_file(marker).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        Err(e) if marked.is_ok() || marker.is_file() => {
            Err(format!("{e}，关闭记录期间将在下次启动时重试"))
        }
        Err(e) => Err(format!("{e}，无法记录重试，请在截图历史中手动清空")),
    }
}
fn clear_in(dir: &Path) -> Result<(), String> {
    let mut failed = 0;
    for path in entries(dir).map_err(|e| e.to_string())? {
        if fs::remove_file(path).is_err() {
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("仍有 {failed} 张截图未删除"));
    }
    Ok(())
}
fn store(dir: &Path, img: &CapturedImage, stem: &str) -> Result<(), String> {
    if img.bgra.len() > 128 * 1024 * 1024 {
        return Err("图片超过 128 MiB，已跳过历史记录".into());
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let encrypted = config::secrets::transform(&img.encode_png()?, true)?;
    // Never reuse a deleted low suffix while newer entries exist in this second.
    let next = entries(dir)
        .map_err(|e| e.to_string())?
        .iter()
        .filter_map(|p| {
            p.file_stem()?
                .to_str()?
                .strip_prefix(stem)?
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

pub(crate) fn record(hwnd: HWND, img: Arc<CapturedImage>, cfg: &AppConfig) {
    if !cfg.capture_history {
        return;
    }
    let result = WRITER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(writer) = slot.as_ref() {
            return writer.push(img);
        }
        let writer = Writer::new(hwnd, directory())?;
        let result = writer.push(img);
        *slot = Some(writer);
        result
    });
    if let Err(err) = result {
        tray::show_balloon_tip(hwnd, "历史记录未保存", &err);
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
                        flush();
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
    dialog_template("AureSnap · 截图历史", SIZE.0, SIZE.1, controls)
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
    flush();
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
        store(&dir, &img, "HGPrism_20261214_120000").unwrap();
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

#[test]
fn queued_history_drains_and_retries_locked_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = std::env::temp_dir().join(format!("prism-queue-{}", std::process::id()));
    let writer = Writer::new(HWND::default(), dir.clone()).unwrap();
    let image = Arc::new(CapturedImage {
        width: 1,
        height: 1,
        origin_x: 0,
        origin_y: 0,
        bgra: vec![1, 2, 3, 255],
    });
    writer.pending.store(PENDING_BYTES, Ordering::Relaxed);
    assert!(writer.push(image.clone()).is_err());
    writer.pending.store(0, Ordering::Relaxed);
    writer.push(image.clone()).unwrap();
    writer.push(image.clone()).unwrap();
    writer.finish();
    let paths = entries(&dir).unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(load(&paths[0]).unwrap(), *image);
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&paths[0])
        .unwrap();
    assert!(clear_disabled(&dir).is_err());
    assert!(dir.join(".clear-pending").exists());
    assert!(!paths[1].exists());
    drop(lock);
    clear_disabled(&dir).unwrap();
    fs::remove_dir(dir).unwrap();
}
