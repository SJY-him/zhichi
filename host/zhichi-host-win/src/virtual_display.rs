//! MolotovCherry/virtual-display-rs v0.3.1, message-mode driver IPC.
//! Only attach an additional monitor. Never change a saved Windows display mode.
use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint, DEVMODEW,
    DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONULL,
};
use zhichi_host_core::{DisplayLease, DisplayRegion};

const PIPE: &str = r"\\.\pipe\virtualdisplaydriver";
// v0.3.1 exposes connector indices 0..=9. Do not share this driver with another controller.
const CONNECTOR: u32 = 9;
const DRIVER_EDID: &str = "MONITOR\\CHY0000\\";

struct Connection(File);

impl Drop for Connection {
    fn drop(&mut self) {
        let remove = format!(r#"{{"Remove":[{CONNECTOR}]}}"#);
        if let Err(e) = self.0.write_all(remove.as_bytes()) {
            log::error!("Could not detach iPad display: {e}");
        }
    }
}

fn add_message(width: u16, height: u16, fps: u8) -> String {
    format!(
        r#"{{"Add":[{{"id":{CONNECTOR},"modes":[{{"width":{width},"height":{height},"refresh_rate":{fps}}}]}}]}}"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Screen {
    name: String,
    primary: bool,
    virtual_driver: bool,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    refresh: u32,
}

fn wide(data: &[u16]) -> String {
    String::from_utf16_lossy(&data[..data.iter().position(|x| *x == 0).unwrap_or(data.len())])
}

fn device() -> DISPLAY_DEVICEW {
    DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    }
}

fn screens(reject_existing: bool) -> Result<Vec<Screen>> {
    let mut result = vec![];
    unsafe {
        for i in 0.. {
            let mut adapter = device();
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut adapter, 0).as_bool() {
                break;
            }
            let name = PCWSTR(adapter.DeviceName.as_ptr());
            let mut virtual_driver = false;
            let mut active = 0;
            for j in 0.. {
                let mut monitor = device();
                if !EnumDisplayDevicesW(name, j, &mut monitor, 0).as_bool() {
                    break;
                }
                let is_driver = wide(&monitor.DeviceID)
                    .to_ascii_uppercase()
                    .starts_with(DRIVER_EDID);
                ensure!(
                    !reject_existing || !is_driver,
                    "virtual driver already in use"
                );
                if monitor.StateFlags.contains(DISPLAY_DEVICE_ACTIVE) {
                    active += 1;
                    virtual_driver |= is_driver;
                }
            }
            if !adapter
                .StateFlags
                .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
            {
                continue;
            }
            ensure!(!virtual_driver || active == 1, "virtual monitor is cloned");
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            ensure!(
                EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode).as_bool(),
                "display mode unavailable"
            );
            let pos = mode.Anonymous1.Anonymous2.dmPosition;
            result.push(Screen {
                name: wide(&adapter.DeviceName),
                primary: adapter.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE),
                virtual_driver,
                x: pos.x,
                y: pos.y,
                width: mode.dmPelsWidth,
                height: mode.dmPelsHeight,
                refresh: mode.dmDisplayFrequency,
            });
        }
    }
    Ok(result)
}

fn extension<'a>(
    before: &[Screen],
    after: &'a [Screen],
    width: u16,
    height: u16,
    fps: u8,
) -> Option<&'a Screen> {
    if after.len() != before.len() + 1 || !before.iter().all(|old| after.contains(old)) {
        return None;
    }
    after.iter().find(|s| {
        s.virtual_driver
            && !s.primary
            && s.width == u32::from(width)
            && s.height == u32::from(height)
            && s.refresh.abs_diff(u32::from(fps)) <= 1
            && before.iter().all(|old| {
                old.name != s.name
                    && (s.x + s.width as i32 <= old.x
                        || old.x + old.width as i32 <= s.x
                        || s.y + s.height as i32 <= old.y
                        || old.y + old.height as i32 <= s.y)
            })
    })
}

