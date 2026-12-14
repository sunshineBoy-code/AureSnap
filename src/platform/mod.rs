//! Windows platform integration: tray icon, global hotkeys, clipboard, and file dialogs.

pub mod clipboard;
pub mod tray;

/// Publish only fully written files. Keep the temporary file on the same volume.
pub(crate) fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic(path, bytes, true)
}

pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8], replace: bool) -> std::io::Result<()> {
    use std::fs::{self, File};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (tmp, mut file) = loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".hgprism-{}-{id}.tmp", std::process::id()));
        match File::create_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| {
        if replace {
            return fs::rename(&tmp, path);
        }
        // A single same-volume move refuses to replace a concurrent writer's file.
        use windows::core::HSTRING;
        unsafe {
            windows::Win32::Storage::FileSystem::MoveFileW(
                &HSTRING::from(tmp.as_os_str()),
                &HSTRING::from(path.as_os_str()),
            )
            .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::atomic_write;
    use std::fs;

    #[test]
    fn replace_preserves_original_on_failure_and_cleans_temp() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("hgprism-write-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("测试.png");
        super::write_atomic(&path, b"old", false).unwrap();
        assert_eq!(
            super::write_atomic(&path, b"collision", false)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(atomic_write(&path, b"partial").is_err());
        drop(lock);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        atomic_write(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
