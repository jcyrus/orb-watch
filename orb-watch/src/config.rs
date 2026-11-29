use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/orb-watch.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub display: DisplayConfig,
    pub audio: AudioConfig,
    pub ai: AiConfig,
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
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub speaker_volume: f32,
    pub audio_ctl: String,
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

impl Default for Config {
    fn default() -> Self {
        Self {
            display: DisplayConfig::default(),
            audio: AudioConfig::default(),
            ai: AiConfig::default(),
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
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            speaker_volume: 0.85,
            audio_ctl: "/usr/local/bin/audio-ctl.sh".to_string(),
        }
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: "gemini_live".to_string(),
            api_key: String::new(),
            model: "models/gemini-2.5-flash-native-audio-preview-12-2025".to_string(),
            voice: "Aoede".to_string(),
            system_prompt: "You are orb-watch, a concise wrist and desk voice assistant. Answer clearly in 1-2 short spoken sentences.".to_string(),
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        if !p.exists() {
            eprintln!("[config] {} not found; using built-in defaults", p.display());
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(p)
            .with_context(|| format!("reading config {}", p.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("parsing TOML {}", p.display()))?;
        Ok(cfg)
    }
}
