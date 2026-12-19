use anyhow::{bail, ensure, Context, Result};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u16 = 4;
pub const MAX_GAMEPAD_SLOTS: u8 = 4;
pub const MAX_WINDOW_CHOICES: usize = 64;
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
pub const UDP_MAGIC_BIND: u8 = 0xF0;
pub const UDP_MAGIC_VIDEO_CHUNK: u8 = 0xF1;
pub const UDP_VIDEO_HEADER_LEN: usize = 27;
pub const UDP_VIDEO_MAX_CHUNK_PAYLOAD: usize = 1180;

pub const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
pub const CAMERA_FLAG_KEYFRAME: u8 = 0x01;
pub const MAX_CAMERA_FRAME: usize = 2 * 1024 * 1024;

type HmacSha256 = Hmac<Sha256>;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Windows = 1,
    MacOs = 2,
}

impl TryFrom<u8> for HostOs {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Windows),
            2 => Ok(Self::MacOs),
            _ => bail!("unknown host os: {value}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum VideoCodec {
    H265 = 1,
    H264 = 2,
    H265_444 = 3,
}

impl TryFrom<u8> for VideoCodec {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::H265),
            2 => Ok(Self::H264),
            3 => Ok(Self::H265_444),
            _ => bail!("unknown video codec: {value}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Pcm16Le = 1,
    Opus = 2,
}

impl TryFrom<u8> for AudioCodec {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Pcm16Le),
            2 => Ok(Self::Opus),
            _ => bail!("unknown audio codec: {value}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButtonKind {
    Left = 1,
    Right = 2,
    Middle = 3,
    Back = 4,
    Forward = 5,
}

impl TryFrom<u8> for MouseButtonKind {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Left),
            2 => Ok(Self::Right),
            3 => Ok(Self::Middle),
            4 => Ok(Self::Back),
            5 => Ok(Self::Forward),
            _ => bail!("unknown mouse button: {value}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
}

impl TryFrom<u8> for TouchPhase {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Down),
            1 => Ok(Self::Move),
            2 => Ok(Self::Up),
            3 => Ok(Self::Cancel),
            _ => bail!("unknown touch phase: {value}"),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoControlAction {
    RequestKeyFrame = 1,
    UpdateConfig = 2,
    SetTransportTcp = 3,
    SetTransportUdp = 4,
}

impl TryFrom<u8> for VideoControlAction {
    type Error = anyhow::Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::RequestKeyFrame),
            2 => Ok(Self::UpdateConfig),
            3 => Ok(Self::SetTransportTcp),
            4 => Ok(Self::SetTransportUdp),
            _ => bail!("unknown video control action: {value}"),
        }
    }
}

pub const MAX_CLIPBOARD_IMAGE: usize = 12 * 1024 * 1024;

