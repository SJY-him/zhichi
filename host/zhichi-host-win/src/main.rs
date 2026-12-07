mod caret;
mod hid;
mod input;
mod video;

use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use zhichi_host_core::{
    run_server, CaretRect, CursorSnapshot, EncodedVideoPacket, HostConfig, HostPlatform,
    VideoStreamConfig,
};
use zhichi_proto::{HostOs, MouseButtonKind, TouchPhase, VideoCodec};

use crate::input::WinInputEngine;

const CF_UNICODETEXT_U32: u32 = 13;

struct WindowsPlatform {
    input: WinInputEngine,
}

impl WindowsPlatform {
    fn new() -> Self {
        Self {
            input: WinInputEngine::new(),
        }
    }
}

impl HostPlatform for WindowsPlatform {
    fn host_os(&self) -> HostOs {
        HostOs::Windows
    }

    fn display_size(&self) -> (u16, u16) {
        video::primary_display_size()
    }

    fn run_video_pipeline(
        &self,
        initial: VideoStreamConfig,
        stop: Arc<AtomicBool>,
        force_keyframe: Arc<AtomicBool>,
        target_fps: Arc<AtomicU8>,
        target_bitrate_kbps: Arc<AtomicU32>,
        on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()> {
        video::run_win_video_pipeline(
            initial,
            stop,
            force_keyframe,
            target_fps,
            target_bitrate_kbps,
            on_packet,
        )
    }

    fn mouse_move_relative(&self, dx: i16, dy: i16) {
        self.input.mouse_move_relative(dx, dy);
    }

    fn mouse_move_absolute(&self, x: i32, y: i32) {
        self.input.mouse_move_absolute(x, y);
    }

    fn mouse_button(&self, button: MouseButtonKind, down: bool) {
        self.input.mouse_button(button, down);
    }

    fn mouse_wheel(&self, dx: i16, dy: i16) {
        self.input.mouse_wheel(dx, dy);
    }

    fn key_event(&self, usb_hid: u16, down: bool) {
        self.input.key_event(usb_hid, down);
    }

    fn touch_event(&self, slot: u8, phase: TouchPhase, x: i32, y: i32) {
        self.input.touch_event(slot, phase, x, y);
    }

    fn pen_event(&self, phase: TouchPhase, flags: u8, x: i32, y: i32, pressure: u16) {
        self.input.pen_event(phase, flags, x, y, pressure);
    }

    fn release_all_inputs(&self) {
        self.input.release_all();
    }

    fn cursor_snapshot(&self) -> Option<CursorSnapshot> {
        caret::query_cursor_snapshot()
    }

    fn focused_text_caret_rect(&self) -> Option<CaretRect> {
        caret::query_focused_text_caret()
    }

    fn set_clipboard_text(&self, text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * std::mem::size_of::<u16>();
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(CF_UNICODETEXT_U32, Some(HANDLE(hmem.0)));
                } else {
                    let _ = HGLOBAL(hmem.0);
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn run_video_self_test() -> Result<()> {
    log::info!("Running 2-second DXGI + Media Foundation hardware encode self-test...");
    let stop = Arc::new(AtomicBool::new(false));
    let force_kf = Arc::new(AtomicBool::new(true));
    let fps = Arc::new(AtomicU8::new(60));
    let bitrate = Arc::new(AtomicU32::new(16_000));

    let stop_bg = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        stop_bg.store(true, Ordering::Relaxed);
    });

    let started = Instant::now();
    let stats = Arc::new(std::sync::Mutex::new((0u32, 0u32, 0usize, None::<VideoCodec>)));
    let stats_cb = stats.clone();

    video::run_win_video_pipeline(
        VideoStreamConfig {
            codec: VideoCodec::H265,
            fps: 60,
            bitrate_kbps: 16_000,
        },
        stop,
        force_kf,
        fps,
        bitrate,
        Box::new(move |pkt| {
            let mut s = stats_cb.lock().unwrap();
            s.0 += 1;
            if pkt.is_keyframe {
                s.1 += 1;
            }
            s.2 += pkt.data.len();
            s.3 = Some(pkt.codec);
        }),
    )?;

    let (frames, keyframes, total_bytes, codec_used) = *stats.lock().unwrap();
    let secs = started.elapsed().as_secs_f64().max(0.001);
    log::info!(
        "Self-test PASSED: codec={codec_used:?} frames={frames} keyframes={keyframes} bytes={total_bytes} ({:.1} fps)",
        frames as f64 / secs
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-test-video") {
        return run_video_self_test();
    }
    if args.iter().any(|a| a == "--self-test-encoder") {
        return video::run_encoder_only_self_test();
    }

    let config_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("zhichi-host.toml")))
        .unwrap_or_else(|| PathBuf::from("zhichi-host.toml"));

    let config = HostConfig::load_or_create(&config_path)?;
    log::info!("Loaded config from {}", config_path.display());
    if config.secret == "zhichi-change-me" {
        log::warn!("Using default secret 'zhichi-change-me' — please edit zhichi-host.toml!");
    }

    let platform = Arc::new(WindowsPlatform::new());
    run_server(config, platform).await
}
