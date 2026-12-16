//! A modal, selection-scoped vision session. Only the worker owns a request.
use super::{
    result_window::to_crlf,
    settings::{dialog_template, set, text},
};
use crate::{
    config::AppConfig,
    platform::clipboard,
    translate::ai::{self, Task},
    types::CapturedImage,
};
use std::{
    cell::RefCell,
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*};

mod picture;

const QUESTION: i32 = 10;
const OUTPUT: i32 = 11;
const STATUS: i32 = 12;
const TABLE: i32 = 13;
const FORMULA: i32 = 14;
const COPY: i32 = 15;
const CLEAR: i32 = 16;
const CONFIGURE: i32 = 17;
const REDACT: i32 = 18;
const TRANSLATE_IMAGE: i32 = 19;
const TIMER: usize = 307;

struct Pending {
    task: Task,
    question: String,
    rx: Receiver<Result<String, String>>,
}

struct Session {
    image: Arc<CapturedImage>,
    pending: Option<Pending>,
    history: Vec<(String, String)>,
    answer: String,
    profile: (String, String),
}

const SIZE: (u16, u16) = (400, 292);
fn template() -> Vec<u32> {
    dialog_template("AureSnap · 截图 AI", SIZE.0, SIZE.1, controls)
}

fn controls(add: &mut super::theme::AddControl<'_>) {
    const LABEL: u16 = 0x82;
    const EDIT: u16 = 0x81;
    const BUTTON: u16 = 0x80;
    add(
        201,
        LABEL,
        0,
        [14, 11, 372, 14],
        "选区分析    ·    图片工具可选本机 OCR 或自定义视觉模型",
    );
    add(TABLE, BUTTON, BS_OWNERDRAW, [14, 30, 68, 21], "识别表格");
    add(FORMULA, BUTTON, BS_OWNERDRAW, [88, 30, 68, 21], "识别公式");
    add(
        CONFIGURE,
        BUTTON,
        BS_OWNERDRAW,
        [310, 30, 76, 21],
        "模型设置",
    );
    add(REDACT, BUTTON, BS_OWNERDRAW, [162, 30, 68, 21], "智能打码");
    add(
        TRANSLATE_IMAGE,
        BUTTON,
        BS_OWNERDRAW,
        [236, 30, 68, 21],
        "图片翻译",
    );
    add(CLEAR, BUTTON, BS_OWNERDRAW, [99, 260, 78, 21], "清空对话");
    add(
        202,
        LABEL,
        0,
        [14, 59, 372, 14],
        "向截图提问    ·    追问会附带最近三轮问答",
    );
    add(
        QUESTION,
        EDIT,
        WS_BORDER.0 as i32 | ES_AUTOHSCROLL,
        [14, 75, 293, 21],
        "",
    );
    add(1, BUTTON, BS_OWNERDRAW, [313, 75, 73, 21], "发送问题");
    add(
        STATUS,
        LABEL,
        0x80,
        [14, 103, 372, 16],
        "选择识别操作或输入问题。确认前不会发送图片。",
    );
    add(
        OUTPUT,
        EDIT,
        (WS_BORDER.0 | WS_VSCROLL.0 | WS_HSCROLL.0) as i32
            | ES_MULTILINE
            | ES_READONLY
            | ES_AUTOHSCROLL
            | ES_AUTOVSCROLL,
        [14, 121, 372, 130],
        "",
    );
    add(COPY, BUTTON, BS_OWNERDRAW, [14, 260, 79, 21], "复制结果");
    add(2, BUTTON, BS_OWNERDRAW, [313, 260, 73, 21], "关闭");
}

unsafe fn enable(hwnd: HWND, id: i32, on: bool) {
    if let Ok(control) = GetDlgItem(hwnd, id) {
        let _ = EnableWindow(control, on);
    }
}

unsafe fn busy(hwnd: HWND, waiting: bool) {
    for id in [
        TABLE,
        FORMULA,
        REDACT,
        TRANSLATE_IMAGE,
        QUESTION,
        1,
        CLEAR,
        CONFIGURE,
    ] {
        enable(hwnd, id, !waiting);
    }
}

