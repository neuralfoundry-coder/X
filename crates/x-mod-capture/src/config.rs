//! `[capture]` 설정 (specs/08 §6). 틀린 값은 그 항목만 기본값으로 되돌린다.

use std::collections::BTreeMap;

use serde::Deserialize;
use x_core::args::parse_duration;
use x_viewmodel::capture_select::{ColorFormat, Ratio};

use crate::annot::RedactStyle;
use crate::image::Format;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Copy,
    Save,
    Editor,
    Thumbnail,
    Pin,
}

impl After {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "copy" => Self::Copy,
            "save" => Self::Save,
            "editor" => Self::Editor,
            "thumbnail" => Self::Thumbnail,
            "pin" => Self::Pin,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Off,
    Window,
    Element,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureConfig {
    pub after: Vec<After>,
    pub save_dir: String,
    pub name_template: String,
    pub format: Format,
    pub quality: u8,
    pub native_scale: bool,
    pub shutter_sound: bool,

    pub adjust: bool,
    pub freeze: bool,
    pub magnifier: bool,
    pub snap: Snap,
    pub color_format: ColorFormat,
    pub ratios: Vec<String>,

    pub cursor: bool,
    pub window_shadow: bool,
    pub desktop_icons: bool,
    pub pins: bool,

    pub thumb_corner: String,
    /// 0이면 스스로 닫지 않는다.
    pub thumb_timeout_s: u64,

    pub record: RecordConfig,

    pub ocr_languages: Vec<String>,
    pub merge_lines: bool,

    pub history: bool,
    pub retention_days: u32,
    pub max_size_mb: u64,

    pub suggest: bool,
    pub patterns: Vec<String>,
    pub custom_patterns: Vec<String>,
    pub redact_style: RedactStyle,
    pub discard_original: bool,

    pub targets: Vec<Target>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordConfig {
    pub gif: bool,
    pub hevc: bool,
    pub fps: u32,
    pub native_scale: bool,
    pub gif_fps: u32,
    pub gif_max_width: u32,
    pub system_audio: bool,
    pub microphone: bool,
    pub cursor: bool,
    pub countdown_s: u32,
    pub show_clicks: bool,
    pub show_keys: bool,
    pub webcam: bool,
    pub webcam_rounded: bool,
    pub webcam_corner: String,
    pub webcam_size: f64,
    pub webcam_mirror: bool,
}

/// 업로드 대상 (FR-CAP-080, 081). 비밀 값은 없고 비밀 저장소 항목 이름만 있다.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Target {
    pub id: String,
    pub kind: String,
    pub secret: String,
    // http
    pub method: String,
    pub url: String,
    pub body: String,
    pub file_field: String,
    pub headers: BTreeMap<String, String>,
    pub response_url: String,
    // s3
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub key_template: String,
    pub url_template: String,
    // webdav
    pub path_template: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawUpload {
    targets: Vec<toml::Value>,
}

struct Reader<'a>(&'a toml::Value);

impl Reader<'_> {
    fn at(&self, path: &str) -> Option<&toml::Value> {
        path.split('.').try_fold(self.0, |v, k| v.get(k))
    }
    fn bool(&self, path: &str, default: bool) -> bool {
        self.at(path).and_then(toml::Value::as_bool).unwrap_or(default)
    }
    fn int(&self, path: &str, lo: i64, hi: i64, default: i64) -> i64 {
        self.at(path).and_then(toml::Value::as_integer).filter(|v| (lo..=hi).contains(v)).unwrap_or(default)
    }
    fn str(&self, path: &str, default: &str) -> String {
        self.at(path).and_then(toml::Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or(default).to_string()
    }
    fn one_of(&self, path: &str, allowed: &[&str]) -> String {
        let v = self.str(path, allowed[0]);
        if allowed.contains(&v.as_str()) { v } else { allowed[0].to_string() }
    }
    fn list(&self, path: &str, default: &[&str]) -> Vec<String> {
        match self.at(path).and_then(toml::Value::as_array) {
            Some(a) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            None => default.iter().map(|s| s.to_string()).collect(),
        }
    }
    fn secs(&self, path: &str, lo: i64, hi: i64, default: i64) -> i64 {
        self.at(path)
            .and_then(toml::Value::as_str)
            .and_then(parse_duration)
            .filter(|s| (lo..=hi).contains(s))
            .unwrap_or(default)
    }
}

impl CaptureConfig {
    pub fn from_toml(v: &toml::Value) -> Self {
        let r = Reader(v);
        let timeout = r.secs("thumbnail.timeout", 0, 60, 6);
        let targets = v
            .get("upload")
            .and_then(|u| u.clone().try_into::<RawUpload>().ok())
            .unwrap_or_default()
            .targets
            .into_iter()
            .filter_map(|t| t.try_into::<Target>().ok())
            .filter(|t| !t.id.is_empty() && ["s3", "webdav", "http"].contains(&t.kind.as_str()))
            .collect();
        Self {
            after: r.list("after_capture", &["copy", "thumbnail"]).iter().filter_map(|s| After::parse(s)).collect(),
            save_dir: r.str("save_dir", "~/Pictures/Captures"),
            name_template: r.str("name_template", "X {date} {time}"),
            format: Format::parse(&r.str("format", "png")).unwrap_or_default(),
            quality: r.int("quality", 1, 100, 90) as u8,
            native_scale: r.str("scale", "native") != "1x",
            shutter_sound: r.bool("shutter_sound", false),

            adjust: r.str("area.confirm", "release") == "adjust",
            freeze: r.bool("area.freeze", false),
            magnifier: r.bool("area.magnifier", true),
            snap: match r.str("area.snap", "window").as_str() {
                "off" => Snap::Off,
                "element" => Snap::Element,
                _ => Snap::Window,
            },
            color_format: ColorFormat::parse(&r.str("area.color_format", "hex")).unwrap_or_default(),
            // 첫 칸은 언제나 "자유"다.
            ratios: std::iter::once("free".to_string())
                .chain(
                    r.list("area.ratios", &["1:1", "4:3", "16:9", "1280x720"])
                        .into_iter()
                        .filter(|s| s != "free" && Ratio::parse(s).is_some()),
                )
                .collect(),

            cursor: r.bool("include.cursor", false),
            window_shadow: r.bool("include.window_shadow", true),
            desktop_icons: r.bool("include.desktop_icons", true),
            pins: r.bool("include.pins", true),

            thumb_corner: r.one_of("thumbnail.corner", &["bottom-right", "bottom-left", "top-right", "top-left"]),
            thumb_timeout_s: if timeout == 1 { 2 } else { timeout as u64 },

            record: RecordConfig {
                gif: r.str("record.format", "mp4") == "gif",
                hevc: r.str("record.codec", "h264") == "hevc",
                fps: if r.int("record.fps", 1, 240, 60) == 30 { 30 } else { 60 },
                native_scale: r.str("record.scale", "native") != "1x",
                gif_fps: r.int("record.gif_fps", 10, 30, 15) as u32,
                gif_max_width: r.int("record.gif_max_width", 320, 3840, 960) as u32,
                system_audio: r.bool("record.system_audio", false),
                microphone: r.bool("record.microphone", false),
                cursor: r.bool("record.cursor", true),
                countdown_s: r.secs("record.countdown", 0, 10, 3) as u32,
                show_clicks: r.bool("record.show_clicks", false),
                show_keys: r.bool("record.show_keys", false),
                webcam: r.bool("record.webcam", false),
                webcam_rounded: r.str("record.webcam_shape", "circle") == "rounded",
                webcam_corner: r
                    .one_of("record.webcam_corner", &["bottom-right", "bottom-left", "top-right", "top-left"]),
                webcam_size: r.int("record.webcam_size", 10, 50, 25) as f64 / 100.0,
                webcam_mirror: r.bool("record.webcam_mirror", true),
            },

            ocr_languages: r.list("ocr.languages", &["ko", "en"]),
            merge_lines: r.bool("ocr.merge_lines", false),

            history: r.bool("history.enabled", true),
            retention_days: r.int("history.retention_days", 0, 36_500, 30) as u32,
            max_size_mb: r.int("history.max_size_mb", 64, 65_536, 1024) as u64,

            suggest: r.bool("redact.suggest", true),
            patterns: r.list("redact.patterns", &["email", "card", "phone", "api-key"]),
            custom_patterns: r.list("redact.custom", &[]),
            redact_style: match r.str("redact.style", "fill").as_str() {
                "pixelate" => RedactStyle::Pixelate,
                "blur" => RedactStyle::Blur,
                _ => RedactStyle::Fill,
            },
            discard_original: r.bool("redact.discard_original", false),

            targets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(s: &str) -> CaptureConfig {
        CaptureConfig::from_toml(&toml::from_str(s).unwrap())
    }

    #[test]
    fn defaults_match_the_spec() {
        let c = cfg("");
        assert_eq!(c.after, [After::Copy, After::Thumbnail]);
        assert_eq!((c.format, c.quality, c.thumb_timeout_s, c.retention_days), (Format::Png, 90, 6, 30));
        assert!(!c.cursor && c.record.cursor && c.pins && c.window_shadow);
        assert_eq!((c.record.fps, c.record.gif_fps, c.record.countdown_s), (60, 15, 3));
        assert_eq!(c.ratios[0], "free");
        assert_eq!(c.ocr_languages, ["ko", "en"]);
    }

    #[test]
    fn bad_values_fall_back_alone() {
        let c = cfg("quality = 900\nformat = \"bmp\"\nafter_capture = [\"copy\", \"nope\"]\n\
                     [thumbnail]\ncorner = \"middle\"\ntimeout = \"99m\"\n[record]\nfps = 30\ngif_fps = 5\n\
                     [area]\nratios = [\"2:1\", \"x\"]");
        assert_eq!(
            (c.quality, c.format, c.thumb_corner.as_str(), c.thumb_timeout_s),
            (90, Format::Png, "bottom-right", 6)
        );
        assert_eq!((c.record.fps, c.record.gif_fps), (30, 15));
        assert_eq!(c.after, [After::Copy]);
        assert_eq!(c.ratios, ["free", "2:1"]);
        assert_eq!(cfg("[thumbnail]\ntimeout = \"0s\"").thumb_timeout_s, 0);
    }

    #[test]
    fn fr_cap_081_targets_are_declarative() {
        let c = cfg("[[upload.targets]]\nid = \"a\"\nkind = \"http\"\nurl = \"https://x/\"\n\
                     headers = { Authorization = \"Bearer {secret}\" }\n\
                     [[upload.targets]]\nid = \"b\"\nkind = \"script\"\n[[upload.targets]]\nid = 3");
        assert_eq!(c.targets.len(), 1, "모르는 종류와 깨진 항목은 버린다");
        assert_eq!(c.targets[0].headers["Authorization"], "Bearer {secret}");
    }
}
