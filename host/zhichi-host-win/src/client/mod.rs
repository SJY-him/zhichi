pub mod audio;
pub mod files;
pub mod input;
pub mod session;
pub mod sps;
pub mod video;
pub mod window;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientConnectConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_secret")]
    pub secret: String,
    #[serde(default = "default_fps")]
    pub fps: u8,
    #[serde(default = "default_bitrate_kbps")]
    pub bitrate_kbps: u32,
    #[serde(default = "default_true")]
    pub swap_ctrl_cmd: bool,
    #[serde(default = "default_true")]
    pub audio_enabled: bool,
    #[serde(default = "default_sharpness")]
    pub sharpness: f32,
}

fn default_port() -> u16 {
    21980
}
fn default_secret() -> String {
    "zhichi-change-me".to_string()
}
fn default_fps() -> u8 {
    120
}
fn default_bitrate_kbps() -> u32 {
    80_000
}
fn default_true() -> bool {
    true
}
fn default_sharpness() -> f32 {
    0.45
}

impl Default for ClientConnectConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_port(),
            secret: default_secret(),
            fps: default_fps(),
            bitrate_kbps: default_bitrate_kbps(),
            swap_ctrl_cmd: true,
            audio_enabled: true,
            sharpness: default_sharpness(),
        }
    }
}

impl ClientConnectConfig {
    pub fn config_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("zhichi-client.toml")))
            .unwrap_or_else(|| PathBuf::from("zhichi-client.toml"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| toml::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }

    /// Parses "host" or "host:port" into `(host, port)`.
    pub fn parse_address(input: &str, fallback_port: u16) -> (String, u16) {
        let trimmed = input.trim();
        if let Some((h, p)) = trimmed.rsplit_once(':') {
            if !h.contains(':') {
                if let Ok(port) = p.parse::<u16>() {
                    if port > 0 {
                        return (h.trim().to_string(), port);
                    }
                }
            }
        }
        (trimmed.to_string(), fallback_port)
    }

    pub fn display_address(&self) -> String {
        if self.host.is_empty() {
            String::new()
        } else if self.port == 21980 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Spawns a dedicated interactive remote viewer window on a background thread.
pub fn spawn_remote_viewer(cfg: ClientConnectConfig) {
    let _ = std::thread::Builder::new()
        .name("zhichi-client-ui".into())
        .spawn(move || {
            if let Err(e) = window::run_viewer_window(cfg) {
                log::warn!("Remote viewer exited with error: {e:#}");
            }
        });
}
