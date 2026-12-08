use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
use windows::Win32::Security::{
    InitializeSecurityDescriptor, SetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use zhichi_host_core::{HostConfig, HostRuntimeState, HostStatusSnapshot};
use zhichi_proto::VideoCodec;

use crate::privacy::PrivacyController;

const PIPE_NAME: PCWSTR = w!("\\\\.\\pipe\\ZhichiHostControl");

#[derive(Debug, Clone)]
pub struct WorkerRemoteSnapshot {
    pub listening: bool,
    pub connected_peer: Option<String>,
    pub active_codec: Option<VideoCodec>,
    pub transport_tcp: bool,
    pub current_fps: u32,
    pub display_width: u16,
    pub display_height: u16,
    pub privacy_active: bool,
    pub last_error: Option<String>,
}

impl WorkerRemoteSnapshot {
    pub fn into_host_status(self, config: HostConfig) -> (HostStatusSnapshot, bool) {
        let priv_active = self.privacy_active;
        let snap = HostStatusSnapshot {
            listening: self.listening,
            last_error: self.last_error,
            connected_peer: self.connected_peer,
            active_codec: self.active_codec,
            transport_tcp: self.transport_tcp,
            current_fps: self.current_fps,
            display_width: self.display_width,
            display_height: self.display_height,
            config,
        };
        (snap, priv_active)
    }
}

/// Runs the local Named Pipe IPC server inside `--server-worker` (SYSTEM) so the desktop user GUI
/// can query live status, hot-reload `zhichi-host.toml`, and toggle Privacy Mode seamlessly.
pub fn spawn_ipc_server(
    runtime: Arc<HostRuntimeState>,
    privacy: Arc<PrivacyController>,
    stop: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("zhichi-ipc".into())
        .spawn(move || {
            run_ipc_server_loop(runtime, privacy, stop);
        });
}

fn run_ipc_server_loop(
    runtime: Arc<HostRuntimeState>,
    privacy: Arc<PrivacyController>,
    stop: Arc<AtomicBool>,
) {
    unsafe {
        let mut sd = SECURITY_DESCRIPTOR::default();
        let psd = PSECURITY_DESCRIPTOR(&mut sd as *mut _ as *mut c_void);
        if InitializeSecurityDescriptor(psd, 1).is_err() {
            log::error!("IPC InitializeSecurityDescriptor failed");
            return;
        }
        if SetSecurityDescriptorDacl(psd, true, None, false).is_err() {
            log::error!("IPC SetSecurityDescriptorDacl failed");
            return;
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: psd.0,
            bInheritHandle: false.into(),
        };

        while !stop.load(Ordering::Relaxed) {
            let pipe = CreateNamedPipeW(
                PIPE_NAME,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                8,
                4096,
                4096,
                1000,
                Some(&sa),
            );
            if pipe.is_invalid() {
                std::thread::sleep(std::time::Duration::from_millis(250));
                continue;
            }

            let connected = ConnectNamedPipe(pipe, None).is_ok()
                || GetLastError() == ERROR_PIPE_CONNECTED;
            if connected && !stop.load(Ordering::Relaxed) {
                handle_pipe_client(pipe, &runtime, &privacy);
            }
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        }
    }
}

unsafe fn handle_pipe_client(
    pipe: HANDLE,
    runtime: &HostRuntimeState,
    privacy: &PrivacyController,
) {
    let mut buf = [0u8; 512];
    let mut read_len = 0u32;
    if ReadFile(pipe, Some(&mut buf), Some(&mut read_len), None).is_err() || read_len == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..read_len as usize]);
    let line = req.lines().next().unwrap_or("").trim();

    let resp = if line == "STATUS" {
        let snap = runtime.status_snapshot();
        let peer = snap.connected_peer.unwrap_or_default().replace('|', " ");
        let codec = match snap.active_codec {
            Some(VideoCodec::H265_444) => "h265_444",
            Some(VideoCodec::H265) => "h265",
            Some(VideoCodec::H264) => "h264",
            None => "",
        };
        let err = snap
            .last_error
            .unwrap_or_default()
            .replace(['|', '\r', '\n'], " ");
        format!(
            "OK|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            if snap.listening { 1 } else { 0 },
            peer,
            codec,
            if snap.transport_tcp { 1 } else { 0 },
            snap.current_fps,
            snap.display_width,
            snap.display_height,
            if privacy.is_enabled() { 1 } else { 0 },
            err
        )
    } else if line == "RELOAD" {
        match runtime.reload_from_disk() {
            Ok(_) => "OK\n".to_string(),
            Err(e) => format!("ERR|{}\n", e.to_string().replace(['\r', '\n'], " ")),
        }
    } else if let Some(rest) = line.strip_prefix("PRIVACY ") {
        let target = rest.trim() == "1";
        let (actual, code) = privacy.set_enabled(target);
        format!("OK|{}|{}\n", if actual { 1 } else { 0 }, code)
    } else {
        "ERR|unknown\n".to_string()
    };

    let bytes = resp.as_bytes();
    let mut written = 0u32;
    let _ = WriteFile(pipe, Some(bytes), Some(&mut written), None);
    let _ = FlushFileBuffers(pipe);
}