pub fn clipboard_hash(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    Sha256::digest(data).into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFileEntry {
    pub name: String,
    pub size: u64,
    pub modified_unix_ms: u64,
}

fn read_file_name(buf: &mut Bytes) -> Result<String> {
    ensure!(buf.len() >= 2, "missing name length");
    let n = buf.get_u16() as usize;
    ensure!(n > 0 && n <= buf.len(), "invalid name length");
    Ok(std::str::from_utf8(&buf.split_to(n))?.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    AuthChallenge {
        version: u16,
        nonce: [u8; 32],
        host_os: HostOs,
        width: u16,
        height: u16,
    },
    AuthResponse {
        hmac: [u8; 32],
        client_udp_port: u16,
        prefer_codec: VideoCodec,
        target_fps: u8,
        bitrate_kbps: u32,
        display: Option<(u16, u16)>,
        display_primary: bool,
        window_mode: bool,
    },
    DisplayUnavailable,
    WindowList(Vec<String>),
    WindowSelect(u16),
    WindowUnavailable,
    WindowCaptureFailed,
    AuthResult {
        ok: bool,
        server_udp_port: u16,
        codec: VideoCodec,
        width: u16,
        height: u16,
        session_token: u64,
    },
    Ping {
        client_ts_us: u64,
    },
    Pong {
        client_ts_us: u64,
        server_ts_us: u64,
    },
    VideoControl {
        action: VideoControlAction,
        codec: VideoCodec,
        fps: u8,
        bitrate_kbps: u32,
    },
    VideoFrameTcp {
        frame_id: u32,
        codec: VideoCodec,
        flags: u8,
        pts_us: u64,
        data: Bytes,
    },
    AudioFrame {
        seq: u32,
        codec: AudioCodec,
        sample_rate: u32,
        channels: u8,
        pts_us: u64,
        data: Bytes,
    },
    AudioControl {
        enabled: bool,
    },
    MicAudioFrame {
        seq: u32,
        codec: AudioCodec,
        sample_rate: u32,
        channels: u8,
        pts_us: u64,
        data: Bytes,
    },
    MicControl {
        enabled: bool,
    },
    MicState {
        enabled: bool,
        code: u8,
    },
    CameraControl { enabled: bool, facing: u8 },
    CameraState { enabled: bool, code: u8 },
    CameraFrame {
        seq: u32,
        flags: u8,
        width: u16,
        height: u16,
        pts_us: u64,
        data: Bytes,
    },
    MouseMoveRelative {
        dx: i16,
        dy: i16,
    },
    MouseMoveAbsolute {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: MouseButtonKind,
        down: bool,
    },
    MouseWheel {
        dx: i16,
        dy: i16,
    },
    KeyEvent {
        usb_hid: u16,
        down: bool,
    },
    TouchEvent {
        slot: u8,
        phase: TouchPhase,
        x: i32,
        y: i32,
    },
    PenEvent {
        phase: TouchPhase,
        flags: u8,
        x: i32,
        y: i32,
        pressure: u16,
    },
    GamepadConnect {
        slot: u8,
        connected: bool,
    },
    GamepadState {
        slot: u8,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    },
    GamepadRumble {
        slot: u8,
        large_motor: u8,
        small_motor: u8,
    },
    CursorState {
        visible: bool,
        x: i32,
        y: i32,
    },
    QueryTextCaret,
    TextCaretRect {
        valid: bool,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    },
    ClipboardText(String),
    ClipboardImage(Bytes),
    FileListRequest,
    FileListResponse(Vec<SharedFileEntry>),
    FileDownloadRequest { transfer_id: u32, name: String },
    FileOffer { transfer_id: u32, name: String, size: u64 },
    FileChunk { transfer_id: u32, offset: u64, data: Bytes },
    FileComplete { transfer_id: u32 },
    FileAck { transfer_id: u32, ok: bool, message: String },
    FileCancel { transfer_id: u32 },
    SetPrivacyMode {
        enabled: bool,
    },
    PrivacyModeState {
        enabled: bool,
        code: u8,
    },
}

/// Computes HMAC-SHA256(secret, "zhichi-v1" || nonce).
pub fn compute_auth_hmac(secret: &str, nonce: &[u8; 32]) -> [u8; 32] {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(b"zhichi-v1");
    mac.update(nonce);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

pub fn verify_auth_hmac(secret: &str, nonce: &[u8; 32], provided: &[u8; 32]) -> bool {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(b"zhichi-v1");
    mac.update(nonce);
    mac.verify_slice(provided).is_ok()
}

/// Bind the requested display mode to this handshake. A legacy response cannot
/// be turned into a request to attach a monitor (or vice versa).
pub fn verify_display_hmac(
    secret: &str,
    nonce: &[u8; 32],
    provided: &[u8; 32],
    width: u16,
    height: u16,
    fps: u8,
) -> bool {
    verify_display_hmac_domain(secret, b"zhichi-display-v2", nonce, provided, width, height, fps)
}

pub fn verify_primary_display_hmac(
    secret: &str,
    nonce: &[u8; 32],
    provided: &[u8; 32],
    width: u16,
    height: u16,
    fps: u8,
) -> bool {
    verify_display_hmac_domain(
        secret,
        b"zhichi-primary-display-v4",
        nonce,
        provided,
        width,
        height,
        fps,
    )
}

fn verify_display_hmac_domain(
    secret: &str,
    domain: &[u8],
    nonce: &[u8; 32],
    provided: &[u8; 32],
    width: u16,
    height: u16,
    fps: u8,
) -> bool {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("valid HMAC key");
    mac.update(domain);
    mac.update(nonce);
    mac.update(&width.to_be_bytes());
    mac.update(&height.to_be_bytes());
    mac.update(&[fps]);
    mac.verify_slice(provided).is_ok()
}

pub fn verify_window_hmac(secret: &str, nonce: &[u8; 32], provided: &[u8; 32]) -> bool {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("valid HMAC key");
    mac.update(b"zhichi-window-v3");
    mac.update(nonce);
    mac.verify_slice(provided).is_ok()
}

impl ControlMessage {
    pub fn encode(&self) -> Bytes {
        let mut body = BytesMut::with_capacity(64);
        match self {
            Self::AuthChallenge {
                version,
                nonce,
                host_os,
                width,
                height,
            } => {
                body.put_u8(0x01);
                body.put_u16(*version);
                body.put_slice(nonce);
                body.put_u8(*host_os as u8);
                body.put_u16(*width);
                body.put_u16(*height);
            }
            Self::AuthResponse {
                hmac,
                client_udp_port,
                prefer_codec,
                target_fps,
                bitrate_kbps,
                display,
                display_primary,
                window_mode,
            } => {
                body.put_u8(0x02);
                body.put_slice(hmac);
                body.put_u16(*client_udp_port);
                body.put_u8(*prefer_codec as u8);
                body.put_u8(*target_fps);
                body.put_u32(*bitrate_kbps);
                if *window_mode {
                    body.put_u8(1);
                } else if let Some((width, height)) = display {
                    body.put_u16(*width);
                    body.put_u16(*height);
                    if *display_primary {
                        body.put_u8(1);
                    }
                }
            }
            Self::DisplayUnavailable => body.put_u8(0x06),
            Self::WindowList(titles) => {
                body.put_u8(0x07);
                body.put_u16(titles.len().min(MAX_WINDOW_CHOICES) as u16);
                for title in titles.iter().take(MAX_WINDOW_CHOICES) {
                    let len = title.char_indices().take_while(|(i, c)| i + c.len_utf8() <= 1024)
                        .last().map_or(0, |(i, c)| i + c.len_utf8());
                    body.put_u16(len as u16);
                    body.put_slice(&title.as_bytes()[..len]);
                }
            }
            Self::WindowSelect(index) => {
                body.put_u8(0x08);
                body.put_u16(*index);
            }
            Self::WindowUnavailable => body.put_u8(0x09),
            Self::WindowCaptureFailed => body.put_u8(0x0a),
            Self::AuthResult {
                ok,
                server_udp_port,
                codec,
                width,
                height,
                session_token,
            } => {
                body.put_u8(0x03);
                body.put_u8(if *ok { 1 } else { 0 });
                body.put_u16(*server_udp_port);
                body.put_u8(*codec as u8);
                body.put_u16(*width);
                body.put_u16(*height);
                body.put_u64(*session_token);
            }
            Self::Ping { client_ts_us } => {
                body.put_u8(0x04);
                body.put_u64(*client_ts_us);
            }
            Self::Pong {
                client_ts_us,
                server_ts_us,
            } => {
                body.put_u8(0x05);
                body.put_u64(*client_ts_us);
                body.put_u64(*server_ts_us);
            }
            Self::VideoControl {
                action,
                codec,
                fps,
                bitrate_kbps,
            } => {
                body.put_u8(0x10);
                body.put_u8(*action as u8);
                body.put_u8(*codec as u8);
                body.put_u8(*fps);
                body.put_u32(*bitrate_kbps);
            }
            Self::VideoFrameTcp {
                frame_id,
                codec,
                flags,
                pts_us,
                data,
            } => {
                body.reserve(15 + data.len());
                body.put_u8(0x11);
                body.put_u32(*frame_id);
                body.put_u8(*codec as u8);
                body.put_u8(*flags);
                body.put_u64(*pts_us);
                body.put_slice(data);
            }
            Self::AudioFrame {
                seq, codec, sample_rate, channels, pts_us, data,
            }
            | Self::MicAudioFrame {
                seq,
                codec,
                sample_rate,
                channels,
                pts_us,
                data,
            } => {
                body.reserve(19 + data.len());
                body.put_u8(if matches!(self, Self::MicAudioFrame { .. }) { 0x14 } else { 0x12 });
                body.put_u32(*seq);
                body.put_u8(*codec as u8);
                body.put_u32(*sample_rate);
                body.put_u8(*channels);
                body.put_u64(*pts_us);
                body.put_slice(data);
            }
            Self::AudioControl { enabled } => {
                body.put_u8(0x13);
                body.put_u8(if *enabled { 1 } else { 0 });
            }
            Self::MicControl { enabled } => {
                body.put_u8(0x15);
                body.put_u8(u8::from(*enabled));
            }
            Self::MicState { enabled, code } => {
                body.put_u8(0x16);
                body.put_u8(u8::from(*enabled));
                body.put_u8(*code);
            }
            Self::CameraControl { enabled, facing } => {
                body.put_slice(&[0x17, u8::from(*enabled), *facing]);
            }
            Self::CameraState { enabled, code } => {
                body.put_slice(&[0x18, u8::from(*enabled), *code]);
            }
            Self::CameraFrame { seq, flags, width, height, pts_us, data } => {
                body.put_u8(0x19);
                body.put_u32(*seq);
                body.put_u8(*flags);
                body.put_u16(*width);
                body.put_u16(*height);
                body.put_u64(*pts_us);
                body.put_slice(data);
            }
            Self::MouseMoveRelative { dx, dy } => {
                body.put_u8(0x20);
                body.put_i16(*dx);
                body.put_i16(*dy);
            }
            Self::MouseMoveAbsolute { x, y } => {
                body.put_u8(0x21);
                body.put_i32(*x);
                body.put_i32(*y);
            }
            Self::MouseButton { button, down } => {
                body.put_u8(0x22);
                body.put_u8(*button as u8);
                body.put_u8(if *down { 1 } else { 0 });
            }
            Self::MouseWheel { dx, dy } => {
                body.put_u8(0x23);
                body.put_i16(*dx);
                body.put_i16(*dy);
            }
            Self::KeyEvent { usb_hid, down } => {
                body.put_u8(0x24);
                body.put_u16(*usb_hid);
                body.put_u8(if *down { 1 } else { 0 });
            }
            Self::TouchEvent { slot, phase, x, y } => {
                body.put_u8(0x25);
                body.put_u8(*slot);
                body.put_u8(*phase as u8);
                body.put_i32(*x);
                body.put_i32(*y);
            }
            Self::PenEvent {
                phase,
                flags,
                x,
                y,
                pressure,
            } => {
                body.put_u8(0x26);
                body.put_u8(*phase as u8);
                body.put_u8(*flags);
                body.put_i32(*x);
                body.put_i32(*y);
                body.put_u16(*pressure);
            }
            Self::GamepadConnect { slot, connected } => {
                body.extend_from_slice(&[0x27, *slot, u8::from(*connected)]);
            }
            Self::GamepadState {
                slot, buttons, left_trigger, right_trigger, thumb_lx, thumb_ly, thumb_rx, thumb_ry,
            } => {
                body.put_u8(0x28);
                body.put_u8(*slot);
                body.put_u16(*buttons);
                body.put_u8(*left_trigger);
                body.put_u8(*right_trigger);
                body.put_i16(*thumb_lx);
                body.put_i16(*thumb_ly);
                body.put_i16(*thumb_rx);
                body.put_i16(*thumb_ry);
            }
            Self::GamepadRumble { slot, large_motor, small_motor } => {
                body.extend_from_slice(&[0x29, *slot, *large_motor, *small_motor]);
            }
            Self::CursorState { visible, x, y } => {
                body.put_u8(0x30);
                body.put_u8(if *visible { 1 } else { 0 });
                body.put_i32(*x);
                body.put_i32(*y);
            }
            Self::QueryTextCaret => {
                body.put_u8(0x31);
            }
            Self::TextCaretRect {
                valid,
                left,
                top,
                right,
                bottom,
            } => {
                body.put_u8(0x32);
                body.put_u8(if *valid { 1 } else { 0 });
                body.put_i32(*left);
                body.put_i32(*top);
                body.put_i32(*right);
                body.put_i32(*bottom);
            }
            Self::ClipboardText(text) => {
                let bytes = text.as_bytes();
                body.reserve(1 + bytes.len());
                body.put_u8(0x40);
                body.put_slice(bytes);
            }
            Self::ClipboardImage(data) => {
                body.put_u8(0x43);
                body.put_slice(data);
            }
            Self::FileListRequest => body.put_u8(0x50),
            Self::FileListResponse(entries) => {
                body.put_u8(0x51);
                body.put_u16(entries.len().min(256) as u16);
                for entry in entries.iter().take(256) {
                    body.put_u16(entry.name.len() as u16);
                    body.put_slice(entry.name.as_bytes());
                    body.put_u64(entry.size);
                    body.put_u64(entry.modified_unix_ms);
                }
            }
            Self::FileDownloadRequest { transfer_id, name } => {
                body.put_u8(0x52);
                body.put_u32(*transfer_id);
                body.put_slice(name.as_bytes());
            }
            Self::FileOffer { transfer_id, name, size } => {
                body.put_u8(0x53);
                body.put_u32(*transfer_id);
                body.put_u64(*size);
                body.put_u16(name.len() as u16);
                body.put_slice(name.as_bytes());
            }
            Self::FileChunk { transfer_id, offset, data } => {
                body.put_u8(0x54);
                body.put_u32(*transfer_id);
                body.put_u64(*offset);
                body.put_slice(data);
            }
            Self::FileComplete { transfer_id } | Self::FileCancel { transfer_id } => {
                body.put_u8(if matches!(self, Self::FileComplete { .. }) { 0x55 } else { 0x57 });
                body.put_u32(*transfer_id);
            }
            Self::FileAck { transfer_id, ok, message } => {
                body.put_u8(0x56);
                body.put_u32(*transfer_id);
                body.put_u8(u8::from(*ok));
                body.put_slice(message.as_bytes());
            }
            Self::SetPrivacyMode { enabled } => {
                body.put_u8(0x41);
                body.put_u8(if *enabled { 1 } else { 0 });
            }
            Self::PrivacyModeState { enabled, code } => {
                body.put_u8(0x42);
                body.put_u8(if *enabled { 1 } else { 0 });
                body.put_u8(*code);
            }
        }

        let mut frame = BytesMut::with_capacity(4 + body.len());
        frame.put_u32(body.len() as u32);
        frame.put_slice(&body);
        frame.freeze()
    }

    pub fn decode(mut buf: Bytes) -> Result<Self> {
        ensure!(!buf.is_empty(), "empty control message");
        let msg_type = buf.get_u8();
        match msg_type {
            0x01 => {
                ensure!(buf.remaining() == 39, "invalid AuthChallenge length");
                let version = buf.get_u16();
                let mut nonce = [0u8; 32];
                buf.copy_to_slice(&mut nonce);
                let host_os = HostOs::try_from(buf.get_u8())?;
                let width = buf.get_u16();
                let height = buf.get_u16();
                Ok(Self::AuthChallenge {
                    version,
                    nonce,
                    host_os,
                    width,
                    height,
                })
            }
            0x02 => {
                ensure!(
                    matches!(buf.remaining(), 40 | 41 | 44 | 45),
                    "invalid AuthResponse length"
                );
                let mut hmac = [0u8; 32];
                buf.copy_to_slice(&mut hmac);
                let client_udp_port = buf.get_u16();
                let prefer_codec = VideoCodec::try_from(buf.get_u8())?;
                let target_fps = buf.get_u8();
                let bitrate_kbps = buf.get_u32();
                let window_mode = buf.remaining() == 1;
                if window_mode {
                    ensure!(buf.get_u8() == 1, "invalid window mode");
                }
                let (display, display_primary) = match buf.remaining() {
                    4 => (Some((buf.get_u16(), buf.get_u16())), false),
                    5 => {
                        let w = buf.get_u16();
                        let h = buf.get_u16();
                        ensure!(buf.get_u8() == 1, "invalid display flags");
                        (Some((w, h)), true)
                    }
                    _ => (None, false),
                };
                Ok(Self::AuthResponse {
                    hmac,
                    client_udp_port,
                    prefer_codec,
                    target_fps,
                    bitrate_kbps,
                    window_mode,
                    display,
                    display_primary,
                })
            }
            0x06 if buf.is_empty() => Ok(Self::DisplayUnavailable),
            0x07 => {
                ensure!(buf.remaining() >= 2, "missing window count");
                let count = buf.get_u16() as usize;
                ensure!(count <= MAX_WINDOW_CHOICES, "too many windows");
                let mut titles = Vec::with_capacity(count);
                for _ in 0..count {
                    ensure!(buf.remaining() >= 2, "missing title length");
                    let len = buf.get_u16() as usize;
                    ensure!(len <= 1024 && len <= buf.remaining(), "invalid title length");
                    titles.push(String::from_utf8(buf.split_to(len).to_vec())?);
                }
                ensure!(buf.is_empty(), "unexpected window list data");
                Ok(Self::WindowList(titles))
            }
            0x08 if buf.remaining() == 2 => Ok(Self::WindowSelect(buf.get_u16())),
            0x09 if buf.is_empty() => Ok(Self::WindowUnavailable),
            0x0a if buf.is_empty() => Ok(Self::WindowCaptureFailed),
            0x03 => {
                ensure!(buf.remaining() == 16, "invalid AuthResult length");
                let ok = buf.get_u8() != 0;
                let server_udp_port = buf.get_u16();
                let codec = VideoCodec::try_from(buf.get_u8())?;
                let width = buf.get_u16();
                let height = buf.get_u16();
                let session_token = buf.get_u64();
                Ok(Self::AuthResult {
                    ok,
                    server_udp_port,
                    codec,
                    width,
                    height,
                    session_token,
                })
            }
            0x04 => {
                ensure!(buf.remaining() == 8, "invalid Ping length");
                Ok(Self::Ping {
                    client_ts_us: buf.get_u64(),
                })
            }
            0x05 => {
                ensure!(buf.remaining() == 16, "invalid Pong length");
                Ok(Self::Pong {
                    client_ts_us: buf.get_u64(),
                    server_ts_us: buf.get_u64(),
                })
            }
            0x10 => {
                ensure!(buf.remaining() == 7, "invalid VideoControl length");
                let action = VideoControlAction::try_from(buf.get_u8())?;
                let codec = VideoCodec::try_from(buf.get_u8())?;
                let fps = buf.get_u8();
                let bitrate_kbps = buf.get_u32();
                Ok(Self::VideoControl {
                    action,
                    codec,
                    fps,
                    bitrate_kbps,
                })
            }
            0x11 => {
                ensure!(buf.remaining() >= 14, "invalid VideoFrameTcp length");
                let frame_id = buf.get_u32();
                let codec = VideoCodec::try_from(buf.get_u8())?;
                let flags = buf.get_u8();
                let pts_us = buf.get_u64();
                Ok(Self::VideoFrameTcp {
                    frame_id,
                    codec,
                    flags,
                    pts_us,
                    data: buf,
                })
            }
            0x12 | 0x14 => {
                ensure!(buf.remaining() >= 18, "invalid AudioFrame length");
                let seq = buf.get_u32();
                let codec = AudioCodec::try_from(buf.get_u8())?;
                let sample_rate = buf.get_u32();
                let channels = buf.get_u8();
                let pts_us = buf.get_u64();
                if msg_type == 0x14 {
                    return Ok(Self::MicAudioFrame {
                        seq, codec, sample_rate, channels, pts_us, data: buf,
                    });
                }
                Ok(Self::AudioFrame {
                    seq,
                    codec,
                    sample_rate,
                    channels,
                    pts_us,
                    data: buf,
                })
            }
            0x13 => {
                ensure!(buf.remaining() == 1, "invalid AudioControl length");
                Ok(Self::AudioControl {
                    enabled: buf.get_u8() != 0,
                })
            }
            0x15 | 0x16 => {
                let state = msg_type == 0x16;
                ensure!(buf.remaining() == 1 + usize::from(state), "invalid mic control length");
                let flag = buf.get_u8();
                ensure!(flag <= 1, "invalid mic enabled flag");
                let enabled = flag == 1;
                if state {
                    Ok(Self::MicState { enabled, code: buf.get_u8() })
                } else {
                    Ok(Self::MicControl { enabled })
                }
            }
            0x17 | 0x18 => {
                ensure!(buf.remaining() == 2, "invalid camera control length");
                let flag = buf.get_u8();
                ensure!(flag <= 1, "invalid camera enabled flag");
                let enabled = flag == 1;
                let value = buf.get_u8();
                if msg_type == 0x17 {
                    ensure!(value <= 1, "invalid camera facing");
                    Ok(Self::CameraControl { enabled, facing: value })
                } else {
                    Ok(Self::CameraState { enabled, code: value })
                }
            }
            0x19 => {
                ensure!((18..=17 + MAX_CAMERA_FRAME).contains(&buf.remaining()), "invalid camera frame length");
                Ok(Self::CameraFrame {
                    seq: buf.get_u32(),
                    flags: buf.get_u8(),
                    width: buf.get_u16(),
                    height: buf.get_u16(),
                    pts_us: buf.get_u64(),
                    data: buf,
                })
            }
            0x20 => {
                ensure!(buf.remaining() == 4, "invalid MouseMoveRelative length");
                Ok(Self::MouseMoveRelative {
                    dx: buf.get_i16(),
                    dy: buf.get_i16(),
                })
            }
            0x21 => {
                ensure!(buf.remaining() == 8, "invalid MouseMoveAbsolute length");
                Ok(Self::MouseMoveAbsolute {
                    x: buf.get_i32(),
                    y: buf.get_i32(),
                })
            }
            0x22 => {
                ensure!(buf.remaining() == 2, "invalid MouseButton length");
                Ok(Self::MouseButton {
                    button: MouseButtonKind::try_from(buf.get_u8())?,
                    down: buf.get_u8() != 0,
                })
            }
            0x23 => {
                ensure!(buf.remaining() == 4, "invalid MouseWheel length");
                Ok(Self::MouseWheel {
                    dx: buf.get_i16(),
                    dy: buf.get_i16(),
                })
            }
            0x24 => {
                ensure!(buf.remaining() == 3, "invalid KeyEvent length");
                Ok(Self::KeyEvent {
                    usb_hid: buf.get_u16(),
                    down: buf.get_u8() != 0,
                })
            }
            0x25 => {
                ensure!(buf.remaining() == 10, "invalid TouchEvent length");
                Ok(Self::TouchEvent {
                    slot: buf.get_u8(),
                    phase: TouchPhase::try_from(buf.get_u8())?,
                    x: buf.get_i32(),
                    y: buf.get_i32(),
                })
            }
            0x26 => {
                ensure!(buf.remaining() == 12, "invalid PenEvent length");
                Ok(Self::PenEvent {
                    phase: TouchPhase::try_from(buf.get_u8())?,
                    flags: buf.get_u8(),
                    x: buf.get_i32(),
                    y: buf.get_i32(),
                    pressure: buf.get_u16(),
                })
            }
            0x27 => {
                ensure!(buf.remaining() == 2, "invalid GamepadConnect length");
                let slot = buf.get_u8();
                let connected = buf.get_u8();
                ensure!(slot < MAX_GAMEPAD_SLOTS && connected <= 1, "invalid GamepadConnect");
                Ok(Self::GamepadConnect { slot, connected: connected == 1 })
            }
            0x28 => {
                ensure!(buf.remaining() == 13, "invalid GamepadState length");
                let slot = buf.get_u8();
                ensure!(slot < MAX_GAMEPAD_SLOTS, "invalid gamepad slot");
                Ok(Self::GamepadState {
                    slot,
                    buttons: buf.get_u16(),
                    left_trigger: buf.get_u8(),
                    right_trigger: buf.get_u8(),
                    thumb_lx: buf.get_i16(),
                    thumb_ly: buf.get_i16(),
                    thumb_rx: buf.get_i16(),
                    thumb_ry: buf.get_i16(),
                })
            }
            0x29 => {
                ensure!(buf.remaining() == 3, "invalid GamepadRumble length");
                let slot = buf.get_u8();
                ensure!(slot < MAX_GAMEPAD_SLOTS, "invalid gamepad slot");
                Ok(Self::GamepadRumble {
                    slot,
                    large_motor: buf.get_u8(),
                    small_motor: buf.get_u8(),
                })
            }
            0x30 => {
                ensure!(buf.remaining() == 9, "invalid CursorState length");
                Ok(Self::CursorState {
                    visible: buf.get_u8() != 0,
                    x: buf.get_i32(),
                    y: buf.get_i32(),
                })
            }
            0x31 => Ok(Self::QueryTextCaret),
            0x32 => {
                ensure!(buf.remaining() == 17, "invalid TextCaretRect length");
                Ok(Self::TextCaretRect {
                    valid: buf.get_u8() != 0,
                    left: buf.get_i32(),
                    top: buf.get_i32(),
                    right: buf.get_i32(),
                    bottom: buf.get_i32(),
                })
            }
            0x40 => {
                let text = String::from_utf8(buf.to_vec()).context("invalid utf-8 clipboard")?;
                Ok(Self::ClipboardText(text))
            }
            0x41 => {
                ensure!(buf.remaining() == 1, "invalid SetPrivacyMode length");
                Ok(Self::SetPrivacyMode {
                    enabled: buf.get_u8() != 0,
                })
            }
            0x42 => {
                ensure!(buf.remaining() == 2, "invalid PrivacyModeState length");
                Ok(Self::PrivacyModeState {
                    enabled: buf.get_u8() != 0,
                    code: buf.get_u8(),
                })
            }
            0x43 => {
                ensure!((1..=MAX_CLIPBOARD_IMAGE).contains(&buf.len()), "invalid image length");
                Ok(Self::ClipboardImage(buf))
            }
            0x50 => {
                ensure!(buf.is_empty(), "unexpected list payload");
                Ok(Self::FileListRequest)
            }
            0x51 => {
                ensure!(buf.len() >= 2, "missing file count");
                let count = buf.get_u16() as usize;
                ensure!(count <= 256, "too many files");
                let mut entries = Vec::with_capacity(count);
                for _ in 0..count {
                    let name = read_file_name(&mut buf)?;
                    ensure!(buf.len() >= 16, "missing file metadata");
                    entries.push(SharedFileEntry {
                        name, size: buf.get_u64(), modified_unix_ms: buf.get_u64(),
                    });
                }
                ensure!(buf.is_empty(), "trailing list payload");
                Ok(Self::FileListResponse(entries))
            }
            0x52 => {
                ensure!(buf.len() > 4, "invalid download request");
                let transfer_id = buf.get_u32();
                Ok(Self::FileDownloadRequest { transfer_id, name: std::str::from_utf8(&buf)?.into() })
            }
            0x53 => {
                ensure!(buf.len() >= 14, "short offer");
                let transfer_id = buf.get_u32();
                let size = buf.get_u64();
                let name = read_file_name(&mut buf)?;
                ensure!(buf.is_empty(), "trailing offer payload");
                Ok(Self::FileOffer { transfer_id, name, size })
            }
            0x54 => {
                ensure!(buf.len() > 12, "empty or short chunk");
                Ok(Self::FileChunk { transfer_id: buf.get_u32(), offset: buf.get_u64(), data: buf })
            }
            0x55 | 0x57 => {
                ensure!(buf.len() == 4, "invalid transfer id");
                let transfer_id = buf.get_u32();
                Ok(if msg_type == 0x55 {
                    Self::FileComplete { transfer_id }
                } else {
                    Self::FileCancel { transfer_id }
                })
            }
            0x56 => {
                ensure!(buf.len() >= 5, "short acknowledgement");
                let transfer_id = buf.get_u32();
                let status = buf.get_u8();
                ensure!(status <= 1, "invalid acknowledgement");
                Ok(Self::FileAck {
                    transfer_id, ok: status == 1, message: std::str::from_utf8(&buf)?.into(),
                })
            }
            _ => bail!("unknown control message type: 0x{msg_type:02X}"),
        }
    }
}

pub async fn write_control_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &ControlMessage,
) -> Result<()> {
    let bytes = msg.encode();
    writer.write_all(&bytes).await?;
    Ok(())
}

pub async fn read_control_message<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<ControlMessage>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    ensure!(len > 0 && len <= MAX_FRAME_LEN, "invalid frame length: {len}");
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let msg = ControlMessage::decode(Bytes::from(payload))?;
    Ok(Some(msg))
}

/// Splits an encoded Annex-B video frame into UDP datagrams <= 1220 bytes.
pub fn packetize_udp_video_frame(
    session_token: u64,
    frame_id: u32,
    codec: VideoCodec,
    flags: u8,
    pts_us: u64,
    annexb: &[u8],
) -> Vec<Bytes> {
    if annexb.is_empty() {
        return Vec::new();
    }
    let chunk_cnt = ((annexb.len() + UDP_VIDEO_MAX_CHUNK_PAYLOAD - 1)
        / UDP_VIDEO_MAX_CHUNK_PAYLOAD)
        .min(u16::MAX as usize) as u16;
    let mut out = Vec::with_capacity(chunk_cnt as usize);
    for (idx, chunk) in annexb.chunks(UDP_VIDEO_MAX_CHUNK_PAYLOAD).enumerate() {
        if idx >= u16::MAX as usize {
            break;
        }
        let mut pkt = BytesMut::with_capacity(UDP_VIDEO_HEADER_LEN + chunk.len());
        pkt.put_u8(UDP_MAGIC_VIDEO_CHUNK);
        pkt.put_u64(session_token);
        pkt.put_u32(frame_id);
        pkt.put_u16(idx as u16);
        pkt.put_u16(chunk_cnt);
        pkt.put_u8(codec as u8);
        pkt.put_u8(flags);
        pkt.put_u64(pts_us);
        pkt.put_slice(chunk);
        out.push(pkt.freeze());
    }
    out
}

pub fn parse_udp_bind_packet(data: &[u8]) -> Option<u64> {
    if data.len() == 9 && data[0] == UDP_MAGIC_BIND {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&data[1..9]);
        Some(u64::from_be_bytes(arr))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_roundtrip_and_reject_wrong_secret() {
        let nonce = [0x42u8; 32];
        let sig = compute_auth_hmac("my-secret", &nonce);
        assert!(verify_auth_hmac("my-secret", &nonce, &sig));
        assert!(!verify_auth_hmac("wrong-secret", &nonce, &sig));
    }

    #[test]
    fn display_signature_binds_size_and_rate() {
        let sig = [212, 101, 144, 96, 90, 62, 250, 64, 93, 9, 217, 56, 219, 91, 2, 120, 253, 123, 41, 92, 37, 165, 85, 11, 237, 175, 3, 146, 110, 59, 27, 222];
        assert!(verify_display_hmac("test", &[0; 32], &sig, 2732, 2048, 120));
        assert!(!verify_display_hmac("test", &[0; 32], &sig, 2048, 2732, 120));
        assert!(!verify_display_hmac("test", &[0; 32], &sig, 2732, 2048, 60));
        assert!(!verify_primary_display_hmac("test", &[0; 32], &sig, 2732, 2048, 120));
        assert!(!verify_auth_hmac("test", &[0; 32], &sig));

        let mut mac = HmacSha256::new_from_slice(b"test").unwrap();
        mac.update(b"zhichi-primary-display-v4");
        mac.update(&[0; 32]);
        mac.update(&2560u16.to_be_bytes());
        mac.update(&1600u16.to_be_bytes());
        mac.update(&[60]);
        let psig: [u8; 32] = mac.finalize().into_bytes().into();
        assert!(verify_primary_display_hmac("test", &[0; 32], &psig, 2560, 1600, 60));
        assert!(!verify_display_hmac("test", &[0; 32], &psig, 2560, 1600, 60));
    }

    #[test]
    fn control_messages_roundtrip() {
        let samples = vec![
            ControlMessage::AuthChallenge {
                version: PROTOCOL_VERSION,
                nonce: [7u8; 32],
                host_os: HostOs::Windows,
                width: 2560,
                height: 1600,
            },
            ControlMessage::AuthResponse {
                hmac: [9u8; 32],
                client_udp_port: 54321,
                prefer_codec: VideoCodec::H265,
                target_fps: 60,
                bitrate_kbps: 20_000,
                display: None,
                display_primary: false,
                window_mode: false,
            },
            ControlMessage::DisplayUnavailable,
            ControlMessage::WindowList(vec!["记事本".into(), "Browser".into()]),
            ControlMessage::WindowSelect(1),
            ControlMessage::WindowUnavailable,
            ControlMessage::WindowCaptureFailed,
            ControlMessage::AuthResponse {
                hmac: [2; 32],
                client_udp_port: 0,
                prefer_codec: VideoCodec::H264,
                target_fps: 60,
                bitrate_kbps: 10_000,
                display: None,
                display_primary: false,
                window_mode: true,
            },
            ControlMessage::AuthResponse {
                hmac: [1; 32],
                client_udp_port: 0,
                prefer_codec: VideoCodec::H265,
                target_fps: 120,
                bitrate_kbps: 30_000,
                display: Some((2732, 2048)),
                display_primary: false,
                window_mode: false,
            },
            ControlMessage::AuthResponse {
                hmac: [3; 32],
                client_udp_port: 0,
                prefer_codec: VideoCodec::H265_444,
                target_fps: 60,
                bitrate_kbps: 20_000,
                display: Some((2560, 1600)),
                display_primary: true,
                window_mode: false,
            },
            ControlMessage::AuthResult {
                ok: true,
                server_udp_port: 21981,
                codec: VideoCodec::H265,
                width: 2560,
                height: 1600,
                session_token: 0x1122334455667788,
            },
            ControlMessage::MouseMoveRelative { dx: -42, dy: 17 },
            ControlMessage::KeyEvent {
                usb_hid: 0x29,
                down: true,
            },
            ControlMessage::TouchEvent {
                slot: 3,
                phase: TouchPhase::Move,
                x: 1200,
                y: 800,
            },
            ControlMessage::PenEvent {
                phase: TouchPhase::Down,
                flags: 1,
                x: 500,
                y: 600,
                pressure: 768,
            },
            ControlMessage::TextCaretRect {
                valid: true,
                left: 400,
                top: 1400,
                right: 1200,
                bottom: 1460,
            },
            ControlMessage::ClipboardText("咫尺天涯".to_string()),
        ];

        for msg in samples {
            let wire = msg.encode();
            let len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
            assert_eq!(len, wire.len() - 4);
            let decoded = ControlMessage::decode(wire.slice(4..)).unwrap();
            assert_eq!(decoded, msg);
        }
    }

    #[test]
    fn file_and_image_wire_roundtrip() {
        use ControlMessage::*;
        let transfer_id = 0x01020304;
        let name = "图.jpg".to_string();
        for (opcode, msg) in [
            (0x43, ClipboardImage(Bytes::from_static(b"\x89PNG"))),
            (0x50, FileListRequest),
            (0x51, FileListResponse(vec![])),
            (0x51, FileListResponse(vec![
                SharedFileEntry { name: name.clone(), size: u64::MAX, modified_unix_ms: 2 },
                SharedFileEntry { name: "x".into(), size: 0, modified_unix_ms: u64::MAX },
            ])),
            (0x52, FileDownloadRequest { transfer_id, name: name.clone() }),
            (0x53, FileOffer { transfer_id, name, size: 9 }),
            (0x54, FileChunk { transfer_id, offset: 1 << 33, data: vec![42; 65536].into() }),
            (0x55, FileComplete { transfer_id }),
            (0x56, FileAck { transfer_id, ok: true, message: "已保存".into() }),
            (0x56, FileAck { transfer_id, ok: false, message: String::new() }),
            (0x57, FileCancel { transfer_id }),
        ] {
            let wire = msg.encode();
            assert_eq!(wire[4], opcode);
            assert_eq!(wire.clone().get_u32() as usize, wire.len() - 4);
            if opcode >= 0x52 { assert_eq!(&wire[5..9], &[1, 2, 3, 4]); }
            if opcode == 0x53 { assert_eq!(&wire[9..19], &[0,0,0,0,0,0,0,9,0,7]); }
            assert_eq!(ControlMessage::decode(wire.slice(4..)).unwrap(), msg);
        }
    }

    #[test]
    fn rejects_malformed_file_and_image_frames() {
        let mut image = vec![0x43; MAX_CLIPBOARD_IMAGE + 2];
        assert!(ControlMessage::decode(image.clone().into()).is_err());
        image.pop();
        assert!(ControlMessage::decode(image.into()).is_ok());
        for frame in [
            vec![0x43], vec![0x50, 0], vec![0x51, 1, 1], vec![0x51, 0, 0, 1],
            vec![0x51, 0, 1, 0, 1, 255], vec![0x51, 0, 1, 0, 1, 97],
            vec![0x52, 0, 0, 0, 1, 255], vec![0x53, 0,0,0,1, 0,0,0,0,0,0,0,1, 0,2,97],
            vec![0x53, 0,0,0,1, 0,0,0,0,0,0,0,1, 0,1,97,98],
            vec![0x55, 0,0,0,0,0], vec![0x56, 0,0,0,0,2], vec![0x56, 0,0,0,0,1,255],
            vec![0x57, 0,0,0,0,0],
        ] {
            assert!(ControlMessage::decode(frame.into()).is_err());
        }
        for (op, min) in [(0x51,2), (0x52,5), (0x53,15), (0x54,13), (0x55,4), (0x56,5), (0x57,4)] {
            for n in 0..min {
                let mut frame = vec![0; n+1];
                frame[0] = op;
                assert!(ControlMessage::decode(frame.into()).is_err());
            }
        }
    }

    #[test]
    fn camera_wire_roundtrip() {
        use ControlMessage::*;
        for (msg, payload) in [
            (CameraControl { enabled: true, facing: 1 }, vec![0x17, 1, 1]),
            (CameraControl { enabled: false, facing: 0 }, vec![0x17, 0, 0]),
            (CameraState { enabled: false, code: 2 }, vec![0x18, 0, 2]),
            (CameraFrame {
                seq: 0x01020304, flags: CAMERA_FLAG_KEYFRAME, width: 1280, height: 720,
                pts_us: 0x0102030405060708, data: Bytes::from_static(&[0, 0, 0, 1, 0x65]),
            }, vec![0x19, 1, 2, 3, 4, 1, 5, 0, 2, 0xd0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 1, 0x65]),
        ] {
            let wire = msg.encode();
            assert_eq!(&wire[4..], payload.as_slice());
            assert_eq!(ControlMessage::decode(wire.slice(4..)).unwrap(), msg);
        }
    }

    #[test]
    fn camera_rejects_malformed_messages() {
        for payload in [vec![0x17, 2, 0], vec![0x17, 1, 2], vec![0x17, 0], vec![0x18, 2, 1],
                        vec![0x18, 1, 1, 0], vec![0x19; 17], vec![0x19; 18],
                        vec![0x19; 19 + MAX_CAMERA_FRAME]] {
            assert!(ControlMessage::decode(payload.into()).is_err());
        }
        assert!(ControlMessage::decode(vec![0x19; 18 + MAX_CAMERA_FRAME].into()).is_ok());
    }

    #[test]
    fn mic_messages_wire_format_and_roundtrip() {
        let cases = [
            (ControlMessage::MicAudioFrame {
                seq: 0x01020304,
                codec: AudioCodec::Pcm16Le,
                sample_rate: 48_000,
                channels: 1,
                pts_us: 20_000,
                data: Bytes::from_static(&[0x34, 0x12]),
            }, vec![0x14, 1, 2, 3, 4, 1, 0, 0, 0xbb, 0x80, 1,
                    0, 0, 0, 0, 0, 0, 0x4e, 0x20, 0x34, 0x12]),
            (ControlMessage::MicControl { enabled: true }, vec![0x15, 1]),
            (ControlMessage::MicControl { enabled: false }, vec![0x15, 0]),
            (ControlMessage::MicState { enabled: true, code: 0 }, vec![0x16, 1, 0]),
            (ControlMessage::MicState { enabled: false, code: 1 }, vec![0x16, 0, 1]),
            (ControlMessage::MicState { enabled: false, code: 2 }, vec![0x16, 0, 2]),
        ];
        for (message, payload) in cases {
            let wire = message.encode();
            assert_eq!(&wire[..4], &(payload.len() as u32).to_be_bytes());
            assert_eq!(&wire[4..], payload.as_slice());
            assert_eq!(ControlMessage::decode(wire.slice(4..)).unwrap(), message);
        }
    }

    #[test]
    fn gamepad_wire_roundtrip() {
        use ControlMessage::*;
        for (message, payload) in [
            (GamepadConnect { slot: 0, connected: true }, vec![0x27, 0, 1]),
            (GamepadConnect { slot: 3, connected: false }, vec![0x27, 3, 0]),
            (GamepadState {
                slot: 2, buttons: 0x9401, left_trigger: 255, right_trigger: 42,
                thumb_lx: i16::MIN, thumb_ly: i16::MAX, thumb_rx: -2, thumb_ry: 1,
            }, vec![0x28, 2, 0x94, 1, 255, 42, 128, 0, 127, 255, 255, 254, 0, 1]),
            (GamepadRumble { slot: 1, large_motor: 128, small_motor: 255 }, vec![0x29, 1, 128, 255]),
        ] {
            let wire = message.encode();
            assert_eq!(&wire[..4], &(payload.len() as u32).to_be_bytes());
            assert_eq!(&wire[4..], payload.as_slice());
            assert_eq!(ControlMessage::decode(wire.slice(4..)).unwrap(), message);
        }
    }

    #[test]
    fn rejects_malformed_gamepad_messages() {
        for (opcode, length) in [(0x27, 2), (0x28, 13), (0x29, 3)] {
            for n in [0, length - 1, length + 1] {
                let mut frame = vec![opcode];
                frame.resize(n + 1, 0);
                assert!(ControlMessage::decode(frame.into()).is_err());
            }
            for slot in [4, 255] {
                let mut frame = vec![opcode, slot];
                frame.resize(length + 1, 0);
                assert!(ControlMessage::decode(frame.into()).is_err());
            }
        }
        assert!(ControlMessage::decode(vec![0x27, 0, 2].into()).is_err());
    }

    #[test]
    fn rejects_malformed_mic_messages() {
        for payload in [vec![0x14; 18], vec![0x15], vec![0x15, 2], vec![0x16, 0], vec![0x16, 2, 0]] {
            assert!(ControlMessage::decode(payload.into()).is_err());
        }
    }

    #[test]
    fn udp_packetize_splits_correctly() {
        let payload = vec![0xABu8; 3000];
        let pkts = packetize_udp_video_frame(
            99,
            12,
            VideoCodec::H265,
            VIDEO_FLAG_KEYFRAME,
            123456,
            &payload,
        );
        assert_eq!(pkts.len(), 3);
        let reassembled: Vec<u8> = pkts
            .iter()
            .flat_map(|p| p.slice(UDP_VIDEO_HEADER_LEN..).to_vec())
            .collect();
        assert_eq!(reassembled, payload);
    }
}
