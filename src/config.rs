//! Application configuration, TOML persistence, and hotkey specification parsing.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Win32 `RegisterHotKey` modifier flags.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

/// Persistent user configuration for `jietu`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub capture_hotkey: String,
    pub scroll_hotkey: String,
    pub pin_hotkey: String,
    pub default_save_format: String,
    pub jpeg_quality: u8,
    pub default_color: String,
    pub default_stroke_width: f32,
    pub default_font_size: f32,
    pub mosaic_block_size: u32,
    pub pin_zoom_step: f32,
    pub pin_opacity_step: f32,
    pub ocr_language: String,
    pub translate_target_lang: String,
    pub translate_api_url: String,
    pub translate_api_key: String,
    pub scroll_max_frames: usize,
    pub scroll_delay_ms: u32,
    pub update_repo: String,
    pub update_manifest_url: String,
    pub auto_check_updates: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            capture_hotkey: "F1".to_string(),
            scroll_hotkey: "F2".to_string(),
            pin_hotkey: "F3".to_string(),
            default_save_format: "png".to_string(),
            jpeg_quality: 92,
            default_color: "#FF3B30".to_string(),
            default_stroke_width: 3.0,
            default_font_size: 18.0,
            mosaic_block_size: 10,
            pin_zoom_step: 0.1,
            pin_opacity_step: 0.1,
            ocr_language: "auto".to_string(),
            translate_target_lang: "auto".to_string(),
            translate_api_url: String::new(),
            translate_api_key: String::new(),
            scroll_max_frames: 30,
            scroll_delay_ms: 260,
            update_repo: "sunshineBoy-code/hg-prism".to_string(),
            update_manifest_url: String::new(),
            auto_check_updates: true,
        }
    }
}

/// Returns `%APPDATA%\jietu\config.toml`, falling back to `.\jietu\config.toml` if `APPDATA` is unset.
pub fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("jietu").join("config.toml")
}

impl AppConfig {
    /// Loads configuration from `config_path()`, returning `AppConfig::default()` if the file
    /// does not exist or cannot be parsed.
    pub fn load_or_default() -> Self {
        Self::load_from_path(&config_path())
    }

    /// Loads configuration from an explicit path, returning `AppConfig::default()` on error.
    pub fn load_from_path(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Saves configuration to `config_path()`, creating parent directories if needed.
    pub fn save(&self) -> Result<(), String> {
        self.save_to_path(&config_path())
    }

    /// Saves configuration to an explicit path, creating parent directories if needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config directory: {e}"))?;
        }
        let serialized =
            toml::to_string_pretty(self).map_err(|e| format!("failed to serialize config: {e}"))?;
        fs::write(path, serialized).map_err(|e| format!("failed to write config file: {e}"))
    }
}

/// Parses a human-readable hotkey specification (e.g. `"F1"`, `"Ctrl+Shift+A"`, `"Alt+F3"`)
/// into `(modifiers, vk_code)` suitable for Win32 `RegisterHotKey`.
///
/// Returns `None` if the specification is empty, contains unknown tokens, has no key,
/// or specifies more than one non-modifier key.
pub fn parse_hotkey(spec: &str) -> Option<(u32, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut modifiers: u32 = 0;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim().to_ascii_uppercase();
        if token.is_empty() {
            return None;
        }
        match token.as_str() {
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL,
            "ALT" => modifiers |= MOD_ALT,
            "SHIFT" => modifiers |= MOD_SHIFT,
            "WIN" | "SUPER" | "META" => modifiers |= MOD_WIN,
            other => {
                if vk.is_some() {
                    return None;
                }
                vk = Some(parse_vk_code(other)?);
            }
        }
    }

    vk.map(|code| (modifiers, code))
}

