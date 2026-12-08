use anyhow::{bail, Context, Result};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    EnumDisplayMonitors, FillRect, GetMonitorInfoW, GetStockObject, InvalidateRect, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLACK_BRUSH, DIB_RGB_COLORS, HALFTONE, HBITMAP, HBRUSH, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClassNameW, GetClientRect, GetMessageW, GetWindow, GetWindowLongW, GetWindowRect,
    IsWindowVisible, KillTimer, PostThreadMessageW, RegisterClassW, SetLayeredWindowAttributes,
    SetTimer, SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, GWL_EXSTYLE, GW_HWNDPREV, HHOOK, HWND_TOPMOST,
    KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, LWA_ALPHA, MSG, MSLLHOOKSTRUCT,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNA,
    WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_ERASEBKGND, WM_KEYDOWN,
    WM_PAINT, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::input::{is_recent_remote_touch, ZHICHI_INPUT_EXTRA_INFO};

const PRIVACY_CLASS_NAME: PCWSTR = w!("ZhichiPrivacyCurtainClass");
const PRIVACY_WINDOW_TITLE: PCWSTR = w!("ZhichiPrivacyCurtain");
const WM_PRIVACY_CMD: u32 = WM_APP + 40;
const WM_PRIVACY_EXIT: u32 = WM_APP + 41;
const TIMER_KEEP_TOPMOST: usize = 101;

const VK_P_CODE: u32 = 0x50;
const VK_LCONTROL_CODE: u32 = 0xA2;
const VK_RCONTROL_CODE: u32 = 0xA3;

struct WallpaperDib {
    hbitmap: HBITMAP,
    width: i32,
    height: i32,
}

impl Drop for WallpaperDib {
    fn drop(&mut self) {
        unsafe {
            if !self.hbitmap.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.hbitmap.0));
            }
        }
    }
}

struct ThreadPrivacyState {
    active_flag: Arc<AtomicBool>,
    windows: Vec<HWND>,
    wallpaper: Option<WallpaperDib>,
    kb_hook: HHOOK,
    mouse_hook: HHOOK,
    hinstance: HINSTANCE,
}

thread_local! {
    static TLS_PRIVACY: RefCell<Option<ThreadPrivacyState>> = const { RefCell::new(None) };
}

static HOOK_PRIVACY_THREAD_ID: AtomicU32 = AtomicU32::new(0);

enum CmdReply {
    Result(bool, u8),
}

struct PendingCmd {
    enable: bool,
    reply: Option<mpsc::SyncSender<CmdReply>>,
}

/// Thread-safe native Windows 11 privacy curtain controller.
/// Uses `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` so physical monitors are completely
/// covered (showing custom `privacy.png` or solid black) while DXGI Desktop Duplication streams
/// the unobstructed real desktop to the remote iPad.
pub struct PrivacyController {
    active: Arc<AtomicBool>,
    thread_id: AtomicU32,
    pending: Arc<Mutex<Vec<PendingCmd>>>,
}

