//! WGC resolves CaptureService for the calling user. The SYSTEM worker owns
//! authentication and input, but creates one capture process in the logged-in
//! user's session. Only two anonymous pipe ends are inherited by that process.
use anyhow::{bail, ensure, Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Threading::*;
use zhichi_host_core::{EncodedVideoPacket, VideoStreamConfig, WindowTarget};
use zhichi_proto::{ControlMessage, VideoCodec, MAX_FRAME_LEN, VIDEO_FLAG_KEYFRAME};

fn pipe() -> Result<(File, File)> {
    unsafe {
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        CreatePipe(&mut read, &mut write, None, 65536)?;
        Ok((
            File::from_raw_handle(read.0),
            File::from_raw_handle(write.0),
        ))
    }
}

struct Child(OwnedHandle);
impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            let h = HANDLE(self.0.as_raw_handle());
            if WaitForSingleObject(h, 750) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(h, 1);
                let _ = WaitForSingleObject(h, 500);
            }
        }
    }
}

fn launch(input: File, output: File, hwnd: usize, pid: u32) -> Result<Child> {
    let exe = std::env::current_exe()?;
    let path: Vec<u16> = exe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain([0])
        .collect();
    let mut command: Vec<u16> = format!("\"{}\" --window-capture {hwnd} {pid}", exe.display())
        .encode_utf16()
        .chain([0])
        .collect();
    let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain([0]).collect();
    unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token)
            .context("no interactive user")?;
        let user = OwnedHandle::from_raw_handle(token.0);
        let handles = [
            HANDLE(input.as_raw_handle()),
            HANDLE(output.as_raw_handle()),
        ];
        for h in handles {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        }
        let mut bytes = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
        ensure!(bytes > 0, "cannot size process handle list");
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(attrs), 1, None, &mut bytes)?;
        let result = (|| -> Result<Child> {
            UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                std::mem::size_of_val(&handles),
                None,
                None,
            )?;
            let si = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW {
                    cb: size_of::<STARTUPINFOEXW>() as u32,
                    lpDesktop: PWSTR(desktop.as_mut_ptr()),
                    dwFlags: STARTF_USESTDHANDLES,
                    hStdInput: handles[0],
                    hStdOutput: handles[1],
                    ..Default::default()
                },
                lpAttributeList: attrs,
            };
            let mut env = std::ptr::null_mut();
            let user = HANDLE(user.as_raw_handle());
            CreateEnvironmentBlock(&mut env, Some(user), false)?;
            let mut pi = PROCESS_INFORMATION::default();
            let spawned = CreateProcessAsUserW(
                Some(user),
                PCWSTR(path.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                Some(env),
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            );
            let _ = DestroyEnvironmentBlock(env);
            spawned.context("start interactive window capture")?;
            drop(OwnedHandle::from_raw_handle(pi.hThread.0));
            Ok(Child(OwnedHandle::from_raw_handle(pi.hProcess.0)))
        })();
        DeleteProcThreadAttributeList(attrs);
        result
    }
}

// A length-prefixed record is a ready response, a bounded diagnostic or an
// encoded frame. Never relay arbitrary control messages from the user process.
fn record(pipe: &mut File, kind: u8, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= MAX_FRAME_LEN, "capture packet too large");
    pipe.write_all(&[kind])?;
    pipe.write_all(&(data.len() as u32).to_be_bytes())?;
    pipe.write_all(data)?;
    Ok(())
}

enum Event {
    Ready(u16, u16, bool),
    Frame(EncodedVideoPacket),
}
fn receive(pipe: &mut File) -> Result<Event> {
    let mut header = [0; 5];
    pipe.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header[1..].try_into()?) as usize;
    ensure!(len <= MAX_FRAME_LEN, "oversized capture message");
    let mut payload = vec![0; len];
    pipe.read_exact(&mut payload)?;
    match header[0] {
        0 if len == 5 => Ok(Event::Ready(
            u16::from_be_bytes([payload[0], payload[1]]),
            u16::from_be_bytes([payload[2], payload[3]]),
            payload[4] != 0,
        )),
        1 if payload.first() == Some(&0x11) => {
            let ControlMessage::VideoFrameTcp {
                frame_id,
                codec,
                flags,
                pts_us,
                data,
            } = ControlMessage::decode(payload.into())?
            else {
                bail!("invalid capture frame")
            };
            Ok(Event::Frame(EncodedVideoPacket {
                frame_id,
                codec,
                is_keyframe: flags & VIDEO_FLAG_KEYFRAME != 0,
                pts_us,
                data,
            }))
        }
        2 if len <= 2048 => bail!("capture process: {}", String::from_utf8_lossy(&payload)),
        _ => bail!("invalid capture record"),
    }
}

