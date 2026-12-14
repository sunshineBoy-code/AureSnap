//! One active network request per modal settings dialog. Workers never access window handles.
use super::*;
use crate::translate::ai;

pub(super) unsafe fn preset(hwnd: HWND, id: i32) {
    let vision = id == PROVIDER_OCR;
    let profiles: Vec<_> = ai::PROVIDERS
        .iter()
        .filter(|p| !vision || !p.vision.is_empty() || p.url.is_empty())
        .collect();
    let Some(index) = popup(hwnd, id, profiles.iter().map(|p| p.name), None) else {
        return;
    };
    let p = profiles[index];
    let field = if vision { OCR_URL } else { TRANS_URL };
    if text(hwnd, field) != p.url && !text(hwnd, field + 2).is_empty() {
        if MessageBoxW(
            hwnd,
            w!("切换地址将清空当前密钥，以免将它发送给其他服务。继续吗？"),
            w!("服务商预设"),
            MB_YESNO | MB_DEFBUTTON2,
        ) != IDYES
        {
            return;
        }
        set(hwnd, field + 2, "");
    }
    mask(hwnd, field + 2, true);
    set(hwnd, field, p.url);
    set(hwnd, field + 1, if vision { p.vision } else { p.text });
    dirty(hwnd);
}

#[derive(Clone, PartialEq)]
struct Profile {
    url: String,
    key: String,
    model: String,
}
impl Profile {
    fn read(hwnd: HWND, field: i32) -> Self {
        Self {
            url: text(hwnd, field),
            key: text(hwnd, field + 2),
            model: text(hwnd, field + 1),
        }
    }
}

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) const TIMER: usize = 301;
struct Probe {
    id: i32,
    field: i32,
    profile: Profile,
    rx: Receiver<Result<Option<Vec<String>>, String>>,
}
thread_local! {
    static ACTIVE:RefCell<Option<Probe>> = const { RefCell::new(None) };
}

pub(super) unsafe fn start(hwnd: HWND, id: i32) {
    if ACTIVE.with_borrow(Option::is_some) {
        warning(hwnd, "已有请求正在进行，请稍候。");
        return;
    }
    let vision = matches!(id, TEST_OCR | MODELS_OCR);
    let listing = matches!(id, MODELS_OCR | MODELS_TRANS);
    let field = if vision { OCR_URL } else { TRANS_URL };
    let profile = Profile::read(hwnd, field);
    let Profile { url, model, key } = profile.clone();
    let prompt = if listing {
        match ai::models_url(&url, &key) {
            Ok(endpoint) => format!(
                "将使用当前密钥从以下地址获取模型列表，不发送截图。\n{endpoint}\n是否继续？"
            ),
            Err(e) => {
                warning(hwnd, &e);
                return;
            }
        }
    } else {
        if let Err(e) = validate_profile(hwnd, field) {
            warning(hwnd, &e);
            return;
        }
        let sample = if vision {
            "生成的空白测试图"
        } else {
            "测试文字 Hello"
        };
        format!("将使用当前密钥向以下地址发送{sample}，可能产生费用。\n{url}\n模型：{model}\n是否继续？")
    };
    if MessageBoxW(
        hwnd,
        &HSTRING::from(prompt),
        w!("确认请求"),
        MB_YESNO | MB_DEFBUTTON2,
    ) != IDYES
    {
        return;
    }
    let (tx, rx) = mpsc::channel();
    if SetTimer(hwnd, TIMER, 120, None) == 0 {
        warning(hwnd, "无法启动连接测试");
        return;
    }
    ACTIVE.replace(Some(Probe {
        id,
        field,
        profile,
        rx,
    }));
    set(
        hwnd,
        id,
        if listing {
            "获取中…"
        } else {
            "测试中…"
        },
    );
    std::thread::spawn(move || {
        let result = if listing {
            ai::list_models(&url, &key).map(Some)
        } else {
            crate::translate::test_connection(vision, url, model, key).map(|_| None)
        };
        let _ = tx.send(result);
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
        let current = Profile::read(hwnd, probe.field);
        let valid = visible(probe.id, state(hwnd)) && current == probe.profile;
        Some((probe.id, probe.field, valid, result))
    });
    if let Some((id, field, valid, result)) = ready {
        clear(hwnd);
        let listing = matches!(id, MODELS_OCR | MODELS_TRANS);
        set(
            hwnd,
            id,
            if listing {
                "获取模型"
            } else {
                "测试连接"
            },
        );
        if !valid || !GetDlgItem(hwnd, id).is_ok_and(|button| IsWindowVisible(button).as_bool()) {
            return;
        }

        let title = if listing {
            w!("获取模型")
        } else if id == TEST_OCR {
            w!("文字识别连接测试")
        } else {
            w!("翻译服务连接测试")
        };
        match result {
            Ok(Some(models)) => {
                let current = text(hwnd, field + 1);
                if let Some(index) = popup(
                    hwnd,
                    id,
                    models.iter().map(String::as_str),
                    models.iter().position(|m| m == &current),
                ) {
                    set(hwnd, field + 1, &models[index]);
                    dirty(hwnd);
                }
            }
            Ok(None) => {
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