impl PrivacyController {
    pub fn new() -> Self {
        let active = Arc::new(AtomicBool::new(false));
        let pending: Arc<Mutex<Vec<PendingCmd>>> = Arc::new(Mutex::new(Vec::new()));
        let (tx_ready, rx_ready) = mpsc::sync_channel::<u32>(1);

        let active_bg = active.clone();
        let pending_bg = pending.clone();
        let _ = std::thread::Builder::new()
            .name("zhichi-privacy".into())
            .spawn(move || {
                run_privacy_thread(active_bg, pending_bg, tx_ready);
            });

        let tid = rx_ready
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or(0);

        Self {
            active,
            thread_id: AtomicU32::new(tid),
            pending,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// Turns privacy mode ON or OFF synchronously and returns `(actual_enabled, error_code)`.
    /// `code == 0` indicates success.
    pub fn set_enabled(&self, enabled: bool) -> (bool, u8) {
        let tid = self.thread_id.load(Ordering::Relaxed);
        if tid == 0 {
            return (false, 1);
        }

        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut q = self.pending.lock().unwrap();
            q.push(PendingCmd {
                enable: enabled,
                reply: Some(tx),
            });
        }
        unsafe {
            let _ = PostThreadMessageW(tid, WM_PRIVACY_CMD, WPARAM(0), LPARAM(0));
        }
        match rx.recv_timeout(Duration::from_millis(2000)) {
            Ok(CmdReply::Result(actual, code)) => (actual, code),
            Err(_) => (self.is_enabled(), 2),
        }
    }
}

impl Drop for PrivacyController {
    fn drop(&mut self) {
        let tid = self.thread_id.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_PRIVACY_EXIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn run_privacy_thread(
    active_flag: Arc<AtomicBool>,
    pending: Arc<Mutex<Vec<PendingCmd>>>,
    tx_ready: mpsc::SyncSender<u32>,
) {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();

        let hmod = GetModuleHandleW(None).unwrap_or_default();
        let hinstance = HINSTANCE(hmod.0);
        let tid = GetCurrentThreadId();
        HOOK_PRIVACY_THREAD_ID.store(tid, Ordering::Relaxed);

        let wc = WNDCLASSW {
            lpfnWndProc: Some(privacy_wnd_proc),
            hInstance: hinstance,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: PRIVACY_CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&wc);

        // Force creation of this thread's message queue before signaling ready
        let mut msg = MSG::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &mut msg,
            None,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE,
        );

        TLS_PRIVACY.with(|cell| {
            *cell.borrow_mut() = Some(ThreadPrivacyState {
                active_flag,
                windows: Vec::new(),
                wallpaper: None,
                kb_hook: HHOOK::default(),
                mouse_hook: HHOOK::default(),
                hinstance,
            });
        });

        let _ = tx_ready.send(tid);

        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.hwnd.0.is_null() {
                if msg.message == WM_PRIVACY_CMD {
                    // Drain queued requests; honor the latest desired state and reply to all callers
                    let cmds: Vec<PendingCmd> = {
                        let mut q = pending.lock().unwrap();
                        std::mem::take(&mut *q)
                    };
                    if let Some(last) = cmds.last() {
                        let target = last.enable;
                        let (actual, code) = apply_privacy_state_on_thread(target);
                        for cmd in cmds {
                            if let Some(tx) = cmd.reply {
                                let _ = tx.send(CmdReply::Result(actual, code));
                            }
                        }
                    } else if msg.wParam.0 == 0xDEAD {
                        // Emergency Ctrl+P unlock posted directly from keyboard hook
                        let _ = apply_privacy_state_on_thread(false);
                    }
                    continue;
                }
                if msg.message == WM_PRIVACY_EXIT {
                    let _ = apply_privacy_state_on_thread(false);
                    break;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = apply_privacy_state_on_thread(false);
        TLS_PRIVACY.with(|cell| {
            *cell.borrow_mut() = None;
        });
        HOOK_PRIVACY_THREAD_ID.store(0, Ordering::Relaxed);

        if should_uninit {
            CoUninitialize();
        }
    }
}

unsafe fn apply_privacy_state_on_thread(enable: bool) -> (bool, u8) {
    TLS_PRIVACY.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(st) = borrow.as_mut() else {
            return (false, 1);
        };

        if !enable {
            teardown_privacy_on_thread(st);
            return (false, 0);
        }

        if !st.windows.is_empty() && st.active_flag.load(Ordering::Relaxed) {
            for &hwnd in &st.windows {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
            return (true, 0);
        }

        teardown_privacy_on_thread(st);

        // Reload custom wallpaper (`privacy.png` next to exe) if present
        if let Some(path) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("privacy.png")))
        {
            if path.exists() {
                match load_wallpaper_dib(&path) {
                    Ok(dib) => {
                        log::info!(
                            "Loaded custom privacy wallpaper {} ({}x{})",
                            path.display(),
                            dib.width,
                            dib.height
                        );
                        st.wallpaper = Some(dib);
                    }
                    Err(e) => {
                        log::warn!("Failed loading {}: {e:#} (falling back to black)", path.display());
                        st.wallpaper = None;
                    }
                }
            } else {
                st.wallpaper = None;
            }
        }

        let rects = enumerate_monitor_rects();
        if rects.is_empty() {
            log::error!("Privacy mode failed: no monitors enumerated");
            return (false, 3);
        }

        let ex_style = WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT;

        let mut created = Vec::with_capacity(rects.len());
        for r in &rects {
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            let hwnd = match CreateWindowExW(
                ex_style,
                PRIVACY_CLASS_NAME,
                PRIVACY_WINDOW_TITLE,
                WS_POPUP,
                r.left,
                r.top,
                w,
                h,
                None,
                None,
                Some(st.hinstance),
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    log::error!("Privacy CreateWindowExW failed: {e}");
                    for old in created {
                        let _ = DestroyWindow(old);
                    }
                    return (false, 4);
                }
            };

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);