fn send_ipc_command(cmd: &str) -> Option<String> {
    unsafe {
        let _ = WaitNamedPipeW(PIPE_NAME, 120);
        let pipe = CreateFileW(
            PIPE_NAME,
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;

        let mut line = cmd.to_string();
        if !line.ends_with('\n') {
            line.push('\n');
        }
        let mut written = 0u32;
        if WriteFile(pipe, Some(line.as_bytes()), Some(&mut written), None).is_err() {
            let _ = CloseHandle(pipe);
            return None;
        }

        let mut buf = [0u8; 1024];
        let mut read_len = 0u32;
        let ok = ReadFile(pipe, Some(&mut buf), Some(&mut read_len), None).is_ok() && read_len > 0;
        let _ = CloseHandle(pipe);
        if ok {
            Some(String::from_utf8_lossy(&buf[..read_len as usize]).trim().to_string())
        } else {
            None
        }
    }
}

pub fn query_status() -> Option<WorkerRemoteSnapshot> {
    let resp = send_ipc_command("STATUS")?;
    let parts: Vec<&str> = resp.splitn(10, '|').collect();
    if parts.len() < 10 || parts[0] != "OK" {
        return None;
    }
    let listening = parts[1] == "1";
    let connected_peer = if parts[2].is_empty() {
        None
    } else {
        Some(parts[2].to_string())
    };
    let active_codec = match parts[3] {
        "h265_444" => Some(VideoCodec::H265_444),
        "h265" => Some(VideoCodec::H265),
        "h264" => Some(VideoCodec::H264),
        _ => None,
    };
    let transport_tcp = parts[4] == "1";
    let current_fps = parts[5].parse().unwrap_or(0);
    let display_width = parts[6].parse().unwrap_or(0);
    let display_height = parts[7].parse().unwrap_or(0);
    let privacy_active = parts[8] == "1";
    let last_error = if parts[9].is_empty() {
        None
    } else {
        Some(parts[9].to_string())
    };

    Some(WorkerRemoteSnapshot {
        listening,
        connected_peer,
        active_codec,
        transport_tcp,
        current_fps,
        display_width,
        display_height,
        privacy_active,
        last_error,
    })
}

pub fn send_reload() -> bool {
    send_ipc_command("RELOAD")
        .map(|s| s.starts_with("OK"))
        .unwrap_or(false)
}

pub fn send_set_privacy(enabled: bool) -> Option<(bool, u8)> {
    let resp = send_ipc_command(if enabled { "PRIVACY 1" } else { "PRIVACY 0" })?;
    let parts: Vec<&str> = resp.split('|').collect();
    if parts.len() >= 3 && parts[0] == "OK" {
        let actual = parts[1] == "1";
        let code = parts[2].parse().unwrap_or(0);
        Some((actual, code))
    } else {
        None
    }
}
