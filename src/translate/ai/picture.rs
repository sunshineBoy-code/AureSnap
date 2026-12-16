//! Image operations use selection-local pixel coordinates. Never pass dialog history here.
use crate::{
    config::AppConfig,
    ocr,
    translate::{self, TARGET_LANGUAGES},
    types::{CapturedImage, RectI},
};
use serde::Deserialize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Operation {
    Redact,
    Translate(&'static str),
}

pub(crate) enum Analysis {
    Masks(Vec<RectI>),
    Translations(Vec<(RectI, String)>),
}

const MAX_REGIONS: usize = 256;

pub(crate) fn analyze(
    cfg: &AppConfig,
    image: &CapturedImage,
    job: Operation,
    vision: bool,
) -> Result<Analysis, String> {
    let bounds = RectI::from_xywh(0, 0, image.width as i32, image.height as i32);
    if vision {
        let task = match job {
            Operation::Redact => String::from(
                r#"找出全部隐私区域，包括人脸、聊天头像、昵称、姓名、电话、邮箱、详细地址、证件号、银行卡、账号、密码、验证码、密钥、二维码和条形码。每个框完整包住一项，不输出任何原文。格式 {"regions":[{"bbox":[50,100,380,160]}]}。"#,
            ),
            Operation::Translate(code) => {
                let target = if code == "auto" {
                    "根据主要语言自动选定目标语言，中文译成英语，其余译成简体中文"
                } else {
                    TARGET_LANGUAGES
                        .iter()
                        .find(|l| l.0 == code)
                        .ok_or("目标语言无效")?
                        .1
                };
                format!(
                    r#"把图中自然语言翻译成目标语言（{target}）。按原排版逐行或逐个独立文本块输出，框紧贴原文，不能跨栏或重叠。译文简洁，保留数字与符号。跳过无需翻译的内容。格式 {{"regions":[{{"bbox":[50,100,380,160],"translation":"译文"}}]}}。"#
                )
            }
        };
        let instructions = format!(
            r#"{task} 只返回 JSON。没有匹配项则返回 {{"regions":[]}}。bbox 顺序为 [左,上,右,下]，原点在图片左上，右下是 [1000,1000]，横纵坐标各自按图片宽高归一化为 0 到 1000 的整数。示例坐标不能照抄。"#
        );
        let answer = super::request_image(cfg, image, &instructions, "请处理当前图片。", &[])?;
        return parse(&answer, job, bounds);
    }

    let result = ocr::recognize_image_detailed(image, &cfg.ocr_language)?;
    let mut lines = Vec::new();
    for line in result.lines {
        let rect = RectI::new(
            line.x.floor() as i32,
            line.y.floor() as i32,
            (line.x + line.w).ceil() as i32,
            (line.y + line.h).ceil() as i32,
        )
        .intersect(&bounds);
        if !rect.is_empty() && !line.text.trim().is_empty() {
            lines.push((rect, line.text));
        }
    }
    match job {
        Operation::Redact => Ok(Analysis::Masks(
            lines
                .into_iter()
                .filter(|(_, text)| sensitive(text))
                .map(|(rect, _)| padded(rect, bounds, 3))
                .collect(),
        )),
        Operation::Translate(code) => {
            if lines.is_empty() {
                return Err("未识别到文字。请检查本机 OCR 语言或改用视觉模型。".into());
            }
            if lines.len() > MAX_REGIONS {
                return Err("文字行数过多，请缩小选区。".into());
            }
            // Windows OCR fits glyphs tightly and sometimes excludes antialiased edges.
            // Share the gap between neighbouring labels so padding cannot erase a neighbour.
            let boxes: Vec<_> = lines.iter().map(|(r, _)| *r).collect();
            for (rect, _) in &mut lines {
                *rect = text_area(*rect, bounds, &boxes);
            }
            let source = lines
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let translated = translate::translate_text(&source, cfg, Some(code))?;
            align(lines, &translated.translated_text)
        }
    }
}

fn align(lines: Vec<(RectI, String)>, answer: &str) -> Result<Analysis, String> {
    let values: Vec<_> = answer.lines().map(str::trim).collect();
    if lines.len() != values.len() || values.iter().any(|s| !valid_translation(s)) {
        return Err("译文与原图行数或内容不匹配，未覆盖原图。请缩小选区或改用视觉模型。".into());
    }
    Ok(Analysis::Translations(
        lines
            .into_iter()
            .zip(values)
            .map(|((rect, _), text)| (rect, text.to_owned()))
            .collect(),
    ))
}

fn valid_translation(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 4096 && !text.contains('\0')
}

fn padded(r: RectI, bounds: RectI, pad: i32) -> RectI {
    RectI::new(r.left - pad, r.top - pad, r.right + pad, r.bottom + pad).intersect(&bounds)
}

fn text_area(r: RectI, bounds: RectI, boxes: &[RectI]) -> RectI {
    let mut area = padded(r, bounds, (r.height() / 8).clamp(2, 5));
    for other in boxes {
        if other.left < r.right && other.right > r.left {
            if other.bottom <= r.top {
                area.top = area.top.max((other.bottom + r.top) / 2);
            } else if other.top >= r.bottom {
                area.bottom = area.bottom.min((other.top + r.bottom) / 2);
            }
        }
        if other.top < r.bottom && other.bottom > r.top {
            if other.right <= r.left {
                area.left = area.left.max((other.right + r.left) / 2);
            } else if other.left >= r.right {
                area.right = area.right.min((other.left + r.right) / 2);
            }
        }
    }
    area
}

// Local OCR is deliberately conservative: mask the complete line, including split digits.
fn sensitive(text: &str) -> bool {
    let line: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
        .replace('＠', "@");
    let keywords = [
        "姓名",
        "昵称",
        "收件人",
        "收货人",
        "地址",
        "身份证",
        "护照",
        "账号",
        "帐号",
        "银行卡",
        "手机号",
        "电话",
        "邮箱",
        "邮件地址",
        "密码",
        "验证码",
        "密钥",
        "微信号",
        "password",
        "passcode",
        "api_key",
        "apikey",
        "authorization:",
        "token:",
        "token=",
        "sk-",
        "address:",
        "phone:",
        "email:",
        "e-mail:",
    ];
    // OCR can replace the period in a domain with a space. Handles are also sensitive.
    if keywords.iter().any(|k| line.contains(k))
        || line
            .split_once('@')
            .is_some_and(|(_, host)| !host.is_empty())
    {
        return true;
    }
    let mut digits = 0;
    for c in line.chars() {
        if c.is_ascii_digit() || ('０'..='９').contains(&c) {
            digits += 1;
            if digits >= 7 {
                return true;
            }
        } else if !matches!(c, '-' | '(' | ')' | '（' | '）' | '−') {
            digits = 0;
        }
    }
    false
}

#[derive(Deserialize)]
struct Response {
    regions: Vec<Region>,
}

#[derive(Deserialize)]
struct Region {
    bbox: [u16; 4],
    translation: Option<String>,
}

fn parse(raw: &str, job: Operation, bounds: RectI) -> Result<Analysis, String> {
    let raw = raw.trim();
    let json = raw
        .strip_prefix("```json")
        .or_else(|| raw.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(raw);
    let response: Response = serde_json::from_str(json.trim())
        .map_err(|_| "视觉模型未返回有效的区域数据，请换用支持定位的模型或本机识别。")?;
    if response.regions.len() > MAX_REGIONS {
        return Err("区域数量过多，请缩小选区。".into());
    }
    let mut masks = Vec::new();
    let mut translations = Vec::new();
    for region in response.regions {
        let [l, t, r, b] = region.bbox.map(i32::from);
        if r > 1000 || b > 1000 || r <= l || b <= t {
            return Err("视觉模型返回了越界或空白区域，已停止处理。".into());
        }
        let rect = RectI::new(
            l * bounds.width() / 1000,
            t * bounds.height() / 1000,
            (r * bounds.width() + 999) / 1000,
            (b * bounds.height() + 999) / 1000,
        );
        match job {
            Operation::Redact => {
                let pad = (rect.height() / 10).clamp(2, 12);
                masks.push(padded(rect, bounds, pad));
            }
            Operation::Translate(_) => {
                let text = region
                    .translation
                    .filter(|s| valid_translation(s))
                    .ok_or("模型返回的译文不完整，未覆盖原图。")?;
                translations.push((rect, text));
            }
        }
    }
    match job {
        Operation::Redact => Ok(Analysis::Masks(masks)),
        Operation::Translate(_) if translations.is_empty() => {
            Err("没有识别到需要翻译的文字。".into())
        }
        Operation::Translate(_) => Ok(Analysis::Translations(translations)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_privacy_rows() {
        for value in [
            "138 1234 5678",
            "a @ b.com",
            "user@example com",
            "Email: user©example.com",
            "地址：上海市",
            "昵称：小青",
            "验证码 4352",
            "ID １１０１０５１９９９",
            "API_KEY=test",
        ] {
            assert!(sensitive(value), "{value}");
        }
        assert!(!sensitive("会议时间 10:25"));
    }
    #[test]
    fn adjacent_lines_share_padding_and_stay_in_bounds() {
        let bounds = RectI::new(0, 0, 100, 60);
        let lines = [RectI::new(0, 0, 90, 26), RectI::new(3, 29, 100, 60)];
        let top = text_area(lines[0], bounds, &lines);
        let bottom = text_area(lines[1], bounds, &lines);
        assert_eq!(top, RectI::new(0, 0, 93, 27));
        assert_eq!(bottom, RectI::new(0, 27, 100, 60));
    }
    #[test]
    fn check_all_boxes_before_rendering() {
        let bounds = RectI::new(0, 0, 501, 257);
        let reply = r#"{"regions":[{"bbox":[0,0,500,500]}]}"#;
        let Ok(Analysis::Masks(boxes)) = parse(reply, Operation::Redact, bounds) else {
            panic!()
        };
        assert_eq!(boxes, [RectI::new(0, 0, 263, 141)]);
        assert!(parse(reply, Operation::Translate("en"), bounds).is_err());
        for bbox in ["[0,0,1001,1000]", "[1,2,1,3]", "[-1,1,2,3]", "[0,2,10,1]"] {
            let bad = format!(r#"{{"regions":[{{"bbox":[0,0,50,50]}},{{"bbox":{bbox}}}]}}"#);
            assert!(parse(&bad, Operation::Redact, bounds).is_err());
        }
        assert!(align(vec![(bounds, "A".into()), (bounds, "B".into())], "混合译文").is_err());
    }
}
