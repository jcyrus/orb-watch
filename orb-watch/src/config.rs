use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/orb-watch.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub display: DisplayConfig,
    pub audio: AudioConfig,
    pub ai: AiConfig,
    pub translator: TranslatorConfig,
    pub idle: IdleConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    pub enabled: bool,
    pub radio_sleep_secs: u64,
    pub suspend_enabled: bool,
    pub suspend_secs: u64,
    pub suspend_full_pd_off: bool,
    pub update_mode_timeout_secs: u64,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            radio_sleep_secs: 90,
            suspend_enabled: false,
            suspend_secs: 180,
            suspend_full_pd_off: false,
            update_mode_timeout_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub wrist_sleep_secs: u64,
    pub wrist_brightness: u32,
    pub dock_brightness: u32,
    /// 0 = 0°, 1 = 90° CW (upright on Samsung wireless dock), 2 = 180°, 3 = 270°
    pub dock_rotation: u8,
    pub default_face: String,
    pub font_path: String,
    pub fallback_font_path: String,
    /// Medium-weight font for watchface numerals and labels (empty = use `font_path`).
    pub medium_font_path: String,
    /// Enable ultra-sparse Always-On Display (AOD) on the wrist (opt-in).
    pub aod_enabled: bool,
    /// Use experimental hardware 5-nit HLPM (`r800_hlpm=1`) instead of clean Doze-Suspend level 0.
    pub aod_hlpm: bool,
    /// Auto-disable Wrist AOD at or below this battery percentage.
    pub aod_min_battery_pct: u8,
    /// Enter `DOZE_SUSPEND` automatically when docked and dimmed (`dock_brightness <= 35`).
    pub dock_doze_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub speaker_volume: f32,
    pub audio_ctl: String,
    pub vad_rms_threshold: f32,
    pub vad_min_speech_ms: u32,
    pub vad_end_silence_ms: u32,
    pub vad_no_speech_timeout_ms: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    pub provider: String,
    pub api_key: String,
    pub model: String,
    pub voice: String,
    pub system_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguagePair {
    pub a: String,
    pub a_code: String,
    pub b: String,
    pub b_code: String,
}

impl LanguagePair {
    pub fn new(
        a: impl Into<String>,
        a_code: impl Into<String>,
        b: impl Into<String>,
        b_code: impl Into<String>,
    ) -> Self {
        Self {
            a: a.into(),
            a_code: a_code.into(),
            b: b.into(),
            b_code: b_code.into(),
        }
    }

    pub fn badge(&self) -> String {
        format!("{} <-> {}", self.a_code, self.b_code)
    }

    pub fn subtitle(&self) -> String {
        format!("{} / {}", self.a, self.b)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TranslatorConfig {
    pub pairs: Vec<LanguagePair>,
    pub speak_output: bool,
    pub text_model: String,
    pub temperature: Option<f32>,
    pub live_temperature: Option<f32>,
    pub silence_rms_threshold: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            display: DisplayConfig::default(),
            audio: AudioConfig::default(),
            ai: AiConfig::default(),
            translator: TranslatorConfig::default(),
            idle: IdleConfig::default(),
        }
    }
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            wrist_sleep_secs: 10,
            wrist_brightness: 110,
            dock_brightness: 28,
            dock_rotation: 1,
            default_face: "digital".to_string(),
            font_path: "/etc/orb-watch/font.ttf".to_string(),
            fallback_font_path: "/etc/orb-watch/font-fallback.ttf".to_string(),
            medium_font_path: "/usr/share/fonts/inter/Inter-Medium.otf".to_string(),
            aod_enabled: false,
            aod_hlpm: false,
            aod_min_battery_pct: 15,
            dock_doze_enabled: true,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            speaker_volume: 0.85,
            audio_ctl: "/usr/local/bin/audio-ctl.sh".to_string(),
            vad_rms_threshold: 0.008,
            vad_min_speech_ms: 200,
            vad_end_silence_ms: 950,
            vad_no_speech_timeout_ms: 7000,
        }
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: "gemini_live".to_string(),
            api_key: String::new(),
            model: "models/gemini-3.8-live".to_string(),
            voice: "Aoede".to_string(),
            system_prompt: "You are orb-watch, a concise wrist and desk voice assistant. Answer clearly in 1-2 short spoken sentences.".to_string(),
        }
    }
}

pub fn default_language_pairs() -> Vec<LanguagePair> {
    vec![
        LanguagePair::new("English", "EN", "Vietnamese", "VI"),
        LanguagePair::new("English", "EN", "Chinese", "ZH"),
    ]
}

impl Default for TranslatorConfig {
    fn default() -> Self {
        Self {
            pairs: default_language_pairs(),
            speak_output: true,
            text_model: "models/gemini-2.5-flash-lite".to_string(),
            temperature: Some(0.2),
            live_temperature: None,
            silence_rms_threshold: 0.008,
        }
    }
}