pub struct Source {
    // Close the command pipe before waiting for exit, even on handshake failure.
    commands: File,
    events: mpsc::Receiver<Result<Event>>,
    _child: Child,
}
impl Source {
    pub fn start(handle: usize, process_id: u32) -> Result<(WindowTarget, Self)> {
        let (input, commands) = pipe()?;
        let (mut frames, output) = pipe()?;
        let child = launch(input, output, handle, process_id)?;
        let (tx, events) = mpsc::sync_channel(2);
        let source = Self {
            commands,
            events,
            _child: child,
        };
        std::thread::Builder::new()
            .name("window-frames".into())
            .spawn(move || loop {
                let message = receive(&mut frames);
                let failed = message.is_err();
                if tx.send(message).is_err() || failed {
                    break;
                }
            })?;
        let Event::Ready(raw_width, raw_height, use_frame_bounds) = source
            .events
            .recv_timeout(Duration::from_secs(8))
            .context("waiting for capture process")??
        else {
            bail!("missing window dimensions")
        };
        let target = WindowTarget {
            handle,
            process_id,
            raw_width,
            raw_height,
            use_frame_bounds,
        };
        ensure!(
            crate::window_capture::region(target).is_some(),
            "window changed during capture setup"
        );
        log::info!("Interactive window capture ready: {raw_width}x{raw_height}");
        Ok((target, source))
    }

    pub fn stream(
        mut self,
        stop: Arc<AtomicBool>,
        key: Arc<AtomicBool>,
        codec: Arc<AtomicU8>,
        fps: Arc<AtomicU8>,
        bitrate: Arc<AtomicU32>,
        mut callback: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()> {
        let mut previous = None;
        let mut last = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            let config = (
                codec.load(Ordering::Relaxed),
                fps.load(Ordering::Relaxed),
                bitrate.load(Ordering::Relaxed),
            );
            let force = key.swap(false, Ordering::Relaxed);
            if previous != Some(config) || force {
                let mut cmd = [config.0, config.1, force as u8, 0, 0, 0, 0];
                cmd[3..].copy_from_slice(&config.2.to_be_bytes());
                self.commands.write_all(&cmd)?;
                previous = Some(config);
            }
            match self.events.recv_timeout(Duration::from_millis(25)) {
                Ok(event) => match event? {
                    Event::Frame(frame) => {
                        last = Instant::now();
                        callback(frame);
                    }
                    Event::Ready(..) => bail!("duplicate capture response"),
                },
                Err(mpsc::RecvTimeoutError::Timeout)
                    if last.elapsed() < Duration::from_secs(12) =>
                {
                    ()
                }
                Err(e) => bail!("window capture stopped: {e}"),
            }
        }
        Ok(())
    }
}

pub fn capture(args: &[String]) -> Result<()> {
    ensure!(args.len() == 2, "invalid capture arguments");
    let mut input = unsafe { File::from_raw_handle(GetStdHandle(STD_INPUT_HANDLE)?.0) };
    let mut output = unsafe { File::from_raw_handle(GetStdHandle(STD_OUTPUT_HANDLE)?.0) };
    let result = run(args[0].parse()?, args[1].parse()?, &mut input, &mut output);
    if let Err(e) = &result {
        let _ = record(&mut output, 2, format!("{e:#}").as_bytes());
    }
    result
}

fn run(handle: usize, pid: u32, input: &mut File, output: &mut File) -> Result<()> {
    let window = crate::window_capture::prepare(handle, pid)?;
    let [a, b] = window.raw_width.to_be_bytes();
    let [c, d] = window.raw_height.to_be_bytes();
    record(output, 0, &[a, b, c, d, window.use_frame_bounds as u8])?;
    let mut cmd = [0; 7];
    input.read_exact(&mut cmd)?;
    let initial = VideoStreamConfig {
        window: Some(window),
        display: None,
        codec: VideoCodec::try_from(cmd[0])?,
        fps: cmd[1],
        bitrate_kbps: u32::from_be_bytes(cmd[3..].try_into()?),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let key = Arc::new(AtomicBool::new(true));
    let codec = Arc::new(AtomicU8::new(cmd[0]));
    let fps = Arc::new(AtomicU8::new(cmd[1]));
    let bitrate = Arc::new(AtomicU32::new(initial.bitrate_kbps));
    let mut controls = input.try_clone()?;
    let mut stream = output.try_clone()?;
    {
        let (stop, key, codec, fps, bitrate) = (
            stop.clone(),
            key.clone(),
            codec.clone(),
            fps.clone(),
            bitrate.clone(),
        );
        std::thread::spawn(move || {
            while controls.read_exact(&mut cmd).is_ok() {
                codec.store(cmd[0], Ordering::Relaxed);
                fps.store(cmd[1], Ordering::Relaxed);
                bitrate.store(
                    u32::from_be_bytes(cmd[3..].try_into().unwrap()),
                    Ordering::Relaxed,
                );
                if cmd[2] != 0 {
                    key.store(true, Ordering::Relaxed);
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
    }
    crate::video::run_win_video_pipeline(
        initial,
        stop.clone(),
        key,
        codec,
        fps,
        bitrate,
        Box::new(move |p| {
            let frame = ControlMessage::VideoFrameTcp {
                frame_id: p.frame_id,
                codec: p.codec,
                flags: if p.is_keyframe {
                    VIDEO_FLAG_KEYFRAME
                } else {
                    0
                },
                pts_us: p.pts_us,
                data: p.data,
            }
            .encode();
            if record(&mut stream, 1, &frame[4..]).is_err() {
                stop.store(true, Ordering::Relaxed);
            }
        }),
    )
}
