//! One active test per modal settings dialog. Workers never access window handles.
use super::*;
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) const TIMER: usize = 301;
struct Probe {
    id: i32,
    rx: Receiver<Result<(), String>>,
}
thread_local! {
    static ACTIVE:RefCell<Option<Probe>> = const { RefCell::new(None) };
}

pub(super) unsafe fn start(hwnd: HWND, id: i32) {
    if ACTIVE.with_borrow(Option::is_some) {
        warning(hwnd, "已有连接测试正在进行，请稍候。");
        return;
    }
    let vision = id == TEST_OCR;
    let field = if vision { OCR_URL } else { TRANS_URL };
    if let Err(e) = validate_profile(hwnd, field) {
        warning(hwnd, &e);
        return;
    }
    let url = text(hwnd, field);
    let model = text(hwnd, field + 1);
    let key = text(hwnd, field + 2);
    let sample = if vision {
        "一张生成的空白测试图"
    } else {
        "测试文字 Hello"
    };
    if MessageBoxW(hwnd,&HSTRING::from(format!("将使用当前填写的密钥向以下地址发送{sample}，可能产生费用。\n{url}\n模型：{model}\n是否继续？")),w!("测试连接"),MB_YESNO|MB_DEFBUTTON2)!=IDYES {return;}
    let (tx, rx) = mpsc::channel();
    if SetTimer(hwnd, TIMER, 120, None) == 0 {
        warning(hwnd, "无法启动连接测试");
        return;
    }
    ACTIVE.replace(Some(Probe { id, rx }));
    set(hwnd, id, "测试中…");
    std::thread::spawn(move || {
        let _ = tx.send(crate::translate::test_connection(vision, url, model, key));
    });
}

pub(super) unsafe fn clear(hwnd: HWND) {
    let _ = KillTimer(hwnd, TIMER);
    ACTIVE.take();
}

pub(super) unsafe fn poll(hwnd: HWND) {
    let ready = ACTIVE.with_borrow(|slot| {
        let probe = slot.as_ref()?;
        let result = match probe.rx.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("测试已中断".into()),
        };
        Some((probe.id, result))
    });
    if let Some((id, result)) = ready {
        clear(hwnd);
        set(hwnd, id, "测试连接");
        let title = if id == TEST_OCR {
            w!("文字识别连接测试")
        } else {
            w!("翻译服务连接测试")
        };
        match result {
            Ok(()) => {
                MessageBoxW(
                    hwnd,
                    w!("连接成功，服务已返回有效响应。"),
                    title,
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            Err(error) => {
                MessageBoxW(hwnd, &HSTRING::from(error), title, MB_OK | MB_ICONWARNING);
            }
        }
    }
}