unsafe fn start(hwnd: HWND, cell: &RefCell<Session>, task: Task) -> Result<(), String> {
    if cell.borrow().pending.is_some() {
        return Ok(());
    }
    let cfg = AppConfig::load()?;
    if !cfg.ai_ocr {
        return Err("请先在设置中心 → 文字识别 → 自定义中启用视觉模型".into());
    }
    crate::translate::validate_ai(&cfg.ocr_api_url, &cfg.ocr_model, &cfg.ocr_api_key)?;
    let question = if task == Task::Question {
        text(hwnd, QUESTION)
    } else {
        String::new()
    };
    if task == Task::Question && question.is_empty() {
        return Err("请输入要询问的内容".into());
    }
    let profile = (cfg.ocr_api_url.clone(), cfg.ocr_model.clone());
    let image = Arc::clone(&cell.borrow().image);
    let details = if task == Task::Question {
        "选区图片、问题及最近三轮问答"
    } else {
        "选区图片"
    };
    let prompt = format!(
        "将发送{details}，可能产生费用。\n选区：{} × {} 像素\n地址：{}\n模型：{}\n是否继续？",
        image.width, image.height, profile.0, profile.1
    );
    if MessageBoxW(
        hwnd,
        &HSTRING::from(prompt),
        w!("确认发送"),
        MB_YESNO | MB_DEFBUTTON2,
    ) != IDYES
    {
        return Ok(());
    }
    if SetTimer(hwnd, TIMER, 120, None) == 0 {
        return Err("无法启动请求".into());
    }
    let (tx, rx) = mpsc::channel();
    let history = {
        let mut session = cell.borrow_mut();
        if session.profile != profile {
            session.history.clear();
            session.profile = profile;
        }
        session.pending = Some(Pending {
            task,
            question: question.clone(),
            rx,
        });
        session.history.clone()
    };
    busy(hwnd, true);
    set(hwnd, STATUS, "正在分析选区…");
    std::thread::spawn(move || {
        let _ = tx.send(ai::ask(&cfg, &image, task, &question, &history));
    });
    Ok(())
}

unsafe fn poll(hwnd: HWND, cell: &RefCell<Session>) {
    let (task, result) = {
        let mut session = cell.borrow_mut();
        let Some(p) = &session.pending else {
            return;
        };
        let result = match p.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(_) => Err("请求中断".into()),
        };
        let Some(p) = session.pending.take() else {
            return;
        };
        if let Ok(answer) = &result {
            session.answer = to_crlf(answer);
            if p.task == Task::Question {
                session.history.push((p.question, answer.clone()));
                if session.history.len() > 3 {
                    session.history.remove(0);
                }
            }
        }
        (p.task, result)
    };
    let _ = KillTimer(hwnd, TIMER);
    busy(hwnd, false);
    match result {
        Ok(answer) => {
            set(hwnd, OUTPUT, to_crlf(&answer));
            enable(hwnd, COPY, true);
            let msg = match task {
                Task::Table => "已提取 TSV。粘贴至电子表格前请将单元格设为文本，避免执行公式。",
                Task::Formula => "已提取 LaTeX 源码，请核对上下标与符号。",
                Task::Question => {
                    set(hwnd, QUESTION, "");
                    "已回答，可继续追问。"
                }
            };
            set(hwnd, STATUS, msg);
        }
        Err(e) => {
            set(hwnd, STATUS, "请求失败，原有结果未改变。");
            MessageBoxW(hwnd, &HSTRING::from(e), w!("截图 AI"), MB_ICONWARNING);
        }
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
        enable(hwnd, COPY, false);
        if GetWindow(hwnd, GW_OWNER).is_ok() && !AppConfig::load().is_ok_and(|cfg| cfg.ai_ocr) {
            set(
                hwnd,
                STATUS,
                "图片工具可直接使用。表格、公式与问答需先设置视觉模型。",
            );
        }
        if let Ok(control) = GetDlgItem(hwnd, QUESTION) {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(control);
        }
        return 0;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Session>;
    if ptr.is_null() {
        return 0;
    }
    let cell = &*ptr;
    match msg {
        WM_TIMER if wp.0 == TIMER => poll(hwnd, cell),
        WM_CLOSE => {
            let _ = EndDialog(hwnd, 2);
        }
        WM_COMMAND if wp.0 >> 16 == 0 => match wp.0 as i32 {
            2 => {
                let _ = EndDialog(hwnd, 2);
            }
            1 | TABLE | FORMULA => {
                let task = match wp.0 as i32 {
                    TABLE => Task::Table,
                    FORMULA => Task::Formula,
                    _ => Task::Question,
                };
                if let Err(e) = start(hwnd, cell, task) {
                    set(hwnd, STATUS, e);
                }
            }
            REDACT | TRANSLATE_IMAGE => {
                let image = Arc::clone(&cell.borrow().image);
                if let Err(error) = picture::show(hwnd, image, wp.0 as i32 == REDACT) {
                    set(hwnd, STATUS, error);
                }
            }
            CONFIGURE => {
                if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                    let _ = EnableWindow(hwnd, false);
                    SendMessageW(
                        owner,
                        WM_COMMAND,
                        WPARAM(crate::platform::tray::IDM_SETTINGS as usize),
                        LPARAM(0),
                    );
                    let _ = EnableWindow(hwnd, true);
                    let _ = SetForegroundWindow(hwnd);
                    if let Ok(cfg) = AppConfig::load() {
                        if cfg.ai_ocr {
                            set(hwnd, STATUS, format!("视觉模型：{}", cfg.ocr_model));
                        } else {
                            set(hwnd, STATUS, "请在文字识别页选择自定义视觉模型并保存。");
                        }
                    }
                }
            }
            COPY => {
                let answer = cell.borrow().answer.clone();
                if !answer.is_empty() {
                    set(
                        hwnd,
                        STATUS,
                        if clipboard::copy_text_to_clipboard(hwnd, &answer).is_ok() {
                            "结果已复制"
                        } else {
                            "复制失败，请重试"
                        },
                    );
                }
            }
            CLEAR => {
                cell.borrow_mut().history.clear();
                cell.borrow_mut().answer.clear();
                enable(hwnd, COPY, false);
                set(hwnd, QUESTION, "");
                set(hwnd, OUTPUT, "");
                set(hwnd, STATUS, "已清空问答和结果，仍可使用当前选区。");
            }
            _ => return 0,
        },
        _ => return 0,
    }
    1
}

