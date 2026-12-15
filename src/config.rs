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
    pub ocr_hotkey: String,
    pub translate_hotkey: String,
    pub overlay_scroll_hotkey: String,
    pub copy_color_hotkey: String,
    pub overlay_copy_hotkey: String,
    pub overlay_save_hotkey: String,
    pub overlay_pin_hotkey: String,
    pub undo_hotkey: String,
    pub redo_hotkey: String,
    pub auto_save: bool,
    pub theme: String,
    pub capture_history: bool,
    pub restore_pins: bool,
    pub save_directory: String,
    pub capture_delay_secs: u32,
    pub default_save_format: String,
    pub jpeg_quality: u8,
    pub default_color: String,
    pub default_stroke_width: f32,
    pub default_font_size: f32,
    pub mosaic_block_size: u32,
    pub pin_zoom_step: f32,
    pub pin_opacity_step: f32,
    pub ocr_language: String,
    pub ai_ocr: bool,
    pub ocr_api_url: String,
    pub ocr_model: String,
    pub ocr_api_key: String,
    pub translate_model: String,
    pub translate_engine: String,
    pub translate_target_lang: String,
    pub translate_api_url: String,
    pub translate_api_key: String,
    pub deepl_api_key: String,
    pub scroll_max_frames: usize,
    pub scroll_delay_ms: u32,
    #[serde(deserialize_with = "deserialize_update_repo")]
    pub update_repo: String,
    pub update_manifest_url: String,
    pub auto_check_updates: bool,
}

const DEFAULT_UPDATE_REPO: &str = "sunshineBoy-code/AureSnap";