pub fn check_region(r: DisplayRegion) -> Result<()> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        ensure!(
            GetMonitorInfoW(HMONITOR(r.monitor as _), &mut info).as_bool(),
            "iPad monitor detached"
        );
    }
    let rect = info.rcMonitor;
    ensure!(
        info.dwFlags & 1 == 0
            && (rect.left, rect.top) == (r.x, r.y)
            && rect.right - rect.left == i32::from(r.width)
            && rect.bottom - rect.top == i32::from(r.height),
        "iPad monitor geometry changed"
    );
    Ok(())
}

pub fn attach(width: u16, height: u16, fps: u8) -> Result<DisplayLease> {
    crate::service::sync_thread_to_input_desktop();
    // Hold the single pipe instance until removal. No registry writes or RemoveAll.
    let mut pipe = OpenOptions::new()
        .write(true)
        .security_qos_flags(0) // SECURITY_ANONYMOUS
        .open(PIPE)
        .context("install virtual-display-rs v0.3.1 and close its Control app")?;
    let before = screens(true)?;
    ensure!(
        before.iter().any(|s| s.primary),
        "no existing primary display"
    );
    pipe.write_all(add_message(width, height, fps).as_bytes())?;
    let guard = Connection(pipe);
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut previous = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        let Ok(after) = screens(false) else {
            previous = None;
            continue;
        };
        let Some(screen) = extension(&before, &after, width, height, fps) else {
            previous = None;
            continue;
        };
        let (x, y) = (screen.x, screen.y);
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        let region = DisplayRegion {
            monitor: monitor.0 as usize,
            x,
            y,
            width,
            height,
        };
        if !monitor.is_invalid() && check_region(region).is_ok() {
            if previous == Some(region) {
                log::info!(
                    "iPad display {} at ({x},{y}) {width}x{height}@{fps}",
                    screen.name
                );
                return Ok(DisplayLease {
                    region,
                    guard: Box::new(guard),
                });
            }
            previous = Some(region);
        } else {
            previous = None;
        }
    }
    bail!(
        "no independent iPad extension matching {width}x{height}@{fps} with original layout intact"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_an_independent_extension() {
        let primary = Screen {
            name: "a".into(),
            primary: true,
            virtual_driver: false,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            refresh: 60,
        };
        let ipad = Screen {
            name: "b".into(),
            primary: false,
            virtual_driver: true,
            x: -2732,
            y: 0,
            width: 2732,
            height: 2048,
            refresh: 120,
        };
        let valid =
            |a, b| extension(std::slice::from_ref(&primary), &[a, b], 2732, 2048, 120).is_some();
        assert!(valid(primary.clone(), ipad.clone()));
        assert!(!valid(
            Screen {
                width: 1280,
                ..primary.clone()
            },
            ipad.clone()
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                primary: true,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                x: 0,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                virtual_driver: false,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                refresh: 60,
                ..ipad
            }
        ));
    }

    #[test]
    fn message_matches_driver_031() {
        assert_eq!(
            add_message(2732, 2048, 120),
            r#"{"Add":[{"id":9,"modes":[{"width":2732,"height":2048,"refresh_rate":120}]}]}"#
        );
    }

    #[tokio::test]
    async fn drop_removes_only_the_session_connector() {
        use tokio::io::AsyncReadExt;
        use tokio::net::windows::named_pipe::ServerOptions;
        let path = format!(r"\\.\pipe\zhichi-test-{}", std::process::id());
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&path)
            .unwrap();
        let guard = Connection(OpenOptions::new().write(true).open(&path).unwrap());
        server.connect().await.unwrap();
        drop(guard);
        let mut received = [0; 64];
        let n = server.read(&mut received).await.unwrap();
        assert_eq!(&received[..n], br#"{"Remove":[9]}"#);
    }

    #[test]
    fn local_display_inventory_is_readable() {
        let all = screens(false).unwrap();
        eprintln!("Display inventory: {all:?}");
    }
}
