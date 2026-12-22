use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use zhichi_host_core::HostConfig;

pub const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
pub const CHUNK_SIZE: usize = 64 * 1024;

/// Reuses the local host's configured `share_dir` from `zhichi-host.toml` (or `<exe_dir>\Share`).
pub fn local_share_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let cfg_path = exe_dir.join("zhichi-host.toml");
    if let Ok(cfg) = HostConfig::load_or_create(&cfg_path) {
        let trimmed = cfg.share_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    exe_dir.join("Share")
}

pub fn sanitize_filename(name: &str) -> Option<String> {
    if name.is_empty()
        || name.len() > 200
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        || name.to_ascii_lowercase().ends_with(".zhichi.part")
    {
        return None;
    }
    let base = name.split('.').next()?.trim_end().to_ascii_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    {
        return None;
    }
    Some(name.to_owned())
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub struct IncomingDownload {
    pub id: u32,
    part: PathBuf,
    file: Option<File>,
    pub name: String,
    pub size: u64,
    pub written: u64,
}

impl Drop for IncomingDownload {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.part.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.part);
        }
    }
}

impl IncomingDownload {
    pub fn start(dir: &Path, id: u32, raw_name: &str, size: u64) -> Result<Self> {
        let name = sanitize_filename(raw_name).context("文件名无效")?;
        ensure!(size <= MAX_FILE_SIZE, "文件超过 2 GiB");
        fs::create_dir_all(dir)?;
        let part = dir.join(format!(".dl-{id}.zhichi.part"));
        let _ = fs::remove_file(&part);
        let file = File::options().write(true).create_new(true).open(&part)?;
        Ok(Self {
            id,
            part,
            file: Some(file),
            name,
            size,
            written: 0,
        })
    }

    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        ensure!(
            offset == self.written && !data.is_empty() && data.len() as u64 <= self.size - self.written,
            "下载分块无效"
        );
        self.file.as_mut().unwrap().write_all(data)?;
        self.written += data.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<String> {
        let mut file = self.file.take().unwrap();
        file.flush()?;
        ensure!(self.written == self.size, "文件下载不完整");
        drop(file);

        let path = Path::new(&self.name);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(&self.name);
        let ext = &self.name[stem.len()..];
        for n in 0..10_000 {
            let candidate = if n == 0 {
                self.name.clone()
            } else {
                format!("{stem} ({n}){ext}")
            };
            let dst = self.part.with_file_name(&candidate);
            if !dst.exists() {
                fs::rename(&self.part, &dst)?;
                self.part.clear();
                return Ok(candidate);
            }
        }
        bail!("本地重名文件过多")
    }
}
