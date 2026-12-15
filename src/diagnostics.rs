//! Best-effort local diagnostics. Never record the panic payload, user paths or capture data.
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};

static LOG: OnceLock<File> = OnceLock::new();

fn open(path: &Path) -> std::io::Result<File> {
    if path.metadata().is_ok_and(|m| m.len() >= 256 * 1024) {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn log(details: std::fmt::Arguments<'_>) {
    if let Some(mut file) = LOG.get() {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(
            file,
            "{time} AureSnap {} {details}",
            env!("CARGO_PKG_VERSION")
        );
    }
}

unsafe extern "system" fn exception(info: *const EXCEPTION_POINTERS) -> i32 {
    if let Some(record) = info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) {
        log(format_args!(
            "Windows exception 0x{:08X}",
            record.ExceptionCode.0
        ));
    }
    0 // EXCEPTION_CONTINUE_SEARCH: preserve normal Windows error handling.
}

pub fn install() {
    let path = crate::config::config_path().with_file_name("crash.log");
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let Ok(file) = open(&path) else { return };
    if LOG.set(file).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if let Some(loc) = panic.location() {
            let file = loc
                .file()
                .rsplit(['/', char::from(92)])
                .next()
                .unwrap_or("unknown");
            log(format_args!("panic {file}:{}:{}", loc.line(), loc.column()));
        } else {
            log(format_args!("panic"));
        }
        previous(panic);
    }));
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(exception));
    }
}

#[test]
fn rotates_large_log() {
    let dir = std::env::temp_dir().join(format!("prism-log-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("crash.log");
    fs::write(&path, vec![0; 256 * 1024]).unwrap();
    assert_eq!(open(&path).unwrap().metadata().unwrap().len(), 0);
    fs::remove_file(path.with_extension("log.1")).unwrap();
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn panic_log_omits_payload() {
    const CHILD: &str = "HG_PRISM_TEST_LOG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        install();
        let _ = std::panic::catch_unwind(|| panic!("private sample"));
        return;
    }
    let dir = std::env::temp_dir().join(format!("prism-panic-test-{}", std::process::id()));
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "diagnostics::panic_log_omits_payload"])
        .env("APPDATA", &dir)
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(status.status.success());
    let path = dir.join("jietu").join("crash.log");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("panic diagnostics.rs:"));
    assert!(!text.contains("private sample"));
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir.join("jietu")).unwrap();
    fs::remove_dir(dir).unwrap();
}