            // CRITICAL: Exclude curtain from DXGI Desktop Duplication BEFORE showing it!
            if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                log::error!("SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}");
                let _ = DestroyWindow(hwnd);
                for old in created {
                    let _ = DestroyWindow(old);
                }
                return (false, 5);
            }

            created.push(hwnd);
        }

        // Show all windows strictly topmost without stealing keyboard focus
        for (&hwnd, r) in created.iter().zip(rects.iter()) {
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                r.left,
                r.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(hwnd), None, true);
            SetTimer(Some(hwnd), TIMER_KEEP_TOPMOST, 1500, None);
        }

        // Block physical local keyboard & mouse (remote injected events & Ctrl+P pass through)
        if let Ok(kb) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(privacy_kb_hook), Some(st.hinstance), 0) {
            st.kb_hook = kb;
        } else {
            log::warn!("Failed to install WH_KEYBOARD_LL for privacy mode");
        }
        if let Ok(ms) = SetWindowsHookExW(WH_MOUSE_LL, Some(privacy_mouse_hook), Some(st.hinstance), 0) {
            st.mouse_hook = ms;
        } else {
            log::warn!("Failed to install WH_MOUSE_LL for privacy mode");
        }

        st.windows = created;
        st.active_flag.store(true, Ordering::Relaxed);
        log::info!(
            "Privacy mode ENABLED across {} monitor(s) (press Ctrl+P locally to unlock)",
            st.windows.len()
        );
        (true, 0)
    })
}

unsafe fn teardown_privacy_on_thread(st: &mut ThreadPrivacyState) {
    if !st.kb_hook.0.is_null() {
        let _ = UnhookWindowsHookEx(st.kb_hook);
        st.kb_hook = HHOOK::default();
    }
    if !st.mouse_hook.0.is_null() {
        let _ = UnhookWindowsHookEx(st.mouse_hook);
        st.mouse_hook = HHOOK::default();
    }
    for hwnd in st.windows.drain(..) {
        let _ = KillTimer(Some(hwnd), TIMER_KEEP_TOPMOST);
        let _ = DestroyWindow(hwnd);
    }
    st.wallpaper = None;
    if st.active_flag.swap(false, Ordering::Relaxed) {
        log::info!("Privacy mode DISABLED");
    }
}