// Both startup and manual update checks deserialize config.toml.
fn deserialize_update_repo<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let repo = String::deserialize(de)?;
    let slug = repo.trim();
    if slug.eq_ignore_ascii_case("sunshineBoy-code/hg-prism")
        || slug.eq_ignore_ascii_case("sunshineBoy-code/hg-jietu")
    {
        Ok(DEFAULT_UPDATE_REPO.to_owned())
    } else {
        Ok(repo)
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            capture_hotkey: "F1".to_string(),
            scroll_hotkey: "F2".to_string(),
            pin_hotkey: "F3".to_string(),
            ocr_hotkey: "O".to_string(),
            translate_hotkey: "T".to_string(),
            overlay_scroll_hotkey: "L".to_string(),
            copy_color_hotkey: "C".to_string(),
            overlay_copy_hotkey: "Ctrl+C".to_string(),
            overlay_save_hotkey: "Ctrl+S".to_string(),
            overlay_pin_hotkey: "Ctrl+T".to_string(),
            undo_hotkey: "Ctrl+Z".to_string(),
            redo_hotkey: "Ctrl+Y".to_string(),
            auto_save: false,
            theme: "system".into(),
            capture_history: false,
            restore_pins: false,
            save_directory: String::new(),
            capture_delay_secs: 0,
            default_save_format: "png".to_string(),
            jpeg_quality: 92,
            default_color: "#FF3B30".to_string(),
            default_stroke_width: 3.0,
            default_font_size: 18.0,
            mosaic_block_size: 10,
            pin_zoom_step: 0.1,
            pin_opacity_step: 0.1,
            ocr_language: "auto".to_string(),
            ai_ocr: false,
            ocr_api_url: String::new(),
            ocr_model: "gpt-4o-mini".into(),
            ocr_api_key: String::new(),
            translate_model: "gpt-4o-mini".into(),
            translate_engine: "auto".to_string(),
            translate_target_lang: "auto".to_string(),
            translate_api_url: String::new(),
            translate_api_key: String::new(),
            deepl_api_key: String::new(),
            scroll_max_frames: 30,
            scroll_delay_ms: 260,
            update_repo: DEFAULT_UPDATE_REPO.to_string(),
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

pub(crate) mod secrets;

impl AppConfig {
    fn keys_mut(&mut self) -> [&mut String; 3] {
        [
            &mut self.ocr_api_key,
            &mut self.translate_api_key,
            &mut self.deepl_api_key,
        ]
    }

    pub fn load_at_startup() -> Result<Self, String> {
        let path = config_path();
        secrets::migrate(&path)?;
        Self::load_from_path(&path)
    }

    pub fn load() -> Result<Self, String> {
        Self::load_from_path(&config_path())
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("读取配置失败：{e}"))?;
        let mut cfg: Self =
            toml::from_str(&content).map_err(|_| "配置格式错误，请检查 config.toml".to_string())?;
        for key in cfg.keys_mut() {
            secrets::decrypt(key)?;
        }
        Ok(cfg)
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
        let mut disk = self.clone();
        for key in disk.keys_mut() {
            *key = secrets::encrypt(key)?;
        }
        let serialized = toml::to_string_pretty(&disk)
            .map_err(|e| format!("failed to serialize config: {e}"))?;
        crate::platform::atomic_write(path, serialized.as_bytes())
            .map_err(|e| format!("写入配置文件失败：{e}"))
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

/// Converts a Win32 modifier bitmask (`MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN`) and
/// virtual-key code into a canonical display string such as `"F1"`, `"Ctrl+Shift+A"`,
/// `"Alt+Q"`, `"O"`, or `"PrintScreen"`.
///
/// Rejects bare modifier keys (`VK_SHIFT`, `VK_CONTROL`, `VK_MENU`, `VK_LWIN`, `VK_RWIN`,
/// and their left/right variants) as well as standalone `VK_ESCAPE` so pressing a modifier
/// alone or Escape does not overwrite a recorded hotkey.
pub fn format_hotkey(modifiers: u32, vk: u32) -> Option<String> {
    let mods = modifiers & (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN);

    // Reject bare modifier keys and standalone Escape.
    match vk {
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5 => return None,
        0x1B if mods == 0 => return None,
        _ => {}
    }

    let key_name: String = match vk {
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x41..=0x5A | 0x30..=0x39 => (vk as u8 as char).to_string(),
        0x20 => "Space".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x1B => "Esc".to_string(),
        0x08 => "Backspace".to_string(),
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        _ => return None,
    };

    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if (mods & MOD_CONTROL) != 0 {
        parts.push("Ctrl");
    }
    if (mods & MOD_ALT) != 0 {
        parts.push("Alt");
    }
    if (mods & MOD_SHIFT) != 0 {
        parts.push("Shift");
    }
    if (mods & MOD_WIN) != 0 {
        parts.push("Win");
    }
    parts.push(&key_name);
    Some(parts.join("+"))
}

/// Checks whether a local key event (`vk` + Ctrl/Shift/Alt state) matches a hotkey `spec`.
///
/// `MOD_WIN` is ignored for local window keys unless explicitly required by `spec`
/// (in which case a local key event without `Win` does not match).
pub fn matches_hotkey(spec: &str, vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    let Some((mods, expected_vk)) = parse_hotkey(spec) else {
        return false;
    };
    if (mods & MOD_WIN) != 0 {
        return false;
    }
    expected_vk == vk
        && ((mods & MOD_CONTROL) != 0) == ctrl
        && ((mods & MOD_SHIFT) != 0) == shift
        && ((mods & MOD_ALT) != 0) == alt
}

/// Detects duplicate hotkeys within the global hotkey group and within the overlay/feature
/// hotkey group, returning `(label_a, label_b, canonical_spec)` for each conflicting pair.
pub fn find_hotkey_conflicts(cfg: &AppConfig) -> Vec<(String, String, String)> {
    let global_group: [(&str, &str); 3] = [
        ("极速截图", &cfg.capture_hotkey),
        ("滚动长截图", &cfg.scroll_hotkey),
        ("剪贴板贴图", &cfg.pin_hotkey),
    ];

    let feature_group: [(&str, &str); 9] = [
        ("OCR 文字识别", &cfg.ocr_hotkey),
        ("OCR 并翻译", &cfg.translate_hotkey),
        ("选区转长截图", &cfg.overlay_scroll_hotkey),
        ("复制像素色值", &cfg.copy_color_hotkey),
        ("复制截图", &cfg.overlay_copy_hotkey),
        ("保存截图", &cfg.overlay_save_hotkey),
        ("选区转为贴图", &cfg.overlay_pin_hotkey),
        ("标注撤销", &cfg.undo_hotkey),
        ("标注重做", &cfg.redo_hotkey),
    ];

    let mut conflicts = Vec::new();
    collect_group_conflicts(&global_group, &mut conflicts);
    collect_group_conflicts(&feature_group, &mut conflicts);
    conflicts
}

fn collect_group_conflicts(
    entries: &[(&str, &str)],
    out: &mut Vec<(String, String, String)>,
) {
    let parsed: Vec<Option<(u32, u32)>> = entries
        .iter()
        .map(|(_, spec)| parse_hotkey(spec))
        .collect();

    for i in 0..entries.len() {
        let Some((mods_i, vk_i)) = parsed[i] else {
            continue;
        };
        for j in (i + 1)..entries.len() {
            let Some((mods_j, vk_j)) = parsed[j] else {
                continue;
            };
            if mods_i == mods_j && vk_i == vk_j {
                let display = format_hotkey(mods_i, vk_i)
                    .unwrap_or_else(|| entries[i].1.trim().to_string());
                out.push((entries[i].0.to_string(), entries[j].0.to_string(), display));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_legacy_official_update_repos_are_migrated() {
        for (repo, expected) in [
            ("sunshineBoy-code/hg-prism", DEFAULT_UPDATE_REPO),
            (" SUNSHINEBOY-CODE/HG-JIETU ", DEFAULT_UPDATE_REPO),
            ("other/hg-prism", "other/hg-prism"),
            ("", ""),
        ] {
            let cfg: AppConfig = toml::from_str(&format!("update_repo = '{repo}'")).unwrap();
            assert_eq!(cfg.update_repo, expected);
        }
    }

    #[test]
    fn default_config_values() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.theme, "system");
        assert_eq!(cfg.capture_hotkey, "F1");
        assert_eq!(cfg.scroll_hotkey, "F2");
        assert_eq!(cfg.pin_hotkey, "F3");
        assert_eq!(cfg.ocr_hotkey, "O");
        assert_eq!(cfg.translate_hotkey, "T");
        assert_eq!(cfg.overlay_scroll_hotkey, "L");
        assert_eq!(cfg.copy_color_hotkey, "C");
        assert_eq!(cfg.overlay_copy_hotkey, "Ctrl+C");
        assert_eq!(cfg.overlay_save_hotkey, "Ctrl+S");
        assert_eq!(cfg.overlay_pin_hotkey, "Ctrl+T");
        assert_eq!(cfg.undo_hotkey, "Ctrl+Z");
        assert_eq!(cfg.redo_hotkey, "Ctrl+Y");
        assert_eq!(cfg.default_save_format, "png");
        assert_eq!(cfg.jpeg_quality, 92);
        assert_eq!(cfg.default_color, "#FF3B30");
        assert!((cfg.default_stroke_width - 3.0).abs() < 1e-6);
        assert!((cfg.default_font_size - 18.0).abs() < 1e-6);
        assert_eq!(cfg.mosaic_block_size, 10);
        assert!((cfg.pin_zoom_step - 0.1).abs() < 1e-6);
        assert!((cfg.pin_opacity_step - 0.1).abs() < 1e-6);
        assert_eq!(cfg.ocr_language, "auto");
        assert_eq!(cfg.translate_engine, "auto");
        assert_eq!(cfg.translate_target_lang, "auto");
        assert_eq!(cfg.translate_api_url, "");
        assert_eq!(cfg.translate_api_key, "");
        assert_eq!(cfg.deepl_api_key, "");
        assert_eq!(cfg.scroll_max_frames, 30);
        assert_eq!(cfg.scroll_delay_ms, 260);
        assert_eq!(cfg.update_repo, "sunshineBoy-code/AureSnap");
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
            translate_engine: "youdao".to_string(),
            translate_target_lang: "en".to_string(),
            translate_api_url: "https://api.example.com/v1/chat/completions".to_string(),
            translate_api_key: "secret-key".to_string(),
            deepl_api_key: "deepl-test-key:fx".to_string(),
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

        let loaded = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(loaded, cfg);
        fs::write(&path, "invalid = [").unwrap();
        assert!(AppConfig::load_from_path(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "invalid = [");
        assert!(AppConfig::load_from_path(&dir).is_err());

        // Partial legacy TOML should keep defaults for omitted fields including v1.0.0 updater settings
        fs::write(&path, "capture_hotkey = \"F4\"\npin_hotkey = \"F5\"\n").expect("write partial");
        let partial = AppConfig::load_from_path(&path).unwrap();
        assert!(!partial.auto_save);
        assert_eq!(partial.capture_delay_secs, 0);
        assert!(partial.save_directory.is_empty());
        assert_eq!(partial.capture_hotkey, "F4");
        assert_eq!(partial.scroll_hotkey, "F2");
        assert_eq!(partial.pin_hotkey, "F5");
        assert_eq!(partial.ocr_hotkey, "O");
        assert_eq!(partial.translate_hotkey, "T");
        assert_eq!(partial.overlay_scroll_hotkey, "L");
        assert_eq!(partial.copy_color_hotkey, "C");
        assert_eq!(partial.overlay_copy_hotkey, "Ctrl+C");
        assert_eq!(partial.overlay_save_hotkey, "Ctrl+S");
        assert_eq!(partial.overlay_pin_hotkey, "Ctrl+T");
        assert_eq!(partial.undo_hotkey, "Ctrl+Z");
        assert_eq!(partial.redo_hotkey, "Ctrl+Y");
        assert_eq!(partial.jpeg_quality, 92);
        assert_eq!(partial.ocr_language, "auto");
        assert_eq!(partial.translate_engine, "auto");
        assert_eq!(partial.translate_target_lang, "auto");
        assert_eq!(partial.translate_api_url, "");
        assert_eq!(partial.translate_api_key, "");
        assert_eq!(partial.deepl_api_key, "");
        assert_eq!(partial.scroll_max_frames, 30);
        assert_eq!(partial.scroll_delay_ms, 260);
        assert_eq!(partial.update_repo, "sunshineBoy-code/AureSnap");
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

    #[test]
    fn format_hotkey_roundtrips_with_parse_hotkey() {
        let cases: &[(u32, u32, &str)] = &[
            (0, 0x70, "F1"),
            (0, 0x7B, "F12"),
            (0, 0x87, "F24"),
            (0, b'O' as u32, "O"),
            (0, b'5' as u32, "5"),
            (MOD_CONTROL, b'C' as u32, "Ctrl+C"),
            (MOD_CONTROL | MOD_SHIFT, b'A' as u32, "Ctrl+Shift+A"),
            (MOD_ALT, b'Q' as u32, "Alt+Q"),
            (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN, 0x2C, "Ctrl+Alt+Shift+Win+PrintScreen"),
            (0, 0x20, "Space"),
            (0, 0x09, "Tab"),
            (0, 0x0D, "Enter"),
            (MOD_CONTROL, 0x1B, "Ctrl+Esc"),
            (0, 0x08, "Backspace"),
            (0, 0x2D, "Insert"),
            (0, 0x2E, "Delete"),
            (0, 0x24, "Home"),
            (0, 0x23, "End"),
            (0, 0x21, "PageUp"),
            (0, 0x22, "PageDown"),
            (0, 0x25, "Left"),
            (0, 0x26, "Up"),
            (0, 0x27, "Right"),
            (0, 0x28, "Down"),
        ];

        for &(mods, vk, expected) in cases {
            let formatted = format_hotkey(mods, vk).expect("expected valid hotkey");
            assert_eq!(formatted, expected);
            assert_eq!(parse_hotkey(&formatted), Some((mods, vk)));
        }

        // Bare modifiers and standalone Escape must be rejected.
        for &vk in &[0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
            assert_eq!(format_hotkey(0, vk), None);
            assert_eq!(format_hotkey(MOD_CONTROL, vk), None);
        }
        assert_eq!(format_hotkey(0, 0x1B), None);
        // Unsupported VK code must return None.
        assert_eq!(format_hotkey(0, 0xFF), None);
    }

    #[test]
    fn matches_hotkey_checks_exact_vk_and_modifiers() {
        assert!(matches_hotkey("O", b'O' as u32, false, false, false));
        assert!(!matches_hotkey("O", b'O' as u32, true, false, false));
        assert!(!matches_hotkey("O", b'O' as u32, false, true, false));
        assert!(!matches_hotkey("O", b'O' as u32, false, false, true));

        assert!(matches_hotkey("Ctrl+C", b'C' as u32, true, false, false));
        assert!(!matches_hotkey("Ctrl+C", b'C' as u32, false, false, false));
        assert!(!matches_hotkey("Ctrl+C", b'C' as u32, true, true, false));
        assert!(!matches_hotkey("Ctrl+C", b'S' as u32, true, false, false));

        assert!(matches_hotkey("ctrl + shift + alt + F5", 0x74, true, true, true));
        assert!(!matches_hotkey("Win+C", b'C' as u32, false, false, false));
        assert!(!matches_hotkey("InvalidKey", b'C' as u32, false, false, false));
    }

    #[test]
    fn find_hotkey_conflicts_detects_within_groups_only() {
        let default_cfg = AppConfig::default();
        assert!(find_hotkey_conflicts(&default_cfg).is_empty());

        // Same key across global group and feature group is allowed (no conflict).
        let cross_group = AppConfig {
            capture_hotkey: "F1".to_string(),
            ocr_hotkey: "F1".to_string(),
            ..Default::default()
        };
        assert!(find_hotkey_conflicts(&cross_group).is_empty());

        // Duplicate within global group (case-insensitive / canonicalized).
        let global_dup = AppConfig {
            capture_hotkey: "ctrl+shift+a".to_string(),
            pin_hotkey: "Shift+Ctrl+A".to_string(),
            ..Default::default()
        };
        let conflicts = find_hotkey_conflicts(&global_dup);
        assert_eq!(
            conflicts,
            vec![(
                "极速截图".to_string(),
                "剪贴板贴图".to_string(),
                "Ctrl+Shift+A".to_string()
            )]
        );

        // Duplicate within overlay/feature group.
        let feature_dup = AppConfig {
            ocr_hotkey: "Ctrl+C".to_string(),
            ..Default::default()
        };
        let conflicts = find_hotkey_conflicts(&feature_dup);
        assert_eq!(
            conflicts,
            vec![(
                "OCR 文字识别".to_string(),
                "复制截图".to_string(),
                "Ctrl+C".to_string()
            )]
        );
    }
}
