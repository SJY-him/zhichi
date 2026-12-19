mod fileshare;

use anyhow::{Context, Result};
use bytes::Bytes;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use zhichi_proto::{
    parse_udp_bind_packet, read_control_message, verify_auth_hmac, verify_display_hmac,
    verify_primary_display_hmac, verify_window_hmac, write_control_message, AudioCodec,
    ControlMessage, HostOs, MouseButtonKind, TouchPhase, VideoCodec, VideoControlAction,
    CAMERA_FLAG_KEYFRAME, PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    #[serde(default = "default_tcp_port")]
    pub tcp_port: u16,
    #[serde(default = "default_udp_port")]
    pub udp_port: u16,
    #[serde(default = "default_secret")]
    pub secret: String,
    #[serde(default = "default_fps")]
    pub default_fps: u8,
    #[serde(default = "default_bitrate_kbps")]
    pub default_bitrate_kbps: u32,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub auto_privacy: bool,
    #[serde(default)]
    pub share_dir: String,
}

fn default_bind_addr() -> String {
    "0.0.0.0".to_string()
}
fn default_tcp_port() -> u16 {
    21980
}
fn default_udp_port() -> u16 {
    21981
}
fn default_secret() -> String {
    "zhichi-change-me".to_string()
}
fn default_fps() -> u8 {
    60
}
fn default_bitrate_kbps() -> u32 {
    20_000
}
fn default_theme() -> String {
    "light".to_string()
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            tcp_port: default_tcp_port(),
            udp_port: default_udp_port(),
            secret: default_secret(),
            default_fps: default_fps(),
            default_bitrate_kbps: default_bitrate_kbps(),
            theme: default_theme(),
            auto_privacy: false,
            share_dir: String::new(),
        }
    }
}

