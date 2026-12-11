// settings.json in the config dir (0600 on unix). The api key is only kept
// with "remember me".

use crate::api::DEFAULT_BASE_URL;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub base_url: String,
    pub dark: bool,
    pub seed: [u8; 3],
    pub remember: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    /// last few files, newest first
    pub recent: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.into(),
            dark: true,
            seed: [0x3F, 0x51, 0xB5],
            remember: false,
            api_key: String::new(),
            recent: vec![],
        }
    }
}

pub fn dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("co", "1claw", "claw-plan").map(|d| d.config_dir().to_path_buf())
}

impl Settings {
    pub fn load() -> Self {
        dir().and_then(|d| std::fs::read_to_string(d.join("settings.json")).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(d) = dir() else { return };
        let _ = std::fs::create_dir_all(&d);
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = crate::cli::write_private(&d.join("settings.json"), &s);
        }
    }

    pub fn remember_file(&mut self, p: &std::path::Path) {
        let s = p.display().to_string();
        self.recent.retain(|r| *r != s);
        self.recent.insert(0, s);
        self.recent.truncate(8);
        self.save();
    }
}

/// ~/... instead of the full home path, for anything shown on screen
pub fn pretty(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    match directories::BaseDirs::new().map(|b| b.home_dir().display().to_string()) {
        Some(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

pub fn expand(s: &str) -> PathBuf {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('~')
        && let Some(b) = directories::BaseDirs::new()
    {
        return PathBuf::from(format!("{}{}", b.home_dir().display(), rest));
    }
    PathBuf::from(s)
}