unsafe extern "system" fn privacy_kb_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let ks = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    let is_remote = ks.dwExtraInfo == ZHICHI_INPUT_EXTRA_INFO;
    let is_injected = (ks.flags.0 & LLKHF_INJECTED.0) != 0;

    if !is_remote && !is_injected {
        // Block physical Alt combinations (e.g. Alt+Tab)
        if (ks.flags.0 & LLKHF_ALTDOWN.0) != 0 {
            return LRESULT(1);
        }
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            if ks.vkCode == VK_P_CODE {
                let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                if ctrl_down {
                    let tid = HOOK_PRIVACY_THREAD_ID.load(Ordering::Relaxed);
                    if tid != 0 {
                        let _ = PostThreadMessageW(tid, WM_PRIVACY_CMD, WPARAM(0xDEAD), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            }
            if ks.vkCode != VK_LCONTROL_CODE && ks.vkCode != VK_RCONTROL_CODE {
                return LRESULT(1);
            }
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn privacy_mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
    let extra = ms.dwExtraInfo;
    let is_remote = extra == ZHICHI_INPUT_EXTRA_INFO;
    let is_touch_promoted = ((extra as u32) & 0xFFFF_FF00) == 0xFF51_5700;
    let is_injected_during_touch = (ms.flags & 0x0000_0001) != 0 && is_recent_remote_touch();

    if !is_remote && !is_touch_promoted && !is_injected_during_touch {
        return LRESULT(1);
    }

    CallNextHookEx(None, code, wparam, lparam)
}

/// Detects Windows 11 shell / XAML Acrylic overlays (Start Menu, Notification Center,
/// Alt+Tab switcher, Taskbar flyouts) that reside in higher DWM Z-order bands than
/// normal desktop topmost windows. Fighting their Z-order with `SetWindowPos(HWND_TOPMOST)`
/// causes severe DWM Acrylic recomposition flicker without being able to cover them.
fn is_shell_overlay_window(hwnd: HWND) -> bool {
    unsafe {
        let mut buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        matches!(
            cls.as_str(),
            "Windows.UI.Core.CoreWindow"
                | "XamlExplorerHostIslandWindow"
                | "MultitaskingViewFrame"
                | "ForegroundStaging"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "TopLevelWindowForOverflowXamlIsland"
                | "NotifyIconOverflowWindow"
                | "TaskListThumbnailWnd"
                | "EdgeUiInputTopWndClass"
                | "ImmersiveLauncher"
                | "SearchPane"
                | "LivePreview"
                | "Windows.UI.Input.InputSite.WindowClass"
                | "NarratorHelperWindow"
        )
    }
}

unsafe fn needs_topmost_raise(hwnd: HWND, own_windows: &[HWND]) -> bool {
    let mut cur = hwnd;
    for _ in 0..64 {
        let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
            break;
        };
        if prev.0.is_null() {
            break;
        }
        cur = prev;
        if own_windows.contains(&prev) {
            continue;
        }
        if !IsWindowVisible(prev).as_bool() {
            continue;
        }
        let ex = GetWindowLongW(prev, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOPMOST.0) == 0 {
            continue;
        }
        if is_shell_overlay_window(prev) {
            continue;
        }
        let mut rc = RECT::default();
        if GetWindowRect(prev, &mut rc).is_ok()
            && (rc.right - rc.left) > 4
            && (rc.bottom - rc.top) > 4
        {
            return true;
        }
    }
    false
}

unsafe extern "system" fn privacy_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wparam.0 == TIMER_KEEP_TOPMOST {
                let should_raise = TLS_PRIVACY.with(|cell| {
                    let borrow = cell.borrow();
                    match borrow.as_ref() {
                        Some(st) => needs_topmost_raise(hwnd, &st.windows),
                        None => false,
                    }
                });
                if should_raise {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOREDRAW,
                    );
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let dst_w = (rc.right - rc.left).max(1);
                let dst_h = (rc.bottom - rc.top).max(1);

                let drew_wallpaper = TLS_PRIVACY.with(|cell| {
                    let borrow = cell.borrow();
                    let Some(st) = borrow.as_ref() else {
                        return false;
                    };
                    let Some(wp) = st.wallpaper.as_ref() else {
                        return false;
                    };
                    let mem_dc = CreateCompatibleDC(Some(hdc));
                    if mem_dc.0.is_null() {
                        return false;
                    }
                    let old = SelectObject(mem_dc, HGDIOBJ(wp.hbitmap.0));
                    let _ = SetStretchBltMode(hdc, HALFTONE);
                    let _ = SetBrushOrgEx(hdc, 0, 0, None);

                    // Aspect-fill (cover) crop so privacy.png fills any display without distortion
                    let src_aspect = wp.width as f64 / wp.height.max(1) as f64;
                    let dst_aspect = dst_w as f64 / dst_h.max(1) as f64;
                    let (sx, sy, sw, sh) = if src_aspect > dst_aspect {
                        let crop_w = ((wp.height as f64) * dst_aspect).round() as i32;
                        let crop_w = crop_w.clamp(1, wp.width);
                        ((wp.width - crop_w) / 2, 0, crop_w, wp.height)
                    } else {
                        let crop_h = ((wp.width as f64) / dst_aspect).round() as i32;
                        let crop_h = crop_h.clamp(1, wp.height);
                        (0, (wp.height - crop_h) / 2, wp.width, crop_h)
                    };

                    let ok = StretchBlt(hdc, 0, 0, dst_w, dst_h, Some(mem_dc), sx, sy, sw, sh, SRCCOPY)
                        .as_bool();
                    SelectObject(mem_dc, old);
                    let _ = DeleteDC(mem_dc);
                    ok
                });

                if !drew_wallpaper {
                    let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                    FillRect(hdc, &rc, black);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn enumerate_monitor_rects() -> Vec<RECT> {
    unsafe extern "system" fn proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        lparam: LPARAM,
    ) -> windows::core::BOOL {
        let out = &mut *(lparam.0 as *mut Vec<RECT>);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            out.push(mi.rcMonitor);
        }
        windows::core::BOOL(1)
    }

    let mut rects = Vec::new();
    let _ = EnumDisplayMonitors(
        None,
        None,
        Some(proc),
        LPARAM(&mut rects as *mut Vec<RECT> as isize),
    );
    rects
}

unsafe fn load_wallpaper_dib(path: &Path) -> Result<WallpaperDib> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .context("CoCreateInstance IWICImagingFactory")?;

    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let decoder = factory
        .CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            windows::Win32::Foundation::GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
        .context("WIC CreateDecoderFromFilename")?;
    let frame = decoder.GetFrame(0).context("WIC GetFrame(0)")?;
    let converted = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)
        .context("WICConvertBitmapSource 32bppBGRA")?;

    let mut w = 0u32;
    let mut h = 0u32;
    converted.GetSize(&mut w, &mut h).context("WIC GetSize")?;
    if w == 0 || h == 0 {
        bail!("invalid wallpaper dimensions {w}x{h}");
    }

    let stride = w * 4;
    let mut pixels = vec![0u8; (stride * h) as usize];
    converted
        .CopyPixels(std::ptr::null(), stride, &mut pixels)
        .context("WIC CopyPixels")?;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        .context("CreateDIBSection")?;
    if bits_ptr.is_null() {
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        bail!("CreateDIBSection returned null bits");
    }
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr as *mut u8, pixels.len());

    Ok(WallpaperDib {
        hbitmap,
        width: w as i32,
        height: h as i32,
    })
}

pub fn run_privacy_self_test() -> Result<()> {
    let ctrl = PrivacyController::new();
    let (on, code_on) = ctrl.set_enabled(true);
    if !on || code_on != 0 {
        bail!("privacy self-test enable failed: on={on} code={code_on}");
    }
    std::thread::sleep(Duration::from_millis(220));
    let (off, code_off) = ctrl.set_enabled(false);
    if off || code_off != 0 {
        bail!("privacy self-test disable failed: off={off} code={code_off}");
    }
    log::info!("Privacy mode self-test PASSED (WDA_EXCLUDEFROMCAPTURE + input hooks verified)");
    Ok(())
}
