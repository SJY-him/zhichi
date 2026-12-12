use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

const PACKAGE: &[u8] = include_bytes!("../third_party/amyuni/usbmmidd_v2.zip");
const SCRIPT: &str = include_str!("driver.ps1");
const HIDDEN: u32 = 0x08000000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Absent,
    External,
    Shared,
    Owned,
    Stale,
    Error,
}

impl State {
    pub fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Absent => ("虚拟显示驱动 · 未安装", "安装"),
            Self::External => ("虚拟显示驱动 · 已有 Amyuni", "配置 iPad"),
            Self::Shared => ("虚拟显示驱动 · 已复用", "撤销配置"),
            Self::Owned => ("虚拟显示驱动 · 已安装", "卸载"),
            Self::Stale => ("虚拟显示驱动 · 设备已移除", "清理配置"),
            Self::Error => ("虚拟显示驱动 · 检测失败", "重新检测"),
        }
    }
}

fn run(action: &str) -> Result<String> {
    let ps = PathBuf::from(std::env::var_os("SystemRoot").context("Windows path")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(ps)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!("$Action='{action}';\n{SCRIPT}"))
        .creation_flags(HIDDEN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let package = matches!(action, "verify" | "install");
    let writer = std::thread::spawn(move || {
        if package {
            let _ = stdin.write_all(PACKAGE);
        }
    });
    let output = child.wait_with_output()?;
    let _ = writer.join();
    ensure!(
        output.status.success(),
        "driver {action}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn status() -> Result<State> {
    Ok(match run("status")?.as_str() {
        "absent" => State::Absent,
        "external" => State::External,
        "owned" => State::Owned,
        "shared" => State::Shared,
        "stale" => State::Stale,
        s => anyhow::bail!("unexpected driver state {s}"),
    })
}

pub fn manage(install: bool) -> Result<()> {
    ensure!(!crate::virtual_display::in_use()?, "display in use");
    run(if install { "install" } else { "remove" })?;
    Ok(())
}

pub type Pending = Receiver<(State, Option<&'static str>)>;

pub fn start(action: Option<State>) -> Pending {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let result = match action {
            Some(State::Absent | State::External) => {
                crate::service::launch_elevated_self("--install-display")
            }
            Some(State::Owned | State::Shared | State::Stale) => {
                crate::service::launch_elevated_self("--remove-display")
            }
            _ => Ok(()),
        };
        let state = status().unwrap_or_else(|e| {
            log::warn!("{e:#}");
            State::Error
        });
        let notice = if let Err(e) = result {
            log::warn!("{e:#}");
            Some("操作取消或失败，请查看驱动日志")
        } else if action.is_some() && action != Some(State::Error) {
            Some("驱动配置已更新")
        } else {
            None
        };
        let _ = tx.send((state, notice));
    });
    rx
}

fn directory() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default()).join("Zhichi-Amyuni-v2")
}

pub fn configured() -> bool {
    directory().join("install.json").is_file()
}

pub fn monitor(enable: bool) -> Result<()> {
    let path = directory().join("deviceinstaller64.exe");
    ensure!(path.is_absolute() && configured(), "Amyuni not configured");
    let digest = Sha256::digest(std::fs::read(&path)?);
    ensure!(
        format!("{digest:X}") == "E9BAA02CDAE921ACF0AAE4D8E8C29A4CDF4057AB61F9C60862B7CC439E2753F7",
        "invalid Amyuni helper"
    );
    let status = Command::new(path)
        .current_dir(directory())
        .args(["enableidd", if enable { "1" } else { "0" }])
        .creation_flags(HIDDEN)
        .status()?;
    ensure!(status.success(), "Amyuni enableidd failed {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_bundled_catalog_and_dll() {
        assert_eq!(run("verify").unwrap(), "verified");
    }
    #[test]
    fn modes_roundtrip_without_registry_changes() {
        assert_eq!(run("test-modes").unwrap(), "passed");
    }
    #[test]
    fn read_only_detection() {
        eprintln!("Amyuni status: {:?}", status().unwrap());
    }
}