fn parse_vk_code(token: &str) -> Option<u32> {
    if let Some(rest) = token.strip_prefix('F') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            let num: u32 = rest.parse().ok()?;
            if (1..=24).contains(&num) {
                return Some(0x70 + (num - 1));
            }
        }
    }

    if token.len() == 1 {
        let b = token.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b as u32);
        }
    }

    match token {
        "SPACE" => Some(0x20),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" => Some(0x2C),
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "LEFT" => Some(0x25),
        "UP" => Some(0x26),
        "RIGHT" => Some(0x27),
        "DOWN" => Some(0x28),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_values() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.capture_hotkey, "F1");
        assert_eq!(cfg.scroll_hotkey, "F2");
        assert_eq!(cfg.pin_hotkey, "F3");
        assert_eq!(cfg.default_save_format, "png");
        assert_eq!(cfg.jpeg_quality, 92);
        assert_eq!(cfg.default_color, "#FF3B30");
        assert!((cfg.default_stroke_width - 3.0).abs() < 1e-6);
        assert!((cfg.default_font_size - 18.0).abs() < 1e-6);
        assert_eq!(cfg.mosaic_block_size, 10);
        assert!((cfg.pin_zoom_step - 0.1).abs() < 1e-6);
        assert!((cfg.pin_opacity_step - 0.1).abs() < 1e-6);
        assert_eq!(cfg.ocr_language, "auto");
        assert_eq!(cfg.translate_target_lang, "auto");
        assert_eq!(cfg.translate_api_url, "");
        assert_eq!(cfg.translate_api_key, "");
        assert_eq!(cfg.scroll_max_frames, 30);
        assert_eq!(cfg.scroll_delay_ms, 260);
        assert_eq!(cfg.update_repo, "sunshineBoy-code/hg-prism");
        assert_eq!(cfg.update_manifest_url, "");
        assert!(cfg.auto_check_updates);
    }

    #[test]
    fn config_roundtrip_and_partial_toml() {
        let cfg = AppConfig {
            capture_hotkey: "Ctrl+Shift+A".to_string(),
            scroll_hotkey: "Alt+F2".to_string(),
            jpeg_quality: 85,
            ocr_language: "zh-Hans-CN".to_string(),
            translate_target_lang: "en".to_string(),
            translate_api_url: "https://api.example.com/v1/chat/completions".to_string(),
            translate_api_key: "secret-key".to_string(),
            scroll_max_frames: 45,
            scroll_delay_ms: 320,
            update_repo: "owner/jietu".to_string(),
            update_manifest_url: "https://example.com/jietu/latest.json".to_string(),
            auto_check_updates: false,
            ..Default::default()
        };

        let dir = std::env::temp_dir().join("jietu_config_test");
        let path = dir.join("config.toml");
        cfg.save_to_path(&path).expect("save config");

        let loaded = AppConfig::load_from_path(&path);
        assert_eq!(loaded, cfg);

        // Partial legacy TOML should keep defaults for omitted fields including v1.0.0 updater settings
        fs::write(&path, "capture_hotkey = \"F4\"\npin_hotkey = \"F5\"\n").expect("write partial");
        let partial = AppConfig::load_from_path(&path);
        assert_eq!(partial.capture_hotkey, "F4");
        assert_eq!(partial.scroll_hotkey, "F2");
        assert_eq!(partial.pin_hotkey, "F5");
        assert_eq!(partial.jpeg_quality, 92);
        assert_eq!(partial.ocr_language, "auto");
        assert_eq!(partial.translate_target_lang, "auto");
        assert_eq!(partial.translate_api_url, "");
        assert_eq!(partial.translate_api_key, "");
        assert_eq!(partial.scroll_max_frames, 30);
        assert_eq!(partial.scroll_delay_ms, 260);
        assert_eq!(partial.update_repo, "sunshineBoy-code/hg-prism");
        assert_eq!(partial.update_manifest_url, "");
        assert!(partial.auto_check_updates);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_hotkey_valid_and_invalid() {
        assert_eq!(parse_hotkey("F1"), Some((0, 0x70)));
        assert_eq!(parse_hotkey("F3"), Some((0, 0x72)));
        assert_eq!(parse_hotkey("f12"), Some((0, 0x7B)));
        assert_eq!(
            parse_hotkey("Ctrl+Shift+A"),
            Some((MOD_CONTROL | MOD_SHIFT, b'A' as u32))
        );
        assert_eq!(
            parse_hotkey("  alt + win + 5 "),
            Some((MOD_ALT | MOD_WIN, b'5' as u32))
        );
        assert_eq!(parse_hotkey("Ctrl+PrintScreen"), Some((MOD_CONTROL, 0x2C)));

        assert_eq!(parse_hotkey(""), None);
        assert_eq!(parse_hotkey("Ctrl+Shift"), None);
        assert_eq!(parse_hotkey("Ctrl+A+B"), None);
        assert_eq!(parse_hotkey("F25"), None);
        assert_eq!(parse_hotkey("Ctrl++A"), None);
        assert_eq!(parse_hotkey("UnknownKey"), None);
    }

    #[test]
    fn config_path_ends_with_jietu_config_toml() {
        let path = config_path();
        assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("config.toml"));
        assert_eq!(
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str()),
            Some("jietu")
        );
    }
}
