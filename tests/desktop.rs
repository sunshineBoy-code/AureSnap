//! Opt-in smoke test for the actual executable. Only address windows of our child process.
use std::fs;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const CONTROLLER: PCWSTR = w!("JietuControllerWindow");
const OVERLAY: PCWSTR = w!("JietuCaptureOverlayClass");
const IDM_CAPTURE: usize = 1001;
const IDM_EXIT: usize = 1006;
const WM_GET_ENGINE: u32 = WM_APP + 313;

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl App {
    fn start(dir: &Path) -> Self {
        Self(
            Command::new(dir.join("AureSnap.exe"))
                .env("APPDATA", dir)
                .current_dir(dir)
                .spawn()
                .unwrap(),
        )
    }

    fn check_owner(&self, hwnd: HWND) {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        assert_eq!(pid, self.0.id(), "refusing to address another instance");
    }

    fn window(&mut self, class: PCWSTR) -> HWND {
        let start = Instant::now();
        loop {
            assert!(self.0.try_wait().unwrap().is_none(), "premature exit");
            if let Ok(hwnd) = unsafe { FindWindowW(class, None) } {
                self.check_owner(hwnd);
                return hwnd;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no window");
            sleep(Duration::from_millis(10));
        }
    }

    fn ping(&self, hwnd: HWND) {
        self.check_owner(hwnd);
        let mut result = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GET_ENGINE,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                3000,
                Some(&mut result),
            )
        };
        assert!(ok.0 != 0 && result > 0, "controller did not respond");
    }

    fn command(&self, hwnd: HWND, id: usize) {
        self.check_owner(hwnd);
        unsafe {
            PostMessageW(hwnd, WM_COMMAND, WPARAM(id), LPARAM(0)).unwrap();
        }
    }

    fn expect_exit(&mut self) {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert_eq!(status.code(), Some(0));
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "exit timeout");
            sleep(Duration::from_millis(10));
        }
    }

    fn sample(&self) -> [usize; 5] {
        unsafe {
            let process = HANDLE(self.0.as_raw_handle());
            let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
            GetProcessMemoryInfo(
                process,
                (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .unwrap();
            let mut count = 0;
            GetProcessHandleCount(process, &mut count).unwrap();
            [
                mem.PrivateUsage / 1024,
                mem.WorkingSetSize / 1024,
                GetGuiResources(process, GR_GDIOBJECTS) as usize,
                GetGuiResources(process, GR_USEROBJECTS) as usize,
                count as usize,
            ]
        }
    }
}

#[test]
#[ignore = "requires a desktop and no running AureSnap instance"]
fn exe_idle_single_instance_restart_and_exit_during_capture() {
    assert!(
        unsafe { FindWindowW(CONTROLLER, None) }.is_err(),
        "AureSnap already running"
    );
    let dir = std::env::temp_dir().join(format!("prism-exe-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_AureSnap"), dir.join("AureSnap.exe")).unwrap();
    fs::create_dir(dir.join("jietu")).unwrap();
    let config = r#"auto_check_updates = false
restore_pins = false
capture_history = false
auto_save = false
capture_hotkey = "Ctrl+Alt+Shift+F21"
scroll_hotkey = "Ctrl+Alt+Shift+F22"
pin_hotkey = "Ctrl+Alt+Shift+F23"
"#;
    let path = dir.join("jietu/config.toml");
    fs::write(&path, config).unwrap();
    let mut app = App::start(&dir);
    let hwnd = app.window(CONTROLLER);
    app.ping(hwnd);
    App::start(&dir).expect_exit();
    app.ping(hwnd);
    let secs = std::env::var("PRISM_IDLE_SECONDS").map_or(5, |value| value.parse::<u64>().unwrap());
    let start = Instant::now();
    let first = app.sample();
    println!("exe idle private KiB, working KiB, GDI, USER, handles: {first:?}");
    let duration = Duration::from_secs(secs);
    while start.elapsed() < duration {
        sleep(
            duration
                .saturating_sub(start.elapsed())
                .min(Duration::from_secs(10)),
        );
        app.ping(hwnd);
        let current = app.sample();
        println!("exe idle {:?} {current:?}", start.elapsed());
        assert!(current[0] <= first[0] + 16 * 1024);
        assert!(current[2] <= first[2] + 2 && current[3] <= first[3] + 2);
        assert!(current[4] <= first[4] + 16);
    }
    app.command(hwnd, IDM_EXIT);
    app.expect_exit();

    let mut restarted = App::start(&dir);
    let hwnd = restarted.window(CONTROLLER);
    restarted.ping(hwnd);
    restarted.command(hwnd, IDM_CAPTURE);
    let overlay = restarted.window(OVERLAY);
    restarted.command(hwnd, IDM_EXIT);
    restarted.expect_exit();
    assert!(!unsafe { IsWindow(overlay) }.as_bool());
    assert_eq!(fs::read_to_string(path).unwrap(), config);
    assert_eq!(fs::metadata(dir.join("jietu/crash.log")).unwrap().len(), 0);
    fs::remove_dir_all(dir).unwrap();
}
