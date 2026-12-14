//! One encrypted snapshot at orderly shutdown. No OCR text or credentials are serialized.
use super::*;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};

const LIMIT: usize = 128 * 1024 * 1024;
const MAX_PINS: usize = 20;
const HEADER: &[u8] = b"HG-PINS-1\n";

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Placement {
    x: i32,
    y: i32,
    scale: f32,
    opacity: f32,
    rotation: u8,
    flip_h: bool,
    flip_v: bool,
    collapsed: bool,
}

#[cfg(not(test))]
fn path() -> PathBuf {
    config::config_path().with_file_name("pins.hgp")
}

#[cfg(test)]
fn path() -> PathBuf {
    std::env::temp_dir().join(format!("hgprism-session-{}.hgp", std::process::id()))
}

fn append(data: &mut Vec<u8>, placement: &Placement, img: &CapturedImage) -> Result<(), String> {
    let png = img.encode_png()?;
    serde_json::to_writer(&mut *data, placement).map_err(|e| e.to_string())?;
    data.push(b'\n');
    data.extend_from_slice(&(png.len() as u32).to_le_bytes());
    data.extend_from_slice(&png);
    Ok(())
}

fn decode(data: &[u8]) -> Result<Vec<(Placement, CapturedImage)>, String> {
    const INVALID: &str = "贴图恢复文件无效";
    let mut rest = data.strip_prefix(HEADER).ok_or(INVALID)?;
    let mut items = Vec::new();
    let mut bytes = 0;
    while !rest.is_empty() {
        if items.len() >= MAX_PINS {
            return Err(INVALID.into());
        }
        let end = rest.iter().position(|b| *b == b'\n').ok_or(INVALID)?;
        let placement: Placement = serde_json::from_slice(&rest[..end]).map_err(|_| INVALID)?;
        let size = u32::from_le_bytes(
            rest.get(end + 1..end + 5)
                .ok_or(INVALID)?
                .try_into()
                .map_err(|_| INVALID)?,
        ) as usize;
        let png = rest.get(end + 5..end + 5 + size).ok_or(INVALID)?;
        let image = CapturedImage::decode_png(png)?;
        bytes += image.bgra.len();
        if bytes > LIMIT {
            return Err(INVALID.into());
        }
        items.push((placement, image));
        rest = &rest[end + 5 + size..];
    }
    Ok(items)
}

impl PinManager {
    pub(crate) fn clear_session() -> Result<(), String> {
        match fs::remove_file(path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn save_session(&self) -> Result<(), String> {
        let mut data = HEADER.to_vec();
        let mut remaining = LIMIT;
        let mut skipped = 0;
        for (i, &hwnd) in self.windows.borrow().iter().rev().enumerate() {
            // Pin windows remove themselves from this UI-thread registry on WM_NCDESTROY.
            let mut rect = RECT::default();
            let ptr = unsafe {
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    continue;
                }
                GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<PinWindowState>
            };
            if ptr.is_null() {
                continue;
            }
            let Ok(s) = unsafe { &*ptr }.try_borrow() else {
                continue;
            };
            if i >= MAX_PINS || s.image.bgra.len() > remaining {
                skipped += 1;
                continue;
            }
            remaining -= s.image.bgra.len();
            let place = Placement {
                x: rect.left,
                y: rect.top,
                scale: if s.collapsed {
                    s.pre_collapse_scale
                } else {
                    s.scale
                },
                opacity: s.opacity,
                rotation: s.rotation_quarters,
                flip_h: s.flip_h,
                flip_v: s.flip_v,
                collapsed: s.collapsed,
            };
            append(&mut data, &place, &s.image)?;
        }
        if data.len() == HEADER.len() {
            Self::clear_session()?;
        } else {
            let encrypted = config::secrets::transform(&data, true)?;
            crate::platform::atomic_write(&path(), &encrypted).map_err(|e| e.to_string())?;
        }
        if skipped > 0 {
            return Err(format!("有 {skipped} 张贴图超过恢复容量，未保留。"));
        }
        Ok(())
    }

    pub(crate) fn restore_session(&mut self, cfg: &AppConfig) -> Result<(), String> {
        let file = path();
        if !file.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        if file.metadata().map_err(|e| e.to_string())?.len() > 160 * 1024 * 1024 {
            return Err("贴图恢复文件过大".into());
        }
        let bytes = fs::read(file).map_err(|e| e.to_string())?;
        let data = config::secrets::transform(&bytes, false).map_err(|_| "无法解密贴图记录")?;
        for (mut p, image) in decode(&data)?.into_iter().rev() {
            if unsafe { MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONULL) }
                .is_invalid()
            {
                p.x = 40;
                p.y = 40;
            }
            self.create_pin(image, p.x, p.y, cfg)?;
            let hwnd = *self.windows.borrow().last().ok_or("未能创建贴图窗口")?;
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PinWindowState>;
            if ptr.is_null() {
                return Err("贴图窗口已关闭".into());
            }
            let (w, h) = {
                let mut s = unsafe { &*ptr }.borrow_mut();
                s.scale = p.scale.clamp(MIN_SCALE, MAX_SCALE);
                s.pre_collapse_scale = s.scale;
                s.opacity = p.opacity.clamp(MIN_OPACITY, 1.);
                s.rotation_quarters = p.rotation % 4;
                s.flip_h = p.flip_h;
                s.flip_v = p.flip_v;
                s.collapsed = p.collapsed;
                s.apply_opacity();
                s.desired_window_size()
            };
            apply_window_bounds(hwnd, p.x, p.y, w, h);
        }
        Self::clear_session()
    }
}

#[test]
fn encrypted_session_preserves_placement_pixels_and_order() {
    let p = Placement {
        x: -1280,
        y: 40,
        scale: 1.25,
        opacity: 0.75,
        rotation: 1,
        flip_h: true,
        flip_v: false,
        collapsed: true,
    };
    let mut img = CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 2,
        height: 3,
        bgra: vec![255; 24],
    };
    let mut bytes = HEADER.to_vec();
    append(&mut bytes, &p, &img).unwrap();
    img.bgra[0] = 10;
    append(&mut bytes, &p, &img).unwrap();
    let encrypted = config::secrets::transform(&bytes, true).unwrap();
    let items = decode(&config::secrets::transform(&encrypted, false).unwrap()).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].0, p);
    assert_eq!(items[0].1.bgra[0], 255);
    assert_eq!(items[1].1, img);
    assert!(decode(&bytes[..bytes.len() - 1]).is_err());
}

#[test]
#[ignore = "requires a desktop for the native pin windows"]
fn native_pin_session_restores_windows() {
    let mut manager = PinManager::new();
    let cfg = AppConfig::default();
    let image = CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 80,
        height: 60,
        bgra: vec![255; 80 * 60 * 4],
    };
    manager.create_pin(image.clone(), 80, 100, &cfg).unwrap();
    manager.create_pin(image.clone(), 150, 180, &cfg).unwrap();
    manager.save_session().unwrap();
    manager.close_all();
    assert_eq!(manager.count(), 0);
    manager.restore_session(&cfg).unwrap();
    assert_eq!(manager.count(), 2);
    let handle = manager.windows.borrow()[0];
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(handle, &mut rect).unwrap();
    }
    assert_eq!((rect.left, rect.top), (80, 100));
    assert!(!path().exists());
    manager.close_all();
    manager.save_session().unwrap();
    assert!(!path().exists());
}