pub(crate) fn show(owner: HWND, image: CapturedImage) {
    let state = RefCell::new(Session::new(image));
    let data = template();
    unsafe {
        let result = DialogBoxIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            owner,
            Some(dialog),
            LPARAM(&state as *const _ as isize),
        );
        if result == -1 {
            MessageBoxW(
                owner,
                w!("无法打开截图 AI 窗口"),
                w!("AureSnap"),
                MB_ICONWARNING,
            );
        }
    }
}

impl Session {
    fn new(image: CapturedImage) -> Self {
        Self {
            image: Arc::new(image),
            pending: None,
            history: vec![],
            answer: String::new(),
            profile: Default::default(),
        }
    }
}

#[test]
fn native_dialog_displays_answers_and_clears_history() {
    let state = RefCell::new(Session::new(CapturedImage {
        origin_x: 0,
        origin_y: 0,
        width: 1,
        height: 1,
        bgra: vec![255; 4],
    }));
    let data = template();
    unsafe {
        let hwnd = CreateDialogIndirectParamW(
            windows::Win32::Foundation::HINSTANCE::default(),
            data.as_ptr().cast(),
            HWND::default(),
            Some(dialog),
            LPARAM(&state as *const _ as isize),
        )
        .unwrap();
        for id in [
            TABLE,
            FORMULA,
            REDACT,
            TRANSLATE_IMAGE,
            QUESTION,
            OUTPUT,
            STATUS,
            COPY,
            CLEAR,
        ] {
            assert!(GetDlgItem(hwnd, id).is_ok());
        }
        for i in 0..4 {
            let (tx, rx) = mpsc::channel();
            state.borrow_mut().pending = Some(Pending {
                task: Task::Question,
                question: i.to_string(),
                rx,
            });
            tx.send(Ok(format!("回答 {i}"))).unwrap();
            poll(hwnd, &state);
        }
        assert_eq!(text(hwnd, OUTPUT), "回答 3");
        assert_eq!(state.borrow().history.len(), 3);
        assert_eq!(state.borrow().history[0].0, "1");
        SendMessageW(hwnd, WM_COMMAND, WPARAM(CLEAR as usize), LPARAM(0));
        assert!(text(hwnd, OUTPUT).is_empty() && state.borrow().history.is_empty());
        DestroyWindow(hwnd).unwrap();
    }
}