impl Config {
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(raw)?;
        if cfg.translator.pairs.is_empty() {
            cfg.translator.pairs = default_language_pairs();
        }
        Ok(cfg)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        if !p.exists() {
            eprintln!("[config] {} not found; using built-in defaults", p.display());
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(p)
            .with_context(|| format!("reading config {}", p.display()))?;
        Self::from_toml_str(&raw).with_context(|| format!("parsing TOML {}", p.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_toml_gets_default_translator_pairs() {
        let legacy = r#"
[display]
wrist_sleep_secs = 12

[ai]
api_key = "test-key"
"#;
        let cfg = Config::from_toml_str(legacy).expect("parse legacy config");
        assert_eq!(cfg.display.wrist_sleep_secs, 12);
        assert_eq!(
            cfg.display.fallback_font_path,
            "/etc/orb-watch/font-fallback.ttf"
        );
        assert_eq!(cfg.translator.pairs.len(), 2);
        assert_eq!(cfg.translator.pairs[0].badge(), "EN <-> VI");
        assert_eq!(cfg.translator.pairs[1].badge(), "EN <-> ZH");
        assert!(cfg.translator.speak_output);
        assert_eq!(cfg.translator.text_model, "models/gemini-2.5-flash-lite");
    }

    #[test]
    fn empty_pairs_falls_back_to_defaults() {
        let raw = r#"
[translator]
pairs = []
speak_output = false
"#;
        let cfg = Config::from_toml_str(raw).expect("parse empty pairs");
        assert!(!cfg.translator.speak_output);
        assert_eq!(cfg.translator.pairs.len(), 2);
        assert_eq!(cfg.translator.pairs[0].subtitle(), "English / Vietnamese");
    }

    #[test]
    fn audio_vad_fields_default_on_legacy_and_parse_overrides() {
        let legacy = r#"
[audio]
speaker_volume = 0.75
"#;
        let cfg = Config::from_toml_str(legacy).expect("parse legacy audio");
        assert_eq!(cfg.audio.speaker_volume, 0.75);
        assert_eq!(cfg.audio.vad_rms_threshold, 0.008);
        assert_eq!(cfg.audio.vad_min_speech_ms, 200);
        assert_eq!(cfg.audio.vad_end_silence_ms, 950);
        assert_eq!(cfg.audio.vad_no_speech_timeout_ms, 7000);

        let custom = r#"
[audio]
vad_rms_threshold = 0.012
vad_min_speech_ms = 240
vad_end_silence_ms = 800
vad_no_speech_timeout_ms = 5000
"#;
        let cfg2 = Config::from_toml_str(custom).expect("parse custom vad");
        assert_eq!(cfg2.audio.vad_rms_threshold, 0.012);
        assert_eq!(cfg2.audio.vad_min_speech_ms, 240);
        assert_eq!(cfg2.audio.vad_end_silence_ms, 800);
        assert_eq!(cfg2.audio.vad_no_speech_timeout_ms, 5000);
    }

    #[test]
    fn idle_config_defaults_on_legacy_and_parses_overrides() {
        let legacy = r#"
[display]
wrist_sleep_secs = 10
"#;
        let cfg = Config::from_toml_str(legacy).expect("parse legacy idle");
        assert!(cfg.idle.enabled);
        assert_eq!(cfg.idle.radio_sleep_secs, 90);
        assert!(!cfg.idle.suspend_enabled);
        assert_eq!(cfg.idle.suspend_secs, 180);
        assert!(!cfg.idle.suspend_full_pd_off);
        assert_eq!(cfg.idle.update_mode_timeout_secs, 900);

        let custom = r#"
[idle]
enabled = false
radio_sleep_secs = 45
suspend_enabled = true
suspend_secs = 120
suspend_full_pd_off = true
update_mode_timeout_secs = 600
"#;
        let cfg2 = Config::from_toml_str(custom).expect("parse custom idle");
        assert!(!cfg2.idle.enabled);
        assert_eq!(cfg2.idle.radio_sleep_secs, 45);
        assert!(cfg2.idle.suspend_enabled);
        assert_eq!(cfg2.idle.suspend_secs, 120);
        assert!(cfg2.idle.suspend_full_pd_off);
        assert_eq!(cfg2.idle.update_mode_timeout_secs, 600);
    }

    #[test]
    fn display_aod_fields_default_on_legacy_and_parse_overrides() {
        let legacy = r#"
[display]
wrist_sleep_secs = 12
"#;
        let cfg = Config::from_toml_str(legacy).expect("parse legacy display");
        assert!(!cfg.display.aod_enabled);
        assert!(!cfg.display.aod_hlpm);
        assert_eq!(cfg.display.aod_min_battery_pct, 15);
        assert!(cfg.display.dock_doze_enabled);

        let custom = r#"
[display]
aod_enabled = true
aod_hlpm = true
aod_min_battery_pct = 20
dock_doze_enabled = false
"#;
        let cfg2 = Config::from_toml_str(custom).expect("parse custom display aod");
        assert!(cfg2.display.aod_enabled);
        assert!(cfg2.display.aod_hlpm);
        assert_eq!(cfg2.display.aod_min_battery_pct, 20);
        assert!(!cfg2.display.dock_doze_enabled);
    }
}
