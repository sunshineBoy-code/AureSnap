use super::AppConfig;
use base64::prelude::*;
use std::path::Path;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const PREFIX: &str = "dpapi:v1:";
const READ_ERROR: &str =
    "无法解密 API Key，请用原 Windows 账户打开或在 config.toml 中清空失效的密钥。";

pub(crate) fn transform(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| "数据过长")?,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates the output with LocalAlloc. Copy before freeing it.
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|_| "Windows 无法加密数据，未写入磁盘")?;
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|_| READ_ERROR)?;
        }
        if output.pbData.is_null() {
            return Err(READ_ERROR.into());
        }
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData.cast()));
        Ok(data)
    }
}

pub(super) fn encrypt(key: &str) -> Result<String, String> {
    if key.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "{PREFIX}{}",
        BASE64_STANDARD.encode(transform(key.as_bytes(), true)?)
    ))
}

pub(super) fn decrypt(key: &mut String) -> Result<(), String> {
    if let Some(encoded) = key.strip_prefix(PREFIX) {
        let bytes = BASE64_STANDARD.decode(encoded).map_err(|_| READ_ERROR)?;
        *key = String::from_utf8(transform(&bytes, false)?).map_err(|_| READ_ERROR)?;
    }
    Ok(())
}

// Only migrate at startup. Preserve unrelated settings and comments.
pub(super) fn migrate(path: &Path) -> Result<(), String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读取配置失败：{e}"))?;
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| "配置格式错误，请检查 config.toml")?;
    let mut changed = false;
    for name in ["ocr_api_key", "translate_api_key", "deepl_api_key"] {
        if let Some(key) = doc
            .get(name)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && !v.starts_with(PREFIX))
        {
            doc[name] = toml_edit::value(encrypt(key)?);
            changed = true;
        }
    }
    if changed {
        AppConfig::load_from_path(path)?;
        crate::platform::atomic_write(path, doc.to_string().as_bytes())
            .map_err(|e| format!("旧密钥未能迁移：{e}"))?;
    }
    Ok(())
}

#[test]
fn migration_round_trip_and_corruption() {
    let path = std::env::temp_dir().join(format!("prism-keys-{}.toml", std::process::id()));
    std::fs::write(&path,"# keep\nocr_api_key='vision-test'\ntranslate_api_key='text-test'\ndeepl_api_key='deep-test'\n").unwrap();
    migrate(&path).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("# keep") && !raw.contains("-test") && raw.matches(PREFIX).count() == 3);
    migrate(&path).unwrap();
    assert_eq!(raw, std::fs::read_to_string(&path).unwrap());
    let cfg = AppConfig::load_from_path(&path).unwrap();
    assert_eq!(cfg.ocr_api_key, "vision-test");
    cfg.save_to_path(&path).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("-test"));
    assert_eq!(AppConfig::load_from_path(&path).unwrap(), cfg);
    std::fs::write(&path, "ocr_api_key='dpapi:v1:???'").unwrap();
    assert!(AppConfig::load_from_path(&path).is_err());
    std::fs::remove_file(path).unwrap();
}
