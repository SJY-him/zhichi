use anyhow::{Context, Result};
use bytes::Bytes;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use zhichi_proto::{
    parse_udp_bind_packet, read_control_message, verify_auth_hmac, write_control_message,
    ControlMessage, HostOs, MouseButtonKind, TouchPhase, VideoCodec, VideoControlAction,
    PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME,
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

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            tcp_port: default_tcp_port(),
            udp_port: default_udp_port(),
            secret: default_secret(),
            default_fps: default_fps(),
            default_bitrate_kbps: default_bitrate_kbps(),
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
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let raw = toml::to_string_pretty(&cfg)?;
            std::fs::write(path, raw)?;
            Ok(cfg)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VideoStreamConfig {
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

/// Platform-agnostic backend implemented by Windows 11 (`zhichi-host-win`)
/// and reserved for future macOS (`zhichi-host-macos`).
pub trait HostPlatform: Send + Sync + 'static {
    fn host_os(&self) -> HostOs;
    fn display_size(&self) -> (u16, u16);

    /// Runs the capture + hardware encode loop until `stop` becomes true.
    fn run_video_pipeline(
        &self,
        initial: VideoStreamConfig,
        stop: Arc<AtomicBool>,
        force_keyframe: Arc<AtomicBool>,
        target_fps: Arc<AtomicU8>,
        target_bitrate_kbps: Arc<AtomicU32>,
        on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()>;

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
    fn set_privacy_mode(&self, _enabled: bool) -> (bool, u8) {
        (false, 1)
    }
}

pub async fn run_server<P: HostPlatform>(config: HostConfig, platform: Arc<P>) -> Result<()> {
    let tcp_addr = format!("{}:{}", config.bind_addr, config.tcp_port);
    let udp_addr = format!("{}:{}", config.bind_addr, config.udp_port);

    let tcp_listener = TcpListener::bind(&tcp_addr)
        .await
        .with_context(|| format!("failed binding TCP {tcp_addr}"))?;
    let udp_socket = Arc::new(
        UdpSocket::bind(&udp_addr)
            .await
            .with_context(|| format!("failed binding UDP {udp_addr}"))?,
    );

    let (w, h) = platform.display_size();
    log::info!(
        "Zhichi host listening on TCP {tcp_addr}, UDP {udp_addr} (display {w}x{h})"
    );

    // Track current active session's UDP target address learned via 0xF0 bind packets.
    let active_token = Arc::new(AtomicU64::new(0));
    let active_udp_peer: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let active_force_keyframe: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));

    // Background UDP bind listener
    {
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
        });
    }

    loop {
        let (stream, peer_addr) = tcp_listener.accept().await?;
        let _ = stream.set_nodelay(true);
        log::info!("Incoming connection from {peer_addr}");

        let cfg = config.clone();
        let plat = platform.clone();
        let udp = udp_socket.clone();
        let tok = active_token.clone();
        let udp_peer = active_udp_peer.clone();
        let active_kf = active_force_keyframe.clone();

        tokio::spawn(async move {
            if let Err(e) = handle_session(
                stream,
                peer_addr,
                cfg,
                plat,
                udp,
                tok,
                udp_peer,
                active_kf,
            )
            .await
            {
                log::warn!("Session {peer_addr} ended with error: {e:#}");
            } else {
                log::info!("Session {peer_addr} closed cleanly");
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_session<P: HostPlatform>(
    stream: TcpStream,
    peer_addr: SocketAddr,
    config: HostConfig,
    platform: Arc<P>,
    udp_socket: Arc<UdpSocket>,
    active_token: Arc<AtomicU64>,
    active_udp_peer: Arc<Mutex<Option<SocketAddr>>>,
    active_force_keyframe: Arc<Mutex<Option<Arc<AtomicBool>>>>,
) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();

    let (disp_w, disp_h) = platform.display_size();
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
    }) = tokio::time::timeout(Duration::from_secs(10), read_control_message(&mut reader))
        .await
        .context("auth response timeout")??
    else {
        return Ok(());
    };

    if !verify_auth_hmac(&config.secret, &nonce, &hmac) {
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
        bitrate_kbps.clamp(1_000, 80_000)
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

    let (tx_ctrl, mut rx_ctrl) = mpsc::channel::<ControlMessage>(128);
    let stop = Arc::new(AtomicBool::new(false));
    let force_keyframe = Arc::new(AtomicBool::new(true));
    *active_force_keyframe.lock().unwrap() = Some(force_keyframe.clone());
    let use_tcp_video = Arc::new(AtomicBool::new(false));
    let atomic_fps = Arc::new(AtomicU8::new(fps));
    let atomic_bitrate = Arc::new(AtomicU32::new(bitrate));

    // TCP writer task
    let writer_stop = stop.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx_ctrl.recv().await {
            if let Err(e) = write_control_message(&mut writer, &msg).await {
                log::debug!("TCP write stopped: {e}");
                writer_stop.store(true, Ordering::Relaxed);
                break;
            }
        }
    });

    // Cursor 60Hz feedback task
    let cursor_task = {
        let stop = stop.clone();
        let plat = platform.clone();
        let tx = tx_ctrl.clone();
        tokio::spawn(async move {
            let mut last: Option<CursorSnapshot> = None;
            let mut ticker = tokio::time::interval(Duration::from_millis(16));
            while !stop.load(Ordering::Relaxed) {
                ticker.tick().await;
                if let Some(snap) = plat.cursor_snapshot() {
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
        let force_kf = force_keyframe.clone();
        let plat = platform.clone();
        let udp = udp_socket.clone();
        let udp_peer_ref = active_udp_peer.clone();
        let tcp_video_flag = use_tcp_video.clone();
        let tx_tcp = tx_ctrl.clone();
        let fps_ref = atomic_fps.clone();
        let br_ref = atomic_bitrate.clone();
        let rt_handle = tokio::runtime::Handle::current();

        std::thread::Builder::new()
            .name("zhichi-video".into())
            .spawn(move || {
                let initial = VideoStreamConfig {
                    codec: prefer_codec,
                    fps,
                    bitrate_kbps: bitrate,
                };
                let cb = Box::new(move |pkt: EncodedVideoPacket| {
                    let flags = if pkt.is_keyframe {
                        VIDEO_FLAG_KEYFRAME
                    } else {
                        0
                    };
                    let prefer_tcp = tcp_video_flag.load(Ordering::Relaxed);
                    let peer_udp = if prefer_tcp {
                        None
                    } else {
                        *udp_peer_ref.lock().unwrap()
                    };
                    if let Some(dst) = peer_udp {
                        let datagrams = zhichi_proto::packetize_udp_video_frame(
                            session_token,
                            pkt.frame_id,
                            pkt.codec,
                            flags,
                            pkt.pts_us,
                            &pkt.data,
                        );
                        let sock = udp.clone();
                        rt_handle.spawn(async move {
                            for d in datagrams {
                                let _ = sock.send_to(&d, dst).await;
                            }
                        });
                    } else {
                        let _ = tx_tcp.try_send(ControlMessage::VideoFrameTcp {
                            frame_id: pkt.frame_id,
                            codec: pkt.codec,
                            flags,
                            pts_us: pkt.pts_us,
                            data: pkt.data,
                        });
                    }
                });

                if let Err(e) = plat.run_video_pipeline(
                    initial,
                    stop.clone(),
                    force_kf,
                    fps_ref,
                    br_ref,
                    cb,
                ) {
                    log::error!("Video pipeline exited with error: {e:#}");
                    stop.store(true, Ordering::Relaxed);
                }
            })
    };

    // Main control message read loop
    let started = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let msg = match read_control_message(&mut reader).await {
            Ok(Some(m)) => m,
            Ok(None) => break,
            Err(e) => {
                log::debug!("Control read ended: {e}");
                break;
            }
        };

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
                fps,
                bitrate_kbps,
                ..
            } => match action {
                VideoControlAction::RequestKeyFrame => {
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::UpdateConfig => {
                    if fps > 0 {
                        atomic_fps.store(fps.clamp(15, 120), Ordering::Relaxed);
                    }
                    if bitrate_kbps > 0 {
                        atomic_bitrate
                            .store(bitrate_kbps.clamp(1_000, 80_000), Ordering::Relaxed);
                    }
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::SetTransportTcp => {
                    use_tcp_video.store(true, Ordering::Relaxed);
                    force_keyframe.store(true, Ordering::Relaxed);
                }
                VideoControlAction::SetTransportUdp => {
                    use_tcp_video.store(false, Ordering::Relaxed);
                    force_keyframe.store(true, Ordering::Relaxed);
                }
            },
            ControlMessage::MouseMoveRelative { dx, dy } => {
                platform.mouse_move_relative(dx, dy);
            }
            ControlMessage::MouseMoveAbsolute { x, y } => {
                platform.mouse_move_absolute(x, y);
            }
            ControlMessage::MouseButton { button, down } => {
                platform.mouse_button(button, down);
            }
            ControlMessage::MouseWheel { dx, dy } => {
                platform.mouse_wheel(dx, dy);
            }
            ControlMessage::KeyEvent { usb_hid, down } => {
                platform.key_event(usb_hid, down);
            }
            ControlMessage::TouchEvent { slot, phase, x, y } => {
                platform.touch_event(slot, phase, x, y);
            }
            ControlMessage::PenEvent {
                phase,
                flags,
                x,
                y,
                pressure,
            } => {
                platform.pen_event(phase, flags, x, y, pressure);
            }
            ControlMessage::QueryTextCaret => {
                let plat = platform.clone();
                let tx = tx_ctrl.clone();
                tokio::spawn(async move {
                    let rect = tokio::task::spawn_blocking(move || plat.focused_text_caret_rect())
                        .await
                        .ok()
                        .flatten();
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
            ControlMessage::ClipboardText(text) => {
                platform.set_clipboard_text(&text);
            }
            ControlMessage::SetPrivacyMode { enabled } => {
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
    platform.release_all_inputs();
    if active_token.load(Ordering::Relaxed) == session_token {
        active_token.store(0, Ordering::Relaxed);
        *active_udp_peer.lock().unwrap() = None;
        *active_force_keyframe.lock().unwrap() = None;
    }
    cursor_task.abort();
    drop(tx_ctrl);
    let _ = writer_task.await;
    if let Ok(handle) = video_handle {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.join();
        })
        .await;
    }
    Ok(())
}
