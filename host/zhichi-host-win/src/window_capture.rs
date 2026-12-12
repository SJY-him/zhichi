use anyhow::{bail, ensure, Context, Result};
use std::mem::size_of;
use windows::core::BOOL;
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
    WindowFromPoint, GA_ROOT, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};
use zhichi_host_core::{DisplayRegion, WindowTarget};

type Choice = (usize, u32, String);

pub fn list() -> Result<Vec<Choice>> {
    crate::service::sync_thread_to_input_desktop();
    ensure!(
        crate::service::active_input_desktop_is_default(),
        "desktop locked"
    );

    unsafe extern "system" fn collect(hwnd: HWND, param: LPARAM) -> BOOL {
        let choices = &mut *(param.0 as *mut Vec<Choice>);
        if choices.len() == zhichi_proto::MAX_WINDOW_CHOICES {
            return true.into();
        }
        if !available(hwnd)
            || hwnd == GetShellWindow()
            || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0)
        {
            return true.into();
        }
        let mut buffer = [0; 256];
        let len = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
        let title = String::from_utf16_lossy(&buffer[..len]);
        let title = title.trim();
        let pid = process_id(hwnd);
        if pid != 0 && !title.is_empty() {
            choices.push((hwnd.0 as usize, pid, title.to_owned()));
        }
        true.into()
    }

    let mut choices = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(&mut choices as *mut Vec<Choice> as isize),
        )?;
    }
    Ok(choices)
}

unsafe fn process_id(hwnd: HWND) -> u32 {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid
}

unsafe fn available(hwnd: HWND) -> bool {
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return false;
    }
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast(),
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked == 0
}

unsafe fn bounds(hwnd: HWND, use_frame: bool) -> Result<RECT> {
    let mut r = RECT::default();
    if use_frame {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )?;
    } else {
        GetWindowRect(hwnd, &mut r)?;
    }
    Ok(r)
}

pub fn capture_item(handle: usize) -> Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        interop
            .CreateForWindow(HWND(handle as _))
            .context("CreateForWindow")
    }
}

pub fn prepare(handle: usize, pid: u32) -> Result<WindowTarget> {
    crate::service::sync_thread_to_input_desktop();
    ensure!(
        crate::service::active_input_desktop_is_default(),
        "desktop locked"
    );
    let hwnd = HWND(handle as _);
    unsafe {
        ensure!(
            available(hwnd) && process_id(hwnd) == pid,
            "window unavailable"
        );
        RoInitialize(RO_INIT_MULTITHREADED).context("initialize window capture")?;
    }
    let result = (|| {
        let size = capture_item(handle)?.Size()?;
        ensure!(
            (64..=4096).contains(&size.Width)
                && (64..=4096).contains(&size.Height)
                && size.Width * size.Height <= 8_388_608,
            "window capture size unsupported"
        );
        for use_frame_bounds in [true, false] {
            let Ok(r) = (unsafe { bounds(hwnd, use_frame_bounds) }) else {
                continue;
            };
            if (r.right - r.left, r.bottom - r.top) == (size.Width, size.Height) {
                return Ok(WindowTarget {
                    handle,
                    process_id: pid,
                    raw_width: size.Width as u16,
                    raw_height: size.Height as u16,
                    use_frame_bounds,
                });
            }
        }
        bail!("window capture and input bounds do not match")
    })();
    unsafe {
        RoUninitialize();
    }
    result
}

pub fn region(window: WindowTarget) -> Option<DisplayRegion> {
    let hwnd = HWND(window.handle as _);
    let r = unsafe {
        if !available(hwnd) || process_id(hwnd) != window.process_id {
            return None;
        }
        bounds(hwnd, window.use_frame_bounds).ok()?
    };
    if (r.right - r.left, r.bottom - r.top) != (window.raw_width.into(), window.raw_height.into()) {
        return None;
    }
    Some(DisplayRegion {
        monitor: 0,
        x: r.left,
        y: r.top,
        width: window.width(),
        height: window.height(),
        primary: false,
    })
}

pub fn activate(window: WindowTarget) {
    crate::service::sync_thread_to_input_desktop();
    if region(window).is_some() {
        unsafe {
            let _ = SetForegroundWindow(HWND(window.handle as _));
        }
    }
}

pub fn focused(window: WindowTarget) -> bool {
    crate::service::sync_thread_to_input_desktop_throttled();
    unsafe { GetForegroundWindow().0 as usize == window.handle }
}

pub fn contains_point(window: WindowTarget, x: i32, y: i32) -> bool {
    crate::service::sync_thread_to_input_desktop_throttled();
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT).0 as usize == window.handle }
}