impl HostConfig {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("failed reading config {}", path.display()))?;
            let cfg: Self = toml::from_str(&raw)
                .with_context(|| format!("failed parsing config {}", path.display()))?;
            Ok(cfg)
        } else {
            let cfg = Self::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct HostStatusSnapshot {
    pub listening: bool,
    pub last_error: Option<String>,
    pub connected_peer: Option<String>,
    pub active_codec: Option<VideoCodec>,
    pub transport_tcp: bool,
    pub current_fps: u32,
    pub display_width: u16,
    pub display_height: u16,
    pub config: HostConfig,
}

/// Thread-safe shared runtime state bridging the async host server and native desktop GUI.
pub struct HostRuntimeState {
    config_path: PathBuf,
    config: Mutex<HostConfig>,
    listening: AtomicBool,
    last_error: Mutex<Option<String>>,
    connected_peer: Mutex<Option<String>>,
    active_codec: Mutex<Option<VideoCodec>>,
    transport_tcp: AtomicBool,
    current_fps: AtomicU32,
    display_width: AtomicU32,
    display_height: AtomicU32,
    active_fps_override: Mutex<Option<Arc<AtomicU8>>>,
    active_bitrate_override: Mutex<Option<Arc<AtomicU32>>>,
    active_force_kf: Mutex<Option<Arc<AtomicBool>>>,
}

impl HostRuntimeState {
    pub fn new(config_path: PathBuf, config: HostConfig) -> Self {
        Self {
            config_path,
            config: Mutex::new(config),
            listening: AtomicBool::new(false),
            last_error: Mutex::new(None),
            connected_peer: Mutex::new(None),
            active_codec: Mutex::new(None),
            transport_tcp: AtomicBool::new(false),
            current_fps: AtomicU32::new(0),
            display_width: AtomicU32::new(0),
            display_height: AtomicU32::new(0),
            active_fps_override: Mutex::new(None),
            active_bitrate_override: Mutex::new(None),
            active_force_kf: Mutex::new(None),
        }
    }

    pub fn config_snapshot(&self) -> HostConfig {
        self.config.lock().unwrap().clone()
    }

    pub fn effective_share_dir(&self) -> PathBuf {
        let config = self.config.lock().unwrap();
        match config.share_dir.trim() {
            "" => self.config_path.parent().unwrap_or(Path::new(".")).join("Share"),
            path => PathBuf::from(path),
        }
    }

    pub fn set_share_dir(&self, path: String) -> Result<()> {
        let mut guard = self.config.lock().unwrap();
        let mut updated = guard.clone();
        updated.share_dir = path.trim().to_owned();
        updated.save(&self.config_path)?;
        *guard = updated;
        Ok(())
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn status_snapshot(&self) -> HostStatusSnapshot {
        HostStatusSnapshot {
            listening: self.listening.load(Ordering::Relaxed),
            last_error: self.last_error.lock().unwrap().clone(),
            connected_peer: self.connected_peer.lock().unwrap().clone(),
            active_codec: *self.active_codec.lock().unwrap(),
            transport_tcp: self.transport_tcp.load(Ordering::Relaxed),
            current_fps: self.current_fps.load(Ordering::Relaxed),
            display_width: self.display_width.load(Ordering::Relaxed) as u16,
            display_height: self.display_height.load(Ordering::Relaxed) as u16,
            config: self.config_snapshot(),
        }
    }

    pub fn update_config<F: FnOnce(&mut HostConfig)>(&self, f: F) -> Result<HostConfig> {
        let updated = {
            let mut guard = self.config.lock().unwrap();
            f(&mut guard);
            guard.clone()
        };
        updated.save(&self.config_path)?;
        if let Some(fps_atom) = self.active_fps_override.lock().unwrap().as_ref() {
            fps_atom.store(updated.default_fps.clamp(15, 120), Ordering::Relaxed);
        }
        if let Some(br_atom) = self.active_bitrate_override.lock().unwrap().as_ref() {
            br_atom.store(
                updated.default_bitrate_kbps.clamp(1_000, 100_000),
                Ordering::Relaxed,
            );
        }
        if let Some(kf_atom) = self.active_force_kf.lock().unwrap().as_ref() {
            kf_atom.store(true, Ordering::Relaxed);
        }
        Ok(updated)
    }

    pub fn reload_from_disk(&self) -> Result<HostConfig> {
        let loaded = HostConfig::load_or_create(&self.config_path)?;
        {
            let mut guard = self.config.lock().unwrap();
            *guard = loaded.clone();
        }
        if let Some(fps_atom) = self.active_fps_override.lock().unwrap().as_ref() {
            fps_atom.store(loaded.default_fps.clamp(15, 120), Ordering::Relaxed);
        }
        if let Some(br_atom) = self.active_bitrate_override.lock().unwrap().as_ref() {
            br_atom.store(
                loaded.default_bitrate_kbps.clamp(1_000, 100_000),
                Ordering::Relaxed,
            );
        }
        if let Some(kf_atom) = self.active_force_kf.lock().unwrap().as_ref() {
            kf_atom.store(true, Ordering::Relaxed);
        }
        Ok(loaded)
    }

    pub fn set_error(&self, err: Option<String>) {
        *self.last_error.lock().unwrap() = err;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VideoStreamConfig {
    pub display: Option<DisplayRegion>,
    pub window: Option<WindowTarget>,
    pub codec: VideoCodec,
    pub fps: u8,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone)]
pub struct EncodedVideoPacket {
    pub frame_id: u32,
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub pts_us: u64,
    pub data: Bytes,
}

#[derive(Debug, Clone)]
pub struct EncodedAudioPacket {
    pub seq: u32,
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u8,
    pub pts_us: u64,
    pub data: Bytes,
}

#[derive(Debug, Clone)]
pub struct CameraPacket {
    pub seq: u32,
    pub is_keyframe: bool,
    pub width: u16,
    pub height: u16,
    pub pts_us: u64,
    pub data: Bytes,
}

#[derive(Debug, Clone)]
pub struct MicAudioPacket {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u8,
    pub data: Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayRegion {
    pub monitor: usize,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct WindowTarget {
    pub handle: usize,
    pub process_id: u32,
    pub raw_width: u16,
    pub raw_height: u16,
    pub use_frame_bounds: bool,
}

impl WindowTarget {
    pub fn width(self) -> u16 { self.raw_width & !1 }
    pub fn height(self) -> u16 { self.raw_height & !1 }
}

impl DisplayRegion {
    fn desktop(self, x: i32, y: i32) -> (i32, i32) {
        (self.x + x.clamp(0, i32::from(self.width) - 1),
         self.y + y.clamp(0, i32::from(self.height) - 1))
    }

    fn contains(self, x: i32, y: i32) -> bool {
        (0..i32::from(self.width)).contains(&x.saturating_sub(self.x))
            && (0..i32::from(self.height)).contains(&y.saturating_sub(self.y))
    }
}

// Keep the platform's removal guard alive through video shutdown, including error exits.
pub struct DisplayLease {
    pub region: DisplayRegion,
    pub guard: Box<dyn Send + Sync>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GamepadInputState {
    pub slot: u8,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GamepadRumbleEvent {
    pub slot: u8,
    pub large_motor: u8,
    pub small_motor: u8,
}

/// Platform-agnostic backend implemented by Windows 11 (`zhichi-host-win`)
/// and reserved for future macOS (`zhichi-host-macos`).
pub trait HostPlatform: Send + Sync + 'static {
    fn host_os(&self) -> HostOs;
    fn set_gamepad_rumble_callback(&self, _cb: Option<Box<dyn Fn(GamepadRumbleEvent) + Send + Sync>>) {}
    fn gamepad_connect(&self, _slot: u8, _connected: bool) -> bool { false }
    fn gamepad_state(&self, _state: GamepadInputState) {}
    fn disconnect_all_gamepads(&self) {}

    fn display_size(&self) -> (u16, u16);
    fn has_active_display(&self) -> bool {
        true
    }
    fn attach_display(
        &self,
        _width: u16,
        _height: u16,
        _fps: u8,
        _primary: bool,
    ) -> Result<DisplayLease> {
        anyhow::bail!("virtual displays unsupported")
    }

    type WindowSource: Send + 'static;

    fn list_windows(&self) -> Result<Vec<(usize, u32, String)>> { Ok(Vec::new()) }
    fn prepare_window(&self, _handle: usize, _pid: u32) -> Result<(WindowTarget, Option<Self::WindowSource>)> {
        anyhow::bail!("window capture unsupported")
    }
    fn activate_window(&self, _window: WindowTarget) {}
    fn window_region(&self, _window: WindowTarget) -> Option<DisplayRegion> { None }
    fn window_contains_point(&self, _window: WindowTarget, _x: i32, _y: i32) -> bool { false }
    fn window_focused(&self, _window: WindowTarget) -> bool { false }

    /// Runs the capture + hardware encode loop until `stop` becomes true.
    #[allow(clippy::too_many_arguments)]
    fn run_video_pipeline(
        &self,
        initial: VideoStreamConfig,
        window_source: Option<Self::WindowSource>,
        stop: Arc<AtomicBool>,
        force_keyframe: Arc<AtomicBool>,
        target_codec: Arc<AtomicU8>,
        target_fps: Arc<AtomicU8>,
        target_bitrate_kbps: Arc<AtomicU32>,
        on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()>;

    /// Optional system audio loopback capture loop; runs until `stop` becomes true.
    fn run_audio_pipeline(
        &self,
        _stop: Arc<AtomicBool>,
        _enabled: Arc<AtomicBool>,
        _on_packet: Box<dyn FnMut(EncodedAudioPacket) + Send>,
    ) -> Result<()> {
        Ok(())
    }

    fn set_mic_enabled(&self, _enabled: bool) -> (bool, u8) {
        (false, 1)
    }
    fn push_mic_audio(&self, _packet: MicAudioPacket) {}
    fn set_camera_enabled(&self, _enabled: bool, _facing: u8) -> (bool, u8) {
        (false, 1)
    }
    fn push_camera_frame(&self, _packet: CameraPacket) {}
    fn camera_failed(&self) -> bool { false }

    fn mouse_move_relative(&self, dx: i16, dy: i16);
    fn mouse_move_absolute(&self, x: i32, y: i32);
    fn mouse_button(&self, button: MouseButtonKind, down: bool);
    fn mouse_wheel(&self, dx: i16, dy: i16);
    fn key_event(&self, usb_hid: u16, down: bool);
    fn touch_event(&self, slot: u8, phase: TouchPhase, x: i32, y: i32);
    fn pen_event(&self, phase: TouchPhase, flags: u8, x: i32, y: i32, pressure: u16);
    fn release_all_inputs(&self);

    fn cursor_snapshot(&self) -> Option<CursorSnapshot>;
    fn focused_text_caret_rect(&self) -> Option<CaretRect>;
    fn set_clipboard_text(&self, _text: &str) {}
    fn set_clipboard_image(&self, _png_or_img: &[u8]) {}
    fn get_clipboard_image(&self) -> Option<Vec<u8>> { None }
    fn get_clipboard_text(&self) -> Option<String> {
        None
    }
    fn clipboard_sequence_number(&self) -> u32 {
        0
    }
    fn set_privacy_mode(&self, _enabled: bool) -> (bool, u8) {
        (false, 1)
    }
    fn is_privacy_mode_active(&self) -> bool {
        false
    }
}

pub async fn run_server<P: HostPlatform>(config: HostConfig, platform: Arc<P>) -> Result<()> {
    let state = Arc::new(HostRuntimeState::new(
        PathBuf::from("zhichi-host.toml"),
        config,
    ));
    run_server_with_state(state, platform).await
}

pub async fn run_server_with_state<P: HostPlatform>(
    state: Arc<HostRuntimeState>,
    platform: Arc<P>,
) -> Result<()> {
    let shutdown = Arc::new(AtomicBool::new(false));
    let notify = Arc::new(tokio::sync::Notify::new());
    run_server_with_shutdown(state, platform, shutdown, notify).await
}

pub async fn run_server_with_shutdown<P: HostPlatform>(
    state: Arc<HostRuntimeState>,
    platform: Arc<P>,
    shutdown: Arc<AtomicBool>,
    shutdown_notify: Arc<tokio::sync::Notify>,
) -> Result<()> {
    let initial_cfg = state.config_snapshot();
    let tcp_addr = format!("{}:{}", initial_cfg.bind_addr, initial_cfg.tcp_port);
    let udp_addr = format!("{}:{}", initial_cfg.bind_addr, initial_cfg.udp_port);

    // Retry binding briefly to allow graceful port handoff between standalone GUI and Service worker
    let mut tcp_listener_opt = None;
    for attempt in 0..20 {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }
        match TcpListener::bind(&tcp_addr).await {
            Ok(l) => {
                tcp_listener_opt = Some(l);
                break;
            }
            Err(e) if attempt < 19 => {
                log::debug!("Waiting for TCP {tcp_addr} ({e}), retry {}...", attempt + 1);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("failed binding TCP {tcp_addr}"));
            }
        }
    }
    let tcp_listener = tcp_listener_opt.unwrap();

    let mut udp_socket_opt = None;
    for attempt in 0..20 {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }
        match UdpSocket::bind(&udp_addr).await {
            Ok(s) => {
                let sock_ref = socket2::SockRef::from(&s);
                let _ = sock_ref.set_send_buffer_size(2 * 1024 * 1024);
                let _ = sock_ref.set_recv_buffer_size(2 * 1024 * 1024);
                udp_socket_opt = Some(Arc::new(s));
                break;
            }
            Err(e) if attempt < 19 => {
                log::debug!("Waiting for UDP {udp_addr} ({e}), retry {}...", attempt + 1);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("failed binding UDP {udp_addr}"));
            }
        }
    }
    let udp_socket = udp_socket_opt.unwrap();

    let (w, h) = platform.display_size();
    state.display_width.store(w as u32, Ordering::Relaxed);
    state.display_height.store(h as u32, Ordering::Relaxed);
    state.listening.store(true, Ordering::Relaxed);
    state.set_error(None);
    log::info!(
        "Zhichi host listening on TCP {tcp_addr}, UDP {udp_addr} (display {w}x{h})"
    );

    // Track current active session's UDP target address learned via 0xF0 bind packets
    // and enforce exclusive single-session ownership so a reconnecting client immediately
    // preempts any zombie half-open session holding the sole DXGI duplication handle.
    let active_token = Arc::new(AtomicU64::new(0));
    let active_udp_peer: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let active_force_keyframe: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
    let active_session_cancel: Arc<Mutex<Option<(Arc<AtomicBool>, Arc<tokio::sync::Notify>)>>> =
        Arc::new(Mutex::new(None));
    let active_session_lock = Arc::new(tokio::sync::Mutex::new(()));

    // Background UDP bind listener
    let udp_bind_task = {
        let sock = udp_socket.clone();
        let token_ref = active_token.clone();
        let peer_ref = active_udp_peer.clone();
        let kf_ref = active_force_keyframe.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            loop {
                match sock.recv_from(&mut buf).await {
                    Ok((n, src)) => {
                        if let Some(tok) = parse_udp_bind_packet(&buf[..n]) {
                            let expected = token_ref.load(Ordering::Relaxed);
                            if expected != 0 && tok == expected {
                                let mut guard = peer_ref.lock().unwrap();
                                if *guard != Some(src) {
                                    log::info!("Bound UDP media peer -> {src}");
                                    *guard = Some(src);
                                    if let Some(kf) = kf_ref.lock().unwrap().as_ref() {
                                        kf.store(true, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("UDP recv error: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        })
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let accepted = tokio::select! {
            _ = shutdown_notify.notified() => break,
            res = tcp_listener.accept() => res,
        };
        let (stream, peer_addr) = accepted?;
        let _ = stream.set_nodelay(true);
        {
            let sock_ref = socket2::SockRef::from(&stream);
            let _ = sock_ref.set_send_buffer_size(2 * 1024 * 1024);
            let _ = sock_ref.set_recv_buffer_size(512 * 1024);
        }
        log::info!("Incoming connection from {peer_addr}");

        let st = state.clone();
        let plat = platform.clone();
        let udp = udp_socket.clone();
        let tok = active_token.clone();
        let udp_peer = active_udp_peer.clone();
        let active_kf = active_force_keyframe.clone();
        let session_cancel = active_session_cancel.clone();
        let session_lock = active_session_lock.clone();

        tokio::spawn(async move {
            if let Err(e) = handle_session(
                stream,
                peer_addr,
                st,
                plat,
                udp,
                tok,
                udp_peer,
                active_kf,
                session_cancel,
                session_lock,
            )
            .await
            {
                log::warn!("Session {peer_addr} ended with error: {e:#}");
            } else {
                log::info!("Session {peer_addr} closed cleanly");
            }
        });
    }

    if let Some((s, n)) = active_session_cancel.lock().unwrap().take() {
        s.store(true, Ordering::Relaxed);
        n.notify_waiters();
    }
    udp_bind_task.abort();
    state.listening.store(false, Ordering::Relaxed);
    log::info!("Zhichi host server stopped cleanly");
    Ok(())
}

struct SessionCamera<'a, P: HostPlatform>(&'a P);

impl<P: HostPlatform> Drop for SessionCamera<'_, P> {
    fn drop(&mut self) {
        self.0.set_camera_enabled(false, 0);
    }
}

struct SessionMic<'a, P: HostPlatform>(&'a P);

impl<P: HostPlatform> Drop for SessionMic<'_, P> {
    fn drop(&mut self) {
        self.0.set_mic_enabled(false);
    }
}

struct SessionGamepads<'a, P: HostPlatform>(&'a P);

impl<'a, P: HostPlatform> SessionGamepads<'a, P> {
    fn new(platform: &'a P, tx_ctrl: mpsc::Sender<ControlMessage>) -> Self {
        platform.set_gamepad_rumble_callback(Some(Box::new(move |event| {
            let _ = tx_ctrl.try_send(ControlMessage::GamepadRumble {
                slot: event.slot,
                large_motor: event.large_motor,
                small_motor: event.small_motor,
            });
        })));
        Self(platform)
    }
}

impl<P: HostPlatform> Drop for SessionGamepads<'_, P> {
    fn drop(&mut self) {
        self.0.set_gamepad_rumble_callback(None);
        self.0.disconnect_all_gamepads();
    }
}

// Keep clipboard access and WIC conversion off both the input reader and cursor timer.
// One owner serializes writes with polling so a local notification cannot race its hash.
fn clipboard_loop<P: HostPlatform>(
    platform: Arc<P>, incoming: std::sync::mpsc::Receiver<ControlMessage>,
    ctrl: mpsc::Sender<ControlMessage>, bulk: mpsc::Sender<fileshare::Bulk>,
    stop: Arc<AtomicBool>, window_mode: bool,
) {
    use std::sync::mpsc::RecvTimeoutError;
    use zhichi_proto::{clipboard_hash, MAX_CLIPBOARD_IMAGE};
    let mut seq = platform.clipboard_sequence_number();
    let mut hash: Option<[u8; 32]> = None;
    let mut pending_image: Option<Arc<AtomicBool>> = None;
    while !stop.load(Ordering::Relaxed) {
        match incoming.recv_timeout(Duration::from_millis(190)) {
            Ok(ControlMessage::ClipboardText(text)) => {
                if let Some(old) = pending_image.take() { old.store(true, Ordering::Relaxed); }
                platform.set_clipboard_text(&text);
                seq = platform.clipboard_sequence_number();
                hash = Some(clipboard_hash(text.as_bytes()));
            }
            Ok(ControlMessage::ClipboardImage(data)) => {
                if let Some(old) = pending_image.take() { old.store(true, Ordering::Relaxed); }
                platform.set_clipboard_image(&data);
                seq = platform.clipboard_sequence_number();
                hash = Some(clipboard_hash(&data));
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) if !window_mode => {
                let current = platform.clipboard_sequence_number();
                if current == 0 || current == seq { continue; }
                let (digest, msg) = if let Some(text) = platform.get_clipboard_text()
                    .filter(|s| !s.is_empty() && s.len() <= 256 * 1024)
                {
                    (clipboard_hash(text.as_bytes()), ControlMessage::ClipboardText(text))
                } else if let Some(image) = platform.get_clipboard_image()
                    .filter(|data| !data.is_empty() && data.len() <= MAX_CLIPBOARD_IMAGE)
                {
                    (clipboard_hash(&image), ControlMessage::ClipboardImage(image.into()))
                } else {
                    seq = current;
                    hash = None;
                    continue;
                };
                if current != platform.clipboard_sequence_number() { continue; }
                if hash != Some(digest) {
                    // A newer text update can overtake a queued image on the control channel.
                    if let Some(old) = pending_image.take() { old.store(true, Ordering::Relaxed); }
                    let sent = match msg {
                        ControlMessage::ClipboardImage(_) => {
                            let cancelled = Arc::new(AtomicBool::new(false));
                            pending_image = Some(cancelled.clone());
                            bulk.try_send((msg, Some(cancelled))).is_ok()
                        }
                        _ => ctrl.try_send(msg).is_ok(),
                    };
                    if !sent { continue; } // retry on the next tick under backpressure
                }
                hash = Some(digest);
                seq = current;
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_session<P: HostPlatform>(
    stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<HostRuntimeState>,
    platform: Arc<P>,
    udp_socket: Arc<UdpSocket>,
    active_token: Arc<AtomicU64>,
    active_udp_peer: Arc<Mutex<Option<SocketAddr>>>,
    active_force_keyframe: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    active_session_cancel: Arc<Mutex<Option<(Arc<AtomicBool>, Arc<tokio::sync::Notify>)>>>,
    active_session_lock: Arc<tokio::sync::Mutex<()>>,
) -> Result<()> {
    let config = state.config_snapshot();
    let (mut reader, mut writer) = stream.into_split();

    let (disp_w, disp_h) = platform.display_size();
    state.display_width.store(disp_w as u32, Ordering::Relaxed);
    state.display_height.store(disp_h as u32, Ordering::Relaxed);
    let mut nonce = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut nonce);

    write_control_message(
        &mut writer,
        &ControlMessage::AuthChallenge {
            version: PROTOCOL_VERSION,
            nonce,
            host_os: platform.host_os(),
            width: disp_w,
            height: disp_h,
        },
    )
    .await?;

    let Some(ControlMessage::AuthResponse {
        hmac,
        client_udp_port,
        prefer_codec,
        target_fps,
        bitrate_kbps,
        display,
        display_primary,
        window_mode,
    }) = tokio::time::timeout(Duration::from_secs(10), read_control_message(&mut reader))
        .await
        .context("auth response timeout")??
    else {
        return Ok(());
    };

    let authenticated = match display {
        Some((w, h)) if display_primary => {
            verify_primary_display_hmac(&config.secret, &nonce, &hmac, w, h, target_fps)
        }
        Some((w, h)) => verify_display_hmac(&config.secret, &nonce, &hmac, w, h, target_fps),
        None if window_mode => verify_window_hmac(&config.secret, &nonce, &hmac),
        None => verify_auth_hmac(&config.secret, &nonce, &hmac),
    };
    if !authenticated {
        log::warn!("Auth failed from {peer_addr}");
        let _ = write_control_message(
            &mut writer,
            &ControlMessage::AuthResult {
                ok: false,
                server_udp_port: config.udp_port,
                codec: prefer_codec,
                width: disp_w,
                height: disp_h,
                session_token: 0,
            },
        )
        .await;
        return Ok(());
    }

    if let Some((w, h)) = display {
        if ![w, h].iter().all(|d| (480..=4096).contains(d) && d % 2 == 0)
            || u32::from(w) * u32::from(h) > 8_388_608 || !(30..=120).contains(&target_fps)
        {
            write_control_message(&mut writer, &ControlMessage::DisplayUnavailable).await?;
            return Ok(());
        }
    }

    let (window, window_source) = if window_mode {
        let plat = platform.clone();
        let mut choices = tokio::task::spawn_blocking(move || plat.list_windows()).await??;
        choices.truncate(zhichi_proto::MAX_WINDOW_CHOICES);
        let titles = choices.iter().map(|(_, _, title)| title.clone()).collect();
        write_control_message(&mut writer, &ControlMessage::WindowList(titles)).await?;
        let Ok(Ok(Some(ControlMessage::WindowSelect(index)))) =
            tokio::time::timeout(Duration::from_secs(120), read_control_message(&mut reader)).await
        else { return Ok(()); };
        let Some(&(handle, pid, _)) = choices.get(usize::from(index)) else {
            write_control_message(&mut writer, &ControlMessage::WindowUnavailable).await?;
            return Ok(());
        };
        let plat = platform.clone();
        match tokio::task::spawn_blocking(move || plat.prepare_window(handle, pid)).await? {
            Ok((window, source)) => (Some(window), source),
            Err(e) => {
                log::warn!("Window unavailable: {e:#}");
                write_control_message(&mut writer, &ControlMessage::WindowCaptureFailed).await?;
                return Ok(());
            }
        }
    } else {
        (None, None)
    };

    // Preempt any previous active or zombie session and wait for it to finish
    // releasing DXGI Desktop Duplication before starting our own capture pipeline.
    if let Some((prev_stop, prev_notify)) = active_session_cancel.lock().unwrap().take() {
        log::info!("Preempting previous session for new client {peer_addr}");
        prev_stop.store(true, Ordering::Relaxed);
        prev_notify.notify_waiters();
    }
    let _session_guard = active_session_lock.lock().await;
    // Drop before releasing exclusive ownership, even on cancellation or an early return.
    let session_mic = SessionMic(platform.as_ref());
    let session_camera = SessionCamera(platform.as_ref());

    let lease = if let Some((w, h)) = display {
        let plat = platform.clone();
        match tokio::task::spawn_blocking(move || plat.attach_display(w, h, target_fps, display_primary))
            .await?
        {
            Ok(lease) => Some(lease),
            Err(e) => {
                log::warn!("Virtual display unavailable: {e:#}");
                write_control_message(&mut writer, &ControlMessage::DisplayUnavailable).await?;
                return Ok(());
            }
        }
    } else if !window_mode {
        // Automatic lid-closed / headless rescue: if no physical display is currently active,
        // attach a virtual primary display automatically so desktop sessions never black-screen.
        let plat = platform.clone();
        let has_display = tokio::task::spawn_blocking(move || plat.has_active_display()).await?;
        if !has_display {
            let fallback_w = (disp_w.clamp(1280, 2560)) & !1;
            let fallback_h = (disp_h.clamp(720, 1600)) & !1;
            log::info!(
                "No active physical display detected (lid closed / monitor off); auto-attaching virtual primary {fallback_w}x{fallback_h}@60"
            );
            let plat = platform.clone();
            match tokio::task::spawn_blocking(move || {
                plat.attach_display(fallback_w, fallback_h, 60, true)
            })
            .await?
            {
                Ok(lease) => Some(lease),
                Err(e) => {
                    log::warn!("Auto virtual primary fallback failed: {e:#}");
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let region = lease.as_ref().map(|l| l.region);
    let (disp_w, disp_h) = window
        .map(|w| (w.width(), w.height()))
        .or_else(|| region.map(|r| (r.width, r.height)))
        .or(display)
        .unwrap_or((disp_w, disp_h));
    if let Some(window) = window {
        let plat = platform.clone();
        tokio::task::spawn_blocking(move || plat.activate_window(window)).await?;
    }

    let mut token_bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let session_token = u64::from_be_bytes(token_bytes).max(1);
    active_token.store(session_token, Ordering::Relaxed);
    {
        let mut guard = active_udp_peer.lock().unwrap();
        if client_udp_port > 0 {
            *guard = Some(SocketAddr::new(peer_addr.ip(), client_udp_port));
        } else {
            *guard = None;
        }
    }

    let fps = if target_fps == 0 {
        config.default_fps
    } else {
        target_fps.clamp(15, 120)
    };
    let bitrate = if bitrate_kbps == 0 {
        config.default_bitrate_kbps
    } else {
        bitrate_kbps.clamp(1_000, 100_000)
    };

    write_control_message(
        &mut writer,
        &ControlMessage::AuthResult {
            ok: true,
            server_udp_port: config.udp_port,
            codec: prefer_codec,
            width: disp_w,
            height: disp_h,
            session_token,
        },
    )
    .await?;

    log::info!(
        "Authenticated {peer_addr}: codec={prefer_codec:?}, fps={fps}, bitrate={bitrate}kbps"
    );

    let (tx_ctrl, mut rx_ctrl) = mpsc::channel::<ControlMessage>(256);
    tx_ctrl.try_send(ControlMessage::CameraState { enabled: false, code: 0 })?;
    let session_gamepads = SessionGamepads::new(platform.as_ref(), tx_ctrl.clone());
    // Older v4 hosts reject unknown client opcodes. Advertise support with a
    // neutral rumble frame before the client starts sending controller input.
    if platform.host_os() == HostOs::Windows {
        let _ = tx_ctrl.try_send(ControlMessage::GamepadRumble {
            slot: 0, large_motor: 0, small_motor: 0,
        });
    }
    if !window_mode && config.auto_privacy {
        let (actual, code) = platform.set_privacy_mode(true);
        let _ = tx_ctrl.try_send(ControlMessage::PrivacyModeState {
            enabled: actual,
            code,
        });
    }
    let (tx_audio, mut rx_audio) = mpsc::channel::<ControlMessage>(16);
    let (tx_tcp_video, mut rx_tcp_video) = mpsc::channel::<ControlMessage>(16);
    let (tx_bulk, mut rx_bulk) = mpsc::channel::<fileshare::Bulk>(8);
    let mut transfers = fileshare::Transfers::default();
    let (tx_udp, mut rx_udp) = mpsc::channel::<(SocketAddr, Vec<Bytes>)>(8);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_notify = Arc::new(tokio::sync::Notify::new());
    *active_session_cancel.lock().unwrap() = Some((stop.clone(), stop_notify.clone()));
    let audio_enabled = Arc::new(AtomicBool::new(true));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    *active_force_keyframe.lock().unwrap() = Some(force_keyframe.clone());
    let use_tcp_video = Arc::new(AtomicBool::new(false));
    let atomic_codec = Arc::new(AtomicU8::new(prefer_codec as u8));
    let atomic_fps = Arc::new(AtomicU8::new(fps));
    let atomic_bitrate = Arc::new(AtomicU32::new(bitrate));

    *state.connected_peer.lock().unwrap() = Some(peer_addr.ip().to_string());
    *state.active_codec.lock().unwrap() = Some(prefer_codec);
    state.transport_tcp.store(false, Ordering::Relaxed);
    state.current_fps.store(0, Ordering::Relaxed);
    *state.active_fps_override.lock().unwrap() = Some(atomic_fps.clone());
    *state.active_bitrate_override.lock().unwrap() = Some(atomic_bitrate.clone());
    *state.active_force_kf.lock().unwrap() = Some(force_keyframe.clone());

    // Serialized UDP video sender task: prevents cross-frame datagram interleaving
    // and paces large bursts over Wi-Fi / virtual TUN links (EasyTier) to avoid queue drops.
    let udp_sender_task = {
        let sock = udp_socket.clone();
        tokio::spawn(async move {
            while let Some((dst, datagrams)) = rx_udp.recv().await {
                let total = datagrams.len();
                let pace_large = total > 24;
                for (idx, d) in datagrams.iter().enumerate() {
                    let _ = sock.send_to(d, dst).await;
                    if idx > 0 && idx % 16 == 0 {
                        if pace_large {
                            tokio::time::sleep(Duration::from_micros(600)).await;
                        } else {
                            tokio::task::yield_now().await;
                        }
                    }
                }
            }
        })
    };

    // Control and audio always win. Under contention give bulk every third slot.
    let writer_stop = stop.clone();
    let writer_notify = stop_notify.clone();
    let writer_task = tokio::spawn(async move {
        let mut videos = 0u8;
        loop {
            let next_msg = tokio::select! {
                biased;
                ctrl = rx_ctrl.recv() => match ctrl {
                    Some(m) => m,
                    None => break,
                },
                aud = rx_audio.recv() => match aud {
                    Some(m) => m,
                    None => break,
                },
                item = async {
                    if videos >= 2 {
                        tokio::select! {
                            biased;
                            bulk = rx_bulk.recv() => bulk,
                            video = rx_tcp_video.recv() => video.map(|m| (m, None)),
                        }
                    } else {
                        tokio::select! {
                            biased;
                            video = rx_tcp_video.recv() => video.map(|m| (m, None)),
                            bulk = rx_bulk.recv() => bulk,
                        }
                    }
                } => {
                    let Some((msg, cancelled)) = item else { break };
                    if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) { continue; }
                    videos = if matches!(msg, ControlMessage::VideoFrameTcp { .. }) {
                        videos.saturating_add(1)
                    } else { 0 };
                    msg
                },
            };
            let sent = if window_mode {
                tokio::time::timeout(Duration::from_secs(4), write_control_message(&mut writer, &next_msg))
                    .await.context("TCP writer timed out").and_then(|result| result)
            } else {
                write_control_message(&mut writer, &next_msg).await
            };
            if let Err(e) = sent {
                log::debug!("TCP write stopped: {e}");
                writer_stop.store(true, Ordering::Relaxed);
                writer_notify.notify_waiters();
                break;
            }
        }
    });

    // Audio loopback capture thread (independent from video; non-fatal if no audio device exists)
    let audio_handle = {
        let stop = stop.clone();
        let enabled = audio_enabled.clone();
        let plat = platform.clone();
        let tx_a = tx_audio.clone();
        std::thread::Builder::new()
            .name("zhichi-audio".into())
            .spawn(move || {
                let cb = Box::new(move |pkt: EncodedAudioPacket| {
                    let _ = tx_a.try_send(ControlMessage::AudioFrame {
                        seq: pkt.seq,
                        codec: pkt.codec,
                        sample_rate: pkt.sample_rate,
                        channels: pkt.channels,
                        pts_us: pkt.pts_us,
                        data: pkt.data,
                    });
                });
                if let Err(e) = plat.run_audio_pipeline(stop, enabled, cb) {
                    log::warn!("Audio pipeline exited: {e:#}");
                }
            })
    };

    let (clipboard_tx, clipboard_rx) = std::sync::mpsc::sync_channel(4);
    let clipboard_task = {
        let (platform, ctrl, bulk, stop) = (platform.clone(), tx_ctrl.clone(), tx_bulk.clone(), stop.clone());
        tokio::task::spawn_blocking(move || {
            clipboard_loop(platform, clipboard_rx, ctrl, bulk, stop, window_mode)
        })
    };

    // Cursor and privacy feedback
    let cursor_task = {
        let stop = stop.clone();
        let plat = platform.clone();
        let tx = tx_ctrl.clone();
        tokio::spawn(async move {
            let mut last: Option<CursorSnapshot> = None;
            let mut last_privacy: Option<bool> = None;
            let mut ticker = tokio::time::interval(Duration::from_millis(16));
            while !stop.load(Ordering::Relaxed) {
                ticker.tick().await;
                let cur_priv = plat.is_privacy_mode_active();
                if !window_mode && last_privacy != Some(cur_priv) {
                    last_privacy = Some(cur_priv);
                    let _ = tx.try_send(ControlMessage::PrivacyModeState {
                        enabled: cur_priv,
                        code: 0,
                    });
                }

                if let Some(mut snap) = plat.cursor_snapshot() {
                    let r = window.and_then(|w| plat.window_region(w)).or(region);
                    if window_mode && r.is_none() { continue; }
                    if let Some(r) = r {
                        snap.visible &= r.contains(snap.x, snap.y);
                        snap.x -= r.x;
                        snap.y -= r.y;
                    }
                    if last != Some(snap) {
                        last = Some(snap);
                        let _ = tx.try_send(ControlMessage::CursorState {
                            visible: snap.visible,
                            x: snap.x,
                            y: snap.y,
                        });
                    }
                }
            }
        })
    };

    // Video capture + hardware encode thread (blocking OS thread, zero tokio stall)
    let video_handle = {
        let stop = stop.clone();
        let stop_notify = stop_notify.clone();
        let force_kf = force_keyframe.clone();
        let force_kf_cb = force_keyframe.clone();
        let plat = platform.clone();
        let udp_peer_ref = active_udp_peer.clone();
        let tcp_video_flag = use_tcp_video.clone();
        let tx_tcp_v = tx_tcp_video.clone();
        let tx_udp_frame = tx_udp.clone();
        let codec_ref = atomic_codec.clone();
        let fps_ref = atomic_fps.clone();
        let br_ref = atomic_bitrate.clone();
        let st_video = state.clone();
        let video_notice = tx_ctrl.clone();

        std::thread::Builder::new()
            .name("zhichi-video".into())
            .spawn(move || {
                let initial = VideoStreamConfig {
                    display: region,
                    window,
                    codec: prefer_codec,
                    fps,
                    bitrate_kbps: bitrate,
                };
                let mut fps_window_start = Instant::now();
                let mut fps_window_frames = 0u32;
                let mut waiting_for_idr = false;
                let mut last_backpressure_kf = Instant::now() - Duration::from_secs(1);
                let st_cb = st_video.clone();
                let mut last_reported_codec: Option<VideoCodec> = None;
                let cb = Box::new(move |pkt: EncodedVideoPacket| {
                    if last_reported_codec != Some(pkt.codec) {
                        last_reported_codec = Some(pkt.codec);
                        *st_cb.active_codec.lock().unwrap() = Some(pkt.codec);
                    }
                    fps_window_frames += 1;
                    if fps_window_start.elapsed() >= Duration::from_secs(1) {
                        st_cb
                            .current_fps
                            .store(fps_window_frames, Ordering::Relaxed);
                        fps_window_frames = 0;
                        fps_window_start = Instant::now();
                    }
                    let flags = if pkt.is_keyframe {
                        VIDEO_FLAG_KEYFRAME
                    } else {
                        0
                    };
                    let prefer_tcp = tcp_video_flag.load(Ordering::Relaxed);
                    // Hybrid transport: always send IDR keyframes over reliable TCP so
                    // single UDP datagram loss on large keyframes over Wi-Fi/EasyTier never
                    // stalls or freezes the display, while normal P-frames stay on low-latency UDP.
                    let peer_udp = if prefer_tcp || pkt.is_keyframe {
                        None
                    } else {
                        *udp_peer_ref.lock().unwrap()
                    };
                    if let Some(dst) = peer_udp {
                        if waiting_for_idr {
                            if last_backpressure_kf.elapsed() >= Duration::from_millis(500) {
                                last_backpressure_kf = Instant::now();
                                force_kf_cb.store(true, Ordering::Relaxed);
                            }
                            return;
                        }
                        let datagrams = zhichi_proto::packetize_udp_video_frame(
                            session_token,
                            pkt.frame_id,
                            pkt.codec,
                            flags,
                            pkt.pts_us,
                            &pkt.data,
                        );
                        if tx_udp_frame.try_send((dst, datagrams)).is_err() {
                            waiting_for_idr = true;
                            if last_backpressure_kf.elapsed() >= Duration::from_millis(500) {
                                last_backpressure_kf = Instant::now();
                                force_kf_cb.store(true, Ordering::Relaxed);
                            }
                        }
                    } else {
                        // On TCP backpressure, never feed broken P-frame chains to VideoToolbox:
                        // drop until the next clean IDR keyframe arrives, while throttling IDR
                        // requests so backpressure never triggers an IDR storm.
                        if waiting_for_idr && !pkt.is_keyframe {
                            if last_backpressure_kf.elapsed() >= Duration::from_millis(500) {
                                last_backpressure_kf = Instant::now();
                                force_kf_cb.store(true, Ordering::Relaxed);
                            }
                            return;
                        }
                        if pkt.is_keyframe {
                            waiting_for_idr = false;
                        }
                        if tx_tcp_v
                            .try_send(ControlMessage::VideoFrameTcp {
                                frame_id: pkt.frame_id,
                                codec: pkt.codec,
                                flags,
                                pts_us: pkt.pts_us,
                                data: pkt.data,
                            })
                            .is_err()
                        {
                            waiting_for_idr = true;
                            if last_backpressure_kf.elapsed() >= Duration::from_millis(500) {
                                last_backpressure_kf = Instant::now();
                                force_kf_cb.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                });

                if let Err(e) = plat.run_video_pipeline(
                    initial,
                    window_source,
                    stop.clone(),
                    force_kf,
                    codec_ref,
                    fps_ref,
                    br_ref,
                    cb,
                ) {
                    log::error!("Video pipeline exited with error: {e:#}");
                    st_video.set_error(Some(format!("{e:#}")));
                    if window_mode {
                        let message = if window.and_then(|w| plat.window_region(w)).is_some() {
                            ControlMessage::WindowCaptureFailed
                        } else {
                            ControlMessage::WindowUnavailable
                        };
                        let _ = video_notice.try_send(message);
                    }
                    stop.store(true, Ordering::Relaxed);
                    stop_notify.notify_waiters();
                }
            })
    };

    // Main control message read loop
    let started = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let msg = tokio::select! {
            _ = stop_notify.notified() => break,
            res = tokio::time::timeout(Duration::from_secs(12), read_control_message(&mut reader)) => match res {
                Ok(Ok(Some(m))) => m,
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    log::debug!("Control read ended: {e}");
                    break;
                }
                Err(_) => {
                    log::warn!("Session {peer_addr} control channel idle timeout (12s), closing");
                    break;
                }
            }
        };

        // Camera and gamepad input are independent of window focus and display coordinates.
        match msg {
            ControlMessage::CameraControl { enabled, facing } => {
                let (actual, code) = platform.set_camera_enabled(enabled, facing);
                if tx_ctrl.send(ControlMessage::CameraState { enabled: actual, code }).await.is_err() {
                    break;
                }
                continue;
            }
            ControlMessage::CameraFrame { seq, flags, width, height, pts_us, data } => {
                platform.push_camera_frame(CameraPacket {
                    seq, is_keyframe: flags & CAMERA_FLAG_KEYFRAME != 0, width, height, pts_us, data,
                });
                if platform.camera_failed() {
                    platform.set_camera_enabled(false, 0);
                    if tx_ctrl.send(ControlMessage::CameraState { enabled: false, code: 2 }).await.is_err() {
                        break;
                    }
                }
                continue;
            }
            ControlMessage::GamepadConnect { slot, connected } => {
                platform.gamepad_connect(slot, connected);
                continue;
            }
            ControlMessage::GamepadState {
                slot, buttons, left_trigger, right_trigger, thumb_lx, thumb_ly, thumb_rx, thumb_ry,
            } => {
                platform.gamepad_state(GamepadInputState {
                    slot, buttons, left_trigger, right_trigger, thumb_lx, thumb_ly, thumb_rx, thumb_ry,
                });
                continue;
            }
            _ => {}
        }

        // Resolve the current position per input event. Moving a window keeps the
        // session valid, while closing or resizing invalidates its input geometry.
        // Virtual primary display runs at (0,0) as the sole/primary screen, so let raw
        // relative mouse pass through natively (essential for 3D games and desktop feel).
        let clamp_region = region.filter(|r| !r.primary);
        let input_region = window.and_then(|w| platform.window_region(w)).or(clamp_region);
        let desktop = |x, y| input_region.map_or((x, y), |r| r.desktop(x, y));
        let target_at = |x, y| window.map_or(true, |w| {
            input_region.is_some_and(|r| r.contains(x, y)) && platform.window_contains_point(w, x, y)
        });
        let cursor_on_target = || platform.cursor_snapshot().is_some_and(|p| {
            input_region.is_some_and(|r| r.contains(p.x, p.y)) && target_at(p.x, p.y)
        });
        match msg {
            ControlMessage::Ping { client_ts_us } => {
                let server_ts_us = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_micros() as u64)
                    .unwrap_or(started.elapsed().as_micros() as u64);
                let _ = tx_ctrl.try_send(ControlMessage::Pong {
                    client_ts_us,
                    server_ts_us,
                });
            }
            ControlMessage::VideoControl {
                action,
                codec,
                fps,
                bitrate_kbps,
            } => match action {
                VideoControlAction::RequestKeyFrame => {
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::UpdateConfig => {
                    atomic_codec.store(codec as u8, Ordering::Relaxed);
                    if fps > 0 {
                        atomic_fps.store(fps.clamp(15, 120), Ordering::Relaxed);
                    }
                    if bitrate_kbps > 0 {
                        atomic_bitrate
                            .store(bitrate_kbps.clamp(1_000, 100_000), Ordering::Relaxed);
                    }
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::SetTransportTcp => {
                    use_tcp_video.store(true, Ordering::Relaxed);
                    state.transport_tcp.store(true, Ordering::Relaxed);
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::SetTransportUdp => {
                    use_tcp_video.store(false, Ordering::Relaxed);
                    state.transport_tcp.store(false, Ordering::Relaxed);
                    force_keyframe.store(true, Ordering::Relaxed);
                }
            },
            ControlMessage::AudioControl { enabled } => {
                audio_enabled.store(enabled, Ordering::Relaxed);
            }
            ControlMessage::MicControl { enabled } => {
                let (actual, code) = platform.set_mic_enabled(enabled);
                let state = ControlMessage::MicState { enabled: actual, code };
                if tx_ctrl.send(state).await.is_err() {
                    break;
                }
            }
            ControlMessage::MicAudioFrame { codec, sample_rate, channels, data, .. } => {
                platform.push_mic_audio(MicAudioPacket { codec, sample_rate, channels, data });
            }
            ControlMessage::MouseMoveRelative { dx, dy } => {
                if window_mode && input_region.is_none() { continue; }
                if let Some(r) = input_region {
                    if let Some(pos) = platform.cursor_snapshot() {
                        let (x, y) = if r.contains(pos.x, pos.y) {
                            (pos.x - r.x, pos.y - r.y)
                        } else {
                            (i32::from(r.width) / 2, i32::from(r.height) / 2)
                        };
                        let (x, y) = r.desktop(x + i32::from(dx), y + i32::from(dy));
                        platform.mouse_move_absolute(x, y);
                    }
                } else {
                    platform.mouse_move_relative(dx, dy);
                }
            }
            ControlMessage::MouseMoveAbsolute { x, y } => {
                if window_mode && input_region.is_none() { continue; }
                let (x, y) = desktop(x, y);
                platform.mouse_move_absolute(x, y);
            }
            ControlMessage::MouseButton { button, down } => {
                if down && (window_mode || region.is_some()) && !cursor_on_target() {
                    continue;
                }
                platform.mouse_button(button, down);
            }
            ControlMessage::MouseWheel { dx, dy } => {
                if (window_mode || region.is_some()) && !cursor_on_target() {
                    continue;
                }
                platform.mouse_wheel(dx, dy);
            }
            ControlMessage::KeyEvent { usb_hid, down } => {
                if down && window.is_some_and(|w| input_region.is_none()
                    || !platform.window_focused(w) || matches!(usb_hid, 0xe3 | 0xe7)) {
                    continue;
                }
                platform.key_event(usb_hid, down);
            }
            ControlMessage::TouchEvent { slot, phase, x, y } => {
                let (x, y) = desktop(x, y);
                if !target_at(x, y) {
                    if phase != TouchPhase::Down { platform.release_all_inputs(); }
                    continue;
                }
                platform.touch_event(slot, phase, x, y);
            }
            ControlMessage::PenEvent {
                phase,
                flags,
                x,
                y,
                pressure,
            } => {
                let (x, y) = desktop(x, y);
                if !target_at(x, y) {
                    if phase != TouchPhase::Down { platform.release_all_inputs(); }
                    continue;
                }
                platform.pen_event(phase, flags, x, y, pressure);
            }
            ControlMessage::QueryTextCaret => {
                let plat = platform.clone();
                let tx = tx_ctrl.clone();
                tokio::spawn(async move {
                    let rect = tokio::task::spawn_blocking(move || {
                        if window.is_some_and(|w| !plat.window_focused(w)) { return None; }
                        plat.focused_text_caret_rect()
                    })
                        .await
                        .ok()
                        .flatten();
                    let rect = rect.and_then(|mut caret| {
                        if window_mode && input_region.is_none() { return None; }
                        if let Some(r) = input_region {
                            if !r.contains(caret.left, caret.top) { return None; }
                            caret.left -= r.x;
                            caret.right -= r.x;
                            caret.top -= r.y;
                            caret.bottom -= r.y;
                        }
                        Some(caret)
                    });
                    let reply = match rect {
                        Some(r) => ControlMessage::TextCaretRect {
                            valid: true,
                            left: r.left,
                            top: r.top,
                            right: r.right,
                            bottom: r.bottom,
                        },
                        None => ControlMessage::TextCaretRect {
                            valid: false,
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        },
                    };
                    let _ = tx.send(reply).await;
                });
            }
            ControlMessage::ClipboardText(ref text) if text.len() <= 256 * 1024 => {
                let _ = clipboard_tx.try_send(msg);
            }
            ControlMessage::ClipboardImage(ref data) if data.len() <= zhichi_proto::MAX_CLIPBOARD_IMAGE => {
                let _ = clipboard_tx.try_send(msg);
            }
            ControlMessage::FileListRequest | ControlMessage::FileDownloadRequest { .. }
            | ControlMessage::FileOffer { .. } | ControlMessage::FileChunk { .. }
            | ControlMessage::FileComplete { .. } | ControlMessage::FileCancel { .. }
            | ControlMessage::FileAck { .. } => {
                transfers.handle(msg, &state, &tx_ctrl, &tx_bulk, &stop).await;
            }
            ControlMessage::SetPrivacyMode { enabled } if !window_mode => {
                let (actual, code) = platform.set_privacy_mode(enabled);
                let _ = tx_ctrl.try_send(ControlMessage::PrivacyModeState {
                    enabled: actual,
                    code,
                });
            }
            _ => {}
        }
    }

    stop.store(true, Ordering::Relaxed);
    stop_notify.notify_waiters();
    drop(transfers);
    drop(clipboard_tx);
    drop(tx_bulk);
    clipboard_task.abort();
    drop(session_mic);
    drop(session_camera);
    drop(session_gamepads);
    platform.release_all_inputs();
    {
        let mut slot = active_session_cancel.lock().unwrap();
        if matches!(slot.as_ref(), Some((s, _)) if Arc::ptr_eq(s, &stop)) {
            *slot = None;
        }
    }
    if active_token.load(Ordering::Relaxed) == session_token {
        if !window_mode && platform.is_privacy_mode_active() {
            let _ = platform.set_privacy_mode(false);
        }
        active_token.store(0, Ordering::Relaxed);
        *active_udp_peer.lock().unwrap() = None;
        *active_force_keyframe.lock().unwrap() = None;
        *state.connected_peer.lock().unwrap() = None;
        *state.active_codec.lock().unwrap() = None;
        state.current_fps.store(0, Ordering::Relaxed);
        *state.active_fps_override.lock().unwrap() = None;
        *state.active_bitrate_override.lock().unwrap() = None;
        *state.active_force_kf.lock().unwrap() = None;
    }
    cursor_task.abort();
    drop(tx_ctrl);
    drop(tx_audio);
    drop(tx_tcp_video);
    drop(tx_udp);
    // A stalled TCP peer must not hold a virtual display open after disconnect.
    if lease.is_some() || !window_mode { writer_task.abort(); }
    if window_mode {
        // Stop queueing data before draining the writer, while preserving the
        // window error message already enqueued by the video thread.
        let mut writer_task = writer_task;
        if tokio::time::timeout(Duration::from_secs(2), &mut writer_task).await.is_err() {
            writer_task.abort();
        }
    } else {
        let _ = writer_task.await;
    }
    let _ = udp_sender_task.await;
    if let Ok(handle) = audio_handle {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.join();
        })
        .await;
    }
    if let Ok(handle) = video_handle {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.join();
        })
        .await;
    }
    Ok(())
}

#[cfg(test)]
mod display_tests {
    use super::*;
    #[test]
    fn maps_negative_origin_and_clamps_to_last_pixel() {
        let r = DisplayRegion { monitor: 1, x: -2048, y: -100, width: 2048, height: 1536, primary: false };
        assert_eq!(r.desktop(i32::MIN, -1), (-2048, -100));
        assert_eq!(r.desktop(2048, i32::MAX), (-1, 1435));
        assert!(r.contains(-1, 1435));
        assert!(!r.contains(0, 0));
    }
}
