use anyhow::{anyhow, Context, Result};
use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL, VK_ESCAPE,
    VK_RETURN,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TrackPopupMenu,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HTCAPTION, HTCLIENT, HICON, IDC_ARROW,
    IDC_HAND, IDC_IBEAM, MF_SEPARATOR, MF_STRING, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_CHAR, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST,
    WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP,
};
use zhichi_host_core::{HostRuntimeState, HostStatusSnapshot};
use zhichi_proto::VideoCodec;

use crate::ipc::{self, WorkerRemoteSnapshot};
use crate::privacy::PrivacyController;
use crate::service;
use crate::sysinfo::{
    enumerate_ipv4_addresses, is_autostart_enabled, read_clipboard_text, set_autostart_enabled,
    write_clipboard_text, NetAddress,
};
use crate::EmbeddedServerController;

const WINDOW_CLASS_NAME: PCWSTR = w!("ZhichiHostWindowClass");
const WINDOW_TITLE: PCWSTR = w!("咫尺");

const LOGICAL_WIDTH: f32 = 420.0;
const LOGICAL_HEIGHT: f32 = 686.0;

const WM_APP_TRAY: u32 = WM_APP + 10;
const WM_APP_SHOW: u32 = WM_APP + 11;
const WM_PICK_SHARE: u32 = WM_APP + 12;
const WM_MOUSELEAVE_ID: u32 = 0x02A3;
const TIMER_REFRESH: usize = 1;

const MENU_ID_SHOW: usize = 1001;
const MENU_ID_THEME: usize = 1002;
const MENU_ID_QUIT: usize = 1003;

const DWMWA_USE_IMMERSIVE_DARK_MODE_ID: i32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE_ID: i32 = 33;
const DWMWA_SYSTEMBACKDROP_TYPE_ID: i32 = 38;
const DWMWCP_ROUND_VAL: i32 = 2;
const DWMSBT_TRANSIENTWINDOW_VAL: i32 = 3; // Win11 Acrylic frosted glass

const LOGO_PNG_BYTES: &[u8] = include_bytes!("../../../assets/logo.png");

const FPS_OPTIONS: [u8; 4] = [30, 60, 90, 120];
const BITRATE_OPTIONS_MBPS: [u32; 4] = [10, 20, 35, 50];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Host,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientFocusField {
    None,
    Address,
    Secret,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    TabHost,
    TabClient,
    ThemeToggle,
    Minimize,
    CloseHide,
    CycleNic,
    CopyAddress,
    SecretField,
    SecretReveal,
    SecretCopy,
    SecretEditSave,
    Fps(u8),
    Bitrate(u32),
    ServiceToggle,
    DisplayDriver,
    SharePath,
    ShareOpen,
    AutostartToggle,
    PrivacyToggle,
    QuitApp,
    ClientAddrField,
    ClientSecretField,
    ClientSecretReveal,
    ClientFps(u8),
    ClientBitrate(u32),
    ClientSwapCmd,
    ClientAudio,
    ClientConnect,
}

#[derive(Debug, Clone, Copy)]
struct HitZone {
    id: HitId,
    rect: D2D_RECT_F,
    cursor_ibeam: bool,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    bg_tint: D2D1_COLOR_F,
    card_bg: D2D1_COLOR_F,
    card_bg_subtle: D2D1_COLOR_F,
    card_border: D2D1_COLOR_F,
    border_strong: D2D1_COLOR_F,
    hover_fill: D2D1_COLOR_F,
    text_primary: D2D1_COLOR_F,
    text_secondary: D2D1_COLOR_F,
    text_muted: D2D1_COLOR_F,
    accent_bg: D2D1_COLOR_F,
    accent_fg: D2D1_COLOR_F,
    status_online: D2D1_COLOR_F,
    status_idle: D2D1_COLOR_F,
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn palette_for(dark: bool) -> Palette {
    if dark {
        Palette {
            bg_tint: rgba(18, 19, 22, 0.72),
            card_bg: rgba(255, 255, 255, 0.065),
            card_bg_subtle: rgba(255, 255, 255, 0.045),
            card_border: rgba(255, 255, 255, 0.12),
            border_strong: rgba(255, 255, 255, 0.45),
            hover_fill: rgba(255, 255, 255, 0.11),
            text_primary: rgba(246, 246, 248, 0.98),
            text_secondary: rgba(176, 180, 190, 0.92),
            text_muted: rgba(126, 130, 140, 0.85),
            accent_bg: rgba(248, 248, 250, 0.96),
            accent_fg: rgba(16, 17, 20, 1.0),
            status_online: rgba(240, 240, 244, 0.95),
            status_idle: rgba(140, 144, 154, 0.7),
        }
    } else {
        Palette {
            bg_tint: rgba(249, 250, 252, 0.74),
            card_bg: rgba(255, 255, 255, 0.62),
            card_bg_subtle: rgba(255, 255, 255, 0.46),
            card_border: rgba(18, 20, 26, 0.09),
            border_strong: rgba(18, 20, 26, 0.48),
            hover_fill: rgba(18, 20, 26, 0.06),
            text_primary: rgba(16, 17, 20, 0.96),
            text_secondary: rgba(86, 90, 98, 0.92),
            text_muted: rgba(138, 142, 152, 0.88),
            accent_bg: rgba(18, 19, 22, 0.94),
            accent_fg: rgba(255, 255, 255, 1.0),
            status_online: rgba(18, 19, 22, 0.94),
            status_idle: rgba(152, 156, 166, 0.75),
        }
    }
}

struct DibSurface {
    dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    width: i32,
    height: i32,
}

impl DibSurface {
    unsafe fn new(width: i32, height: i32) -> Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(anyhow!("CreateCompatibleDC failed"));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .context("CreateDIBSection")?;
        let old_obj = SelectObject(dc, HGDIOBJ(bitmap.0));
        Ok(Self {
            dc,
            bitmap,
            old_obj,
            width: w,
            height: h,
        })
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_obj);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

struct GfxResources {
    _d2d_factory: ID2D1Factory,
    _dw_factory: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    fmt_title: IDWriteTextFormat,
    fmt_label: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_mono: IDWriteTextFormat,
    fmt_pill: IDWriteTextFormat,
    logo_bitmap: Option<ID2D1Bitmap>,
    dib: Option<DibSurface>,
}

impl GfxResources {
    unsafe fn new() -> Result<Self> {
        let d2d_factory: ID2D1Factory =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .context("D2D1CreateFactory")?;
        let dw_factory: IDWriteFactory =
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).context("DWriteCreateFactory")?;

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = d2d_factory
            .CreateDCRenderTarget(&props)
            .context("CreateDCRenderTarget")?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let make_fmt = |family: PCWSTR, weight, size: f32| -> Result<IDWriteTextFormat> {
            let f = dw_factory.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(f)
        };

        let fmt_title = make_fmt(w!("Microsoft YaHei UI"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 17.0)?;
        let fmt_label = make_fmt(w!("Microsoft YaHei UI"), DWRITE_FONT_WEIGHT_MEDIUM, 12.0)?;
        let fmt_body = make_fmt(w!("Microsoft YaHei UI"), DWRITE_FONT_WEIGHT_NORMAL, 13.5)?;
        let fmt_small = make_fmt(w!("Microsoft YaHei UI"), DWRITE_FONT_WEIGHT_MEDIUM, 11.5)?;
        let fmt_mono = make_fmt(w!("Cascadia Mono"), DWRITE_FONT_WEIGHT_MEDIUM, 16.0)
            .or_else(|_| make_fmt(w!("Consolas"), DWRITE_FONT_WEIGHT_MEDIUM, 16.0))?;
        let fmt_pill = make_fmt(w!("Microsoft YaHei UI"), DWRITE_FONT_WEIGHT_MEDIUM, 12.0)?;
        let _ = fmt_pill.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);

        let logo_bitmap = decode_logo_bitmap(&rt).ok();

        Ok(Self {
            _d2d_factory: d2d_factory,
            _dw_factory: dw_factory,
            rt,
            fmt_title,
            fmt_label,
            fmt_body,
            fmt_small,
            fmt_mono,
            fmt_pill,
            logo_bitmap,
            dib: None,
        })
    }

    unsafe fn ensure_dib(&mut self, width: i32, height: i32) -> Result<&DibSurface> {
        let need_recreate = match &self.dib {
            Some(d) => d.width != width || d.height != height,
            None => true,
        };
        if need_recreate {
            self.dib = Some(DibSurface::new(width, height)?);
        }
        Ok(self.dib.as_ref().unwrap())
    }
}

unsafe fn decode_logo_bitmap(rt: &ID2D1DCRenderTarget) -> Result<ID2D1Bitmap> {
    let wic: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = wic.CreateStream()?;
    stream.InitializeFromMemory(LOGO_PNG_BYTES)?;
    let decoder = wic.CreateDecoderFromStream(
        &stream,
        std::ptr::null(),
        WICDecodeMetadataCacheOnLoad,
    )?;
    let frame = decoder.GetFrame(0)?;
    let converter = wic.CreateFormatConverter()?;
    converter.Initialize(
        &frame,
        &GUID_WICPixelFormat32bppPBGRA,
        WICBitmapDitherTypeNone,
        None,
        0.0,
        WICBitmapPaletteTypeCustom,
    )?;
    let mut w = 0u32;
    let mut h = 0u32;
    converter.GetSize(&mut w, &mut h)?;
    let stride = w * 4;
    let mut pixels = vec![0u8; (stride * h) as usize];
    converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;

    let bmp_props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let bitmap = rt.CreateBitmap(
        D2D_SIZE_U {
            width: w,
            height: h,
        },
        Some(pixels.as_ptr() as *const _),
        stride,
        &bmp_props,
    )?;
    Ok(bitmap)
}

struct AppState {
    hwnd: HWND,
    runtime: Arc<HostRuntimeState>,
    privacy: Arc<PrivacyController>,
    embedded: Arc<EmbeddedServerController>,
    driver_state: crate::driver::State,
    driver_task: Option<crate::driver::Pending>,
    service_running: bool,
    service_busy: Arc<std::sync::atomic::AtomicBool>,
    remote_worker: Option<WorkerRemoteSnapshot>,
    gfx: GfxResources,
    dpi: u32,
    dark_mode: bool,
    addresses: Vec<NetAddress>,
    selected_nic: usize,
    reveal_secret: bool,
    editing_secret: bool,
    secret_draft: String,
    caret_visible: bool,
    autostart: bool,
    hover: Option<HitId>,
    tracking_mouse: bool,
    hit_zones: RefCell<Vec<HitZone>>,
    toast_text: Option<String>,
    toast_until: Instant,
    tray_added: bool,
    tray_icon: HICON,
    tick_counter: u32,
    active_tab: ActiveTab,
    client_cfg: crate::client::ClientConnectConfig,
    client_addr_draft: String,
    client_secret_draft: String,
    client_focus: ClientFocusField,
    client_reveal_secret: bool,
}

impl AppState {
    fn dpi_scale(&self) -> f32 {
        (self.dpi as f32 / 96.0).max(1.0)
    }

    fn show_toast(&mut self, text: &str) {
        self.toast_text = Some(text.to_string());
        self.toast_until = Instant::now() + Duration::from_millis(1500);
    }

    fn active_toast(&self) -> Option<&str> {
        if Instant::now() < self.toast_until {
            self.toast_text.as_deref()
        } else {
            None
        }
    }

    fn current_address(&self) -> &NetAddress {
        let idx = self.selected_nic.min(self.addresses.len().saturating_sub(1));
        &self.addresses[idx]
    }

    unsafe fn apply_dwm_backdrop(&self) {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(self.hwnd, &margins);

        let dark: BOOL = if self.dark_mode { BOOL(1) } else { BOOL(0) };
        let _ = DwmSetWindowAttribute(
            self.hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE_ID),
            &dark as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );

        let corner = DWMWCP_ROUND_VAL;
        let _ = DwmSetWindowAttribute(
            self.hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_WINDOW_CORNER_PREFERENCE_ID),
            &corner as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        let backdrop = DWMSBT_TRANSIENTWINDOW_VAL;
        let _ = DwmSetWindowAttribute(
            self.hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_SYSTEMBACKDROP_TYPE_ID),
            &backdrop as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }

    unsafe fn invalidate(&self) {
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }

    unsafe fn toggle_theme(&mut self) {
        self.dark_mode = !self.dark_mode;
        let theme_str = if self.dark_mode { "dark" } else { "light" };
        let _ = self.runtime.update_config(|c| c.theme = theme_str.to_string());
        self.apply_dwm_backdrop();
        self.invalidate();
    }

    unsafe fn commit_secret_edit(&mut self) {
        let trimmed = self.secret_draft.trim().to_string();
        if !trimmed.is_empty() {
            if self
                .runtime
                .update_config(|c| c.secret = trimmed.clone())
                .is_ok()
            {
                if self.service_running {
                    let _ = ipc::send_reload();
                }
                self.show_toast("口令已更新");
            }
        }
        self.editing_secret = false;
        self.invalidate();
    }

    unsafe fn add_tray_icon(&mut self) {
        if self.tray_added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.tray_icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "咫尺 · 远程桌面宿主".encode_utf16().collect();
        let copy_len = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            self.tray_added = true;
        }
    }

    unsafe fn remove_tray_icon(&mut self) {
        if !self.tray_added {
            return;
        }
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        self.tray_added = false;
    }

    unsafe fn show_tray_menu(&mut self) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_SHOW, w!("打开咫尺"));
        let theme_label = if self.dark_mode {
            w!("切换浅色主题")
        } else {
            w!("切换深色主题")
        };
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_THEME, theme_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_QUIT, w!("退出"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(self.hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            Some(0),
            self.hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }

    fn hit_test_dip(&self, x: f32, y: f32) -> Option<HitZone> {
        let zones = self.hit_zones.borrow();
        for z in zones.iter().rev() {
            if x >= z.rect.left && x <= z.rect.right && y >= z.rect.top && y <= z.rect.bottom {
                return Some(*z);
            }
        }
        None
    }

    unsafe fn handle_click(&mut self, id: HitId) {
        let snap = self.effective_status_snapshot();
        match id {
            HitId::TabHost => {
                self.active_tab = ActiveTab::Host;
                self.client_focus = ClientFocusField::None;
                self.invalidate();
            }
            HitId::TabClient => {
                self.active_tab = ActiveTab::Client;
                self.editing_secret = false;
                self.invalidate();
            }
            HitId::ThemeToggle => self.toggle_theme(),
            HitId::Minimize => {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            }
            HitId::CloseHide => {
                if self.editing_secret {
                    self.editing_secret = false;
                }
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            HitId::CycleNic => {
                if !self.addresses.is_empty() {
                    self.selected_nic = (self.selected_nic + 1) % self.addresses.len();
                    self.invalidate();
                }
            }
            HitId::CopyAddress => {
                let ip = self.current_address().ip.clone();
                write_clipboard_text(&ip);
                self.show_toast("已复制地址");
                self.invalidate();
            }
            HitId::SecretField => {
                if !self.editing_secret {
                    self.editing_secret = true;
                    self.secret_draft = snap.config.secret;
                    self.caret_visible = true;
                    self.invalidate();
                }
            }
            HitId::SecretReveal => {
                self.reveal_secret = !self.reveal_secret;
                self.invalidate();
            }
            HitId::SecretCopy => {
                let text = if self.editing_secret {
                    self.secret_draft.clone()
                } else {
                    snap.config.secret
                };
                write_clipboard_text(&text);
                self.show_toast("已复制口令");
                self.invalidate();
            }
            HitId::SecretEditSave => {
                if self.editing_secret {
                    self.commit_secret_edit();
                } else {
                    self.editing_secret = true;
                    self.secret_draft = snap.config.secret;
                    self.caret_visible = true;
                    self.invalidate();
                }
            }
            HitId::Fps(v) => {
                if self.runtime.update_config(|c| c.default_fps = v).is_ok() {
                    if self.service_running {
                        let _ = ipc::send_reload();
                    }
                    self.invalidate();
                }
            }
            HitId::Bitrate(mbps) => {
                if self
                    .runtime
                    .update_config(|c| c.default_bitrate_kbps = mbps * 1000)
                    .is_ok()
                {
                    if self.service_running {
                        let _ = ipc::send_reload();
                    }
                    self.invalidate();
                }
            }
            HitId::SharePath => {
                // Run the modal loop after releasing the mutable AppState borrow.
                let _ = PostMessageW(Some(self.hwnd), WM_PICK_SHARE, WPARAM(0), LPARAM(0));
            }
            HitId::ShareOpen => {
                use std::os::windows::ffi::OsStrExt;
                let path = self.runtime.effective_share_dir();
                let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                if std::fs::create_dir_all(&path).is_err()
                    || windows::Win32::UI::Shell::ShellExecuteW(
                        Some(self.hwnd), w!("open"), PCWSTR(wide.as_ptr()),
                        PCWSTR::null(), PCWSTR::null(), SW_SHOW,
                    ).0 as isize <= 32
                {
                    self.show_toast("无法打开共享文件夹");
                    self.invalidate();
                }
            }
            HitId::DisplayDriver => {
                if self.driver_task.is_some() { return; }
                if snap.connected_peer.is_some() {
                    self.show_toast("请先断开远程连接");
                } else {
                    self.driver_task = Some(crate::driver::start(Some(self.driver_state)));
                }
                self.invalidate();
            }
            HitId::ServiceToggle => {
                if self.service_busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    return;
                }
                let currently_on = self.service_running;
                let busy = self.service_busy.clone();
                let embedded = self.embedded.clone();
                self.show_toast(if currently_on {
                    "正在卸载服务..."
                } else {
                    "正在安装服务..."
                });
                self.invalidate();

                std::thread::spawn(move || {
                    if currently_on {
                        let _ = service::launch_elevated_self("--uninstall-service");
                        if !service::is_service_running() {
                            embedded.start();
                        }
                    } else {
                        embedded.stop();
                        let _ = service::launch_elevated_self("--install-service");
                        if !service::is_service_running() {
                            // User cancelled UAC or install failed -> seamlessly resume standalone mode
                            embedded.start();
                        }
                    }
                    busy.store(false, std::sync::atomic::Ordering::Release);
                });
            }
            HitId::AutostartToggle => {
                let target = !self.autostart;
                if set_autostart_enabled(target).is_ok() {
                    self.autostart = target;
                    self.invalidate();
                }
            }
            HitId::PrivacyToggle => {
                let target = !snap.config.auto_privacy;
                if self
                    .runtime
                    .update_config(|c| c.auto_privacy = target)
                    .is_ok()
                {
                    if self.service_running {
                        let _ = ipc::send_reload();
                    }
                    // Only toggle the live curtain right now if a remote client is already connected;
                    // when idle on PC, simply persist the auto-on-connect policy without blinding locally.
                    if snap.connected_peer.is_some() {
                        let (actual, _) = if self.service_running {
                            ipc::send_set_privacy(target).unwrap_or((target, 1))
                        } else {
                            self.privacy.set_enabled(target)
                        };
                        if let Some(ref mut rw) = self.remote_worker {
                            rw.privacy_active = actual;
                        }
                    }
                    self.show_toast(if target {
                        "连接时自动开启隐私屏"
                    } else {
                        "已关闭自动隐私屏"
                    });
                    self.invalidate();
                }
            }
            HitId::QuitApp => {
                if !self.service_running {
                    let _ = self.privacy.set_enabled(false);
                }
                self.remove_tray_icon();
                let _ = DestroyWindow(self.hwnd);
            }
            HitId::ClientAddrField => {
                self.client_focus = ClientFocusField::Address;
                self.caret_visible = true;
                self.invalidate();
            }
            HitId::ClientSecretField => {
                self.client_focus = ClientFocusField::Secret;
                self.caret_visible = true;
                self.invalidate();
            }
            HitId::ClientSecretReveal => {
                self.client_reveal_secret = !self.client_reveal_secret;
                self.invalidate();
            }
            HitId::ClientFps(v) => {
                self.client_cfg.fps = v;
                let _ = self.client_cfg.save(&crate::client::ClientConnectConfig::config_path());
                self.invalidate();
            }
            HitId::ClientBitrate(mbps) => {
                self.client_cfg.bitrate_kbps = mbps * 1000;
                let _ = self.client_cfg.save(&crate::client::ClientConnectConfig::config_path());
                self.invalidate();
            }
            HitId::ClientSwapCmd => {
                self.client_cfg.swap_ctrl_cmd = !self.client_cfg.swap_ctrl_cmd;
                let _ = self.client_cfg.save(&crate::client::ClientConnectConfig::config_path());
                self.invalidate();
            }
            HitId::ClientAudio => {
                self.client_cfg.audio_enabled = !self.client_cfg.audio_enabled;
                let _ = self.client_cfg.save(&crate::client::ClientConnectConfig::config_path());
                self.invalidate();
            }
            HitId::ClientConnect => {
                self.launch_client_connection();
            }
        }
    }

    unsafe fn launch_client_connection(&mut self) {
        let (host, port) = crate::client::ClientConnectConfig::parse_address(
            &self.client_addr_draft,
            21980,
        );
        if host.is_empty() {
            self.show_toast("请输入远程地址");
            self.client_focus = ClientFocusField::Address;
            self.invalidate();
            return;
        }
        let secret = self.client_secret_draft.trim().to_string();
        if secret.is_empty() {
            self.show_toast("请输入连接口令");
            self.client_focus = ClientFocusField::Secret;
            self.invalidate();
            return;
        }
        self.client_cfg.host = host;
        self.client_cfg.port = port;
        self.client_cfg.secret = secret;
        let _ = self.client_cfg.save(&crate::client::ClientConnectConfig::config_path());
        self.client_focus = ClientFocusField::None;
        crate::client::spawn_remote_viewer(self.client_cfg.clone());
        self.show_toast("正在连接...");
        self.invalidate();
    }

    fn effective_status_snapshot(&self) -> HostStatusSnapshot {
        if self.service_running {
            if let Some(rw) = self.remote_worker.clone() {
                return rw.into_host_status(self.runtime.config_snapshot()).0;
            }
        }
        self.runtime.status_snapshot()
    }

    fn poll_service_state(&mut self) {
        let was_running = self.service_running;
        let svc_running = service::is_service_running();
        let remote = if svc_running {
            ipc::query_status()
        } else {
            None
        };
        self.service_running = svc_running || remote.is_some();
        self.remote_worker = remote;
        if was_running != self.service_running && !self.service_busy.load(std::sync::atomic::Ordering::Relaxed) {
            if self.service_running {
                self.embedded.stop();
                self.show_toast("服务模式已开启");
            } else {
                self.embedded.start();
                self.show_toast("已切回普通模式");
            }
        }
    }

    unsafe fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(self.hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }

        let mut rc = RECT::default();
        let _ = GetClientRect(self.hwnd, &mut rc);
        let px_w = (rc.right - rc.left).max(1);
        let px_h = (rc.bottom - rc.top).max(1);

        let scale = self.dpi_scale();
        let dip_w = px_w as f32 / scale;
        let dip_h = px_h as f32 / scale;
        let snap = self.effective_status_snapshot();
        let pal = palette_for(self.dark_mode);

        let dib_dc = match self.gfx.ensure_dib(px_w, px_h) {
            Ok(d) => d.dc,
            Err(_) => {
                let _ = EndPaint(self.hwnd, &ps);
                return;
            }
        };

        let bind_rect = RECT {
            left: 0,
            top: 0,
            right: px_w,
            bottom: px_h,
        };
        if self.gfx.rt.BindDC(dib_dc, &bind_rect).is_ok() {
            let rt = &self.gfx.rt;
            rt.BeginDraw();
            let transform = Matrix3x2 {
                M11: scale,
                M12: 0.0,
                M21: 0.0,
                M22: scale,
                M31: 0.0,
                M32: 0.0,
            };
            rt.SetTransform(&transform);
            rt.Clear(Some(&pal.bg_tint));

            self.hit_zones.borrow_mut().clear();
            self.draw_ui(dip_w, dip_h, &snap, &pal);

            let _ = rt.EndDraw(None, None);
            let _ = BitBlt(hdc, 0, 0, px_w, px_h, Some(dib_dc), 0, 0, SRCCOPY);
        }

        let _ = EndPaint(self.hwnd, &ps);
    }

    unsafe fn draw_ui(
        &self,
        w: f32,
        h: f32,
        snap: &HostStatusSnapshot,
        pal: &Palette,
    ) {
        let rt = &self.gfx.rt;
        let Ok(b_card) = rt.CreateSolidColorBrush(&pal.card_bg, None) else { return };
        let Ok(b_card_sub) = rt.CreateSolidColorBrush(&pal.card_bg_subtle, None) else { return };
        let Ok(b_border) = rt.CreateSolidColorBrush(&pal.card_border, None) else { return };
        let Ok(b_border_strong) = rt.CreateSolidColorBrush(&pal.border_strong, None) else { return };
        let Ok(b_hover) = rt.CreateSolidColorBrush(&pal.hover_fill, None) else { return };
        let Ok(b_text) = rt.CreateSolidColorBrush(&pal.text_primary, None) else { return };
        let Ok(b_sec) = rt.CreateSolidColorBrush(&pal.text_secondary, None) else { return };
        let Ok(b_muted) = rt.CreateSolidColorBrush(&pal.text_muted, None) else { return };
        let Ok(b_accent) = rt.CreateSolidColorBrush(&pal.accent_bg, None) else { return };
        let Ok(b_accent_fg) = rt.CreateSolidColorBrush(&pal.accent_fg, None) else { return };
        let Ok(b_online) = rt.CreateSolidColorBrush(&pal.status_online, None) else { return };
        let Ok(b_idle) = rt.CreateSolidColorBrush(&pal.status_idle, None) else { return };

        let pad = 20.0f32;
        let content_w = (w - pad * 2.0).max(200.0);

        // --- 1. Top bar (draggable) ---
        let mut y = 16.0f32;
        if let Some(bmp) = &self.gfx.logo_bitmap {
            let logo_rect = rect(pad, y + 2.0, 26.0, 26.0);
            rt.DrawBitmap(
                bmp,
                Some(&logo_rect),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            rt.DrawRoundedRectangle(
                &rrect(logo_rect, 6.0),
                &b_border,
                0.8,
                None,
            );
        }

        draw_text(
            rt,
            "咫尺",
            &self.gfx.fmt_title,
            rect(pad + 36.0, y, 60.0, 30.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Toast pill or Host/Client tab switcher next to title
        if let Some(toast) = self.active_toast() {
            let pill = rect(pad + 86.0, y + 5.0, 96.0, 20.0);
            rt.FillRoundedRectangle(&rrect(pill, 10.0), &b_accent);
            draw_text(
                rt,
                toast,
                &self.gfx.fmt_small,
                pill,
                &b_accent_fg,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        } else {
            let seg_r = rect(pad + 94.0, y + 2.0, 108.0, 26.0);
            rt.FillRoundedRectangle(&rrect(seg_r, 8.0), &b_card_sub);
            rt.DrawRoundedRectangle(&rrect(seg_r, 8.0), &b_border, 1.0, None);
            let host_tab = rect(seg_r.left + 2.0, seg_r.top + 2.0, 51.0, 22.0);
            let client_tab = rect(seg_r.left + 55.0, seg_r.top + 2.0, 51.0, 22.0);
            self.push_hit(HitId::TabHost, host_tab, false);
            self.push_hit(HitId::TabClient, client_tab, false);
            if self.active_tab == ActiveTab::Host {
                rt.FillRoundedRectangle(&rrect(host_tab, 6.0), &b_accent);
            } else if self.hover == Some(HitId::TabHost) {
                rt.FillRoundedRectangle(&rrect(host_tab, 6.0), &b_hover);
            }
            if self.active_tab == ActiveTab::Client {
                rt.FillRoundedRectangle(&rrect(client_tab, 6.0), &b_accent);
            } else if self.hover == Some(HitId::TabClient) {
                rt.FillRoundedRectangle(&rrect(client_tab, 6.0), &b_hover);
            }
            draw_text(
                rt,
                "被控",
                &self.gfx.fmt_small,
                host_tab,
                if self.active_tab == ActiveTab::Host { &b_accent_fg } else { &b_sec },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
            draw_text(
                rt,
                "主控",
                &self.gfx.fmt_small,
                client_tab,
                if self.active_tab == ActiveTab::Client { &b_accent_fg } else { &b_sec },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Top-right monochrome vector controls: Theme, Minimize, Hide-to-tray
        let btn_size = 30.0f32;
        let btn_gap = 4.0f32;
        let close_r = rect(w - pad - btn_size, y, btn_size, btn_size);
        let min_r = rect(close_r.left - btn_gap - btn_size, y, btn_size, btn_size);
        let theme_r = rect(min_r.left - btn_gap - btn_size, y, btn_size, btn_size);

        self.push_hit(HitId::ThemeToggle, theme_r, false);
        self.push_hit(HitId::Minimize, min_r, false);
        self.push_hit(HitId::CloseHide, close_r, false);

        if self.hover == Some(HitId::ThemeToggle) {
            rt.FillRoundedRectangle(&rrect(theme_r, 8.0), &b_hover);
        }
        if self.hover == Some(HitId::Minimize) {
            rt.FillRoundedRectangle(&rrect(min_r, 8.0), &b_hover);
        }
        if self.hover == Some(HitId::CloseHide) {
            rt.FillRoundedRectangle(&rrect(close_r, 8.0), &b_hover);
        }
        draw_theme_icon(rt, theme_r, &b_text, self.dark_mode);
        draw_minimize_icon(rt, min_r, &b_text);
        draw_close_icon(rt, close_r, &b_text);

        if self.active_tab == ActiveTab::Client {
            self.draw_client_tab(
                w,
                h,
                pad,
                content_w,
                y + 42.0,
                &b_card,
                &b_card_sub,
                &b_border,
                &b_border_strong,
                &b_hover,
                &b_text,
                &b_sec,
                &b_muted,
                &b_accent,
                &b_accent_fg,
            );
            rt.DrawRoundedRectangle(
                &rrect(rect(0.5, 0.5, w - 1.0, h - 1.0), 8.0),
                &b_border,
                1.0,
                None,
            );
            return;
        }

        // --- 2. Live Status Strip ---
        y += 42.0;
        let status_r = rect(pad, y, content_w, 42.0);
        rt.FillRoundedRectangle(&rrect(status_r, 12.0), &b_card);
        rt.DrawRoundedRectangle(&rrect(status_r, 12.0), &b_border, 1.0, None);

        let is_connected = snap.connected_peer.is_some();
        let dot_center = pt2(status_r.left + 18.0, status_r.top + 21.0);
        let dot_brush = if is_connected { &b_online } else { &b_idle };
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: dot_center,
                radiusX: 4.0,
                radiusY: 4.0,
            },
            dot_brush,
        );

        let status_left = if let Some(peer) = &snap.connected_peer {
            format!("已连接 · {peer}")
        } else if snap.listening {
            if self.service_running {
                "服务监听中".to_string()
            } else {
                "监听中".to_string()
            }
        } else {
            "启动中".to_string()
        };
        draw_text(
            rt,
            &status_left,
            &self.gfx.fmt_body,
            rect(status_r.left + 30.0, status_r.top, 200.0, 42.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let status_right = if is_connected {
            let codec_s = match snap.active_codec {
                Some(VideoCodec::H265_444) => "H.265 4:4:4",
                Some(VideoCodec::H265) => "H.265",
                Some(VideoCodec::H264) => "H.264",
                None => "H.265",
            };
            let tr = if snap.transport_tcp { "TCP" } else { "UDP" };
            format!("{} FPS · {} · {}", snap.current_fps, codec_s, tr)
        } else {
            let dw = if snap.display_width > 0 { snap.display_width } else { 2560 };
            let dh = if snap.display_height > 0 { snap.display_height } else { 1600 };
            format!("{dw}×{dh} · :{}", snap.config.tcp_port)
        };
        draw_text(
            rt,
            &status_right,
            &self.gfx.fmt_small,
            rect(status_r.right - 176.0, status_r.top, 162.0, 42.0),
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        // --- 3. Connection Address Card ---
        y += 54.0;
        let addr_r = rect(pad, y, content_w, 82.0);
        rt.FillRoundedRectangle(&rrect(addr_r, 14.0), &b_card);
        rt.DrawRoundedRectangle(&rrect(addr_r, 14.0), &b_border, 1.0, None);

        draw_text(
            rt,
            "地址",
            &self.gfx.fmt_label,
            rect(addr_r.left + 16.0, addr_r.top + 10.0, 60.0, 20.0),
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let net = self.current_address();
        let nic_tag = if self.addresses.len() > 1 {
            format!("{} ({}/{})", net.label, self.selected_nic + 1, self.addresses.len())
        } else {
            net.label.clone()
        };
        let nic_r = rect(addr_r.right - 150.0, addr_r.top + 8.0, 136.0, 24.0);
        if self.addresses.len() > 1 {
            self.push_hit(HitId::CycleNic, nic_r, false);
            if self.hover == Some(HitId::CycleNic) {
                rt.FillRoundedRectangle(&rrect(nic_r, 7.0), &b_hover);
            }
        }
        draw_text(
            rt,
            &nic_tag,
            &self.gfx.fmt_small,
            rect(nic_r.left, nic_r.top, nic_r.right - nic_r.left - 4.0, 24.0),
            &b_muted,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        let addr_val = format!("{}:{}", net.ip, snap.config.tcp_port);
        draw_text(
            rt,
            &addr_val,
            &self.gfx.fmt_mono,
            rect(addr_r.left + 16.0, addr_r.top + 38.0, content_w - 68.0, 32.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let copy_addr_r = rect(addr_r.right - 44.0, addr_r.top + 39.0, 32.0, 30.0);
        self.push_hit(HitId::CopyAddress, copy_addr_r, false);
        if self.hover == Some(HitId::CopyAddress) {
            rt.FillRoundedRectangle(&rrect(copy_addr_r, 8.0), &b_hover);
        }
        draw_copy_icon(rt, copy_addr_r, &b_text);

        // --- 4. Secret Card (with inline editing) ---
        y += 94.0;
        let sec_r = rect(pad, y, content_w, 86.0);
        rt.FillRoundedRectangle(&rrect(sec_r, 14.0), &b_card);
        let sec_border = if self.editing_secret {
            &b_border_strong
        } else {
            &b_border
        };
        rt.DrawRoundedRectangle(&rrect(sec_r, 14.0), sec_border, 1.0, None);

        draw_text(
            rt,
            "口令",
            &self.gfx.fmt_label,
            rect(sec_r.left + 16.0, sec_r.top + 10.0, 60.0, 20.0),
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let edit_btn_r = rect(sec_r.right - 64.0, sec_r.top + 8.0, 50.0, 24.0);
        self.push_hit(HitId::SecretEditSave, edit_btn_r, false);
        if self.editing_secret {
            rt.FillRoundedRectangle(&rrect(edit_btn_r, 7.0), &b_accent);
            draw_text(
                rt,
                "保存",
                &self.gfx.fmt_small,
                edit_btn_r,
                &b_accent_fg,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        } else {
            if self.hover == Some(HitId::SecretEditSave) {
                rt.FillRoundedRectangle(&rrect(edit_btn_r, 7.0), &b_hover);
            }
            draw_text(
                rt,
                "修改",
                &self.gfx.fmt_small,
                edit_btn_r,
                &b_sec,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let field_r = rect(sec_r.left + 14.0, sec_r.top + 38.0, content_w - 94.0, 34.0);
        self.push_hit(HitId::SecretField, field_r, true);
        if self.editing_secret {
            rt.FillRoundedRectangle(&rrect(field_r, 8.0), &b_card_sub);
            rt.DrawRoundedRectangle(&rrect(field_r, 8.0), &b_border_strong, 1.0, None);
        } else if self.hover == Some(HitId::SecretField) {
            rt.FillRoundedRectangle(&rrect(field_r, 8.0), &b_hover);
        }

        let display_secret = if self.editing_secret {
            if self.caret_visible {
                format!("{}|", self.secret_draft)
            } else {
                self.secret_draft.clone()
            }
        } else if self.reveal_secret {
            snap.config.secret.clone()
        } else {
            "•".repeat(snap.config.secret.chars().count().clamp(6, 16))
        };
        draw_text(
            rt,
            &display_secret,
            &self.gfx.fmt_mono,
            rect(field_r.left + 8.0, field_r.top, field_r.right - field_r.left - 12.0, 34.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let eye_r = rect(sec_r.right - 78.0, sec_r.top + 40.0, 30.0, 30.0);
        let copy_sec_r = rect(sec_r.right - 44.0, sec_r.top + 40.0, 32.0, 30.0);
        self.push_hit(HitId::SecretReveal, eye_r, false);
        self.push_hit(HitId::SecretCopy, copy_sec_r, false);
        if self.hover == Some(HitId::SecretReveal) {
            rt.FillRoundedRectangle(&rrect(eye_r, 8.0), &b_hover);
        }
        if self.hover == Some(HitId::SecretCopy) {
            rt.FillRoundedRectangle(&rrect(copy_sec_r, 8.0), &b_hover);
        }
        draw_eye_icon(rt, eye_r, &b_text, self.reveal_secret);
        draw_copy_icon(rt, copy_sec_r, &b_text);

        // --- 5. Stream Defaults Card (FPS & Bitrate segmented pills) ---
        y += 98.0;
        let stream_r = rect(pad, y, content_w, 126.0);
        rt.FillRoundedRectangle(&rrect(stream_r, 14.0), &b_card);
        rt.DrawRoundedRectangle(&rrect(stream_r, 14.0), &b_border, 1.0, None);

        // Row 1: FPS
        draw_text(
            rt,
            "帧率",
            &self.gfx.fmt_label,
            rect(stream_r.left + 16.0, stream_r.top + 16.0, 56.0, 34.0),
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let seg_x = stream_r.left + 76.0;
        let seg_w = stream_r.right - 16.0 - seg_x;
        let item_gap = 6.0f32;
        let item_w = (seg_w - item_gap * 3.0) / 4.0;
        for (i, &fps_val) in FPS_OPTIONS.iter().enumerate() {
            let r = rect(
                seg_x + (item_w + item_gap) * i as f32,
                stream_r.top + 18.0,
                item_w,
                32.0,
            );
            let id = HitId::Fps(fps_val);
            self.push_hit(id, r, false);
            let selected = snap.config.default_fps == fps_val;
            if selected {
                rt.FillRoundedRectangle(&rrect(r, 9.0), &b_accent);
            } else {
                rt.FillRoundedRectangle(
                    &rrect(r, 9.0),
                    if self.hover == Some(id) { &b_hover } else { &b_card_sub },
                );
                rt.DrawRoundedRectangle(&rrect(r, 9.0), &b_border, 0.8, None);
            }
            let lbl = format!("{fps_val}");
            draw_text(
                rt,
                &lbl,
                &self.gfx.fmt_pill,
                r,
                if selected { &b_accent_fg } else { &b_text },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Row 2: Bitrate
        draw_text(
            rt,
            "码率",
            &self.gfx.fmt_label,
            rect(stream_r.left + 16.0, stream_r.top + 72.0, 56.0, 34.0),
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let cur_mbps = snap.config.default_bitrate_kbps / 1000;
        for (i, &mbps) in BITRATE_OPTIONS_MBPS.iter().enumerate() {
            let r = rect(
                seg_x + (item_w + item_gap) * i as f32,
                stream_r.top + 74.0,
                item_w,
                32.0,
            );
            let id = HitId::Bitrate(mbps);
            self.push_hit(id, r, false);
            let selected = cur_mbps == mbps;
            if selected {
                rt.FillRoundedRectangle(&rrect(r, 9.0), &b_accent);
            } else {
                rt.FillRoundedRectangle(
                    &rrect(r, 9.0),
                    if self.hover == Some(id) { &b_hover } else { &b_card_sub },
                );
                rt.DrawRoundedRectangle(&rrect(r, 9.0), &b_border, 0.8, None);
            }
            let lbl = format!("{mbps}M");
            draw_text(
                rt,
                &lbl,
                &self.gfx.fmt_pill,
                r,
                if selected { &b_accent_fg } else { &b_text },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // --- 6. Bottom Controls Card (Row 1: Service Mode + Privacy Screen; Row 2: Autostart + Quit) ---
        y += 138.0;
        let footer_r = rect(pad, y, content_w, 206.0);
        rt.FillRoundedRectangle(&rrect(footer_r, 14.0), &b_card);
        rt.DrawRoundedRectangle(&rrect(footer_r, 14.0), &b_border, 1.0, None);

        // Helper closure-style draw for monochrome switches
        let draw_toggle = |r: D2D_RECT_F, on: bool| {
            if on {
                rt.FillRoundedRectangle(&rrect(r, 12.0), &b_accent);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt2(r.right - 12.0, r.top + 12.0),
                        radiusX: 8.5,
                        radiusY: 8.5,
                    },
                    &b_accent_fg,
                );
            } else {
                rt.FillRoundedRectangle(&rrect(r, 12.0), &b_card_sub);
                rt.DrawRoundedRectangle(&rrect(r, 12.0), &b_border_strong, 1.0, None);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt2(r.left + 12.0, r.top + 12.0),
                        radiusX: 8.0,
                        radiusY: 8.0,
                    },
                    &b_sec,
                );
            }
        };

        // Row 1 (y: +0..+50): 服务模式 + 隐私屏
        let row1_top = footer_r.top;
        draw_text(
            rt,
            "服务模式",
            &self.gfx.fmt_body,
            rect(footer_r.left + 16.0, row1_top, 74.0, 50.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let svc_sw_r = rect(footer_r.left + 92.0, row1_top + 13.0, 42.0, 24.0);
        self.push_hit(HitId::ServiceToggle, svc_sw_r, false);
        draw_toggle(svc_sw_r, self.service_running);

        draw_text(
            rt,
            "自动隐私屏",
            &self.gfx.fmt_body,
            rect(footer_r.right - 134.0, row1_top, 74.0, 50.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let priv_r = rect(footer_r.right - 56.0, row1_top + 13.0, 42.0, 24.0);
        self.push_hit(HitId::PrivacyToggle, priv_r, false);
        draw_toggle(priv_r, snap.config.auto_privacy);

        // Hairline divider between Row 1 and Row 2
        rt.DrawLine(
            pt2(footer_r.left + 14.0, footer_r.top + 51.0),
            pt2(footer_r.right - 14.0, footer_r.top + 51.0),
            &b_border,
            0.8,
            None,
        );

        // Row 2 (y: +52..+102): 开机自启 + 退出
        let row2_top = footer_r.top + 52.0;
        draw_text(
            rt,
            "开机自启",
            &self.gfx.fmt_body,
            rect(footer_r.left + 16.0, row2_top, 74.0, 50.0),
            &b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let sw_r = rect(footer_r.left + 92.0, row2_top + 13.0, 42.0, 24.0);
        self.push_hit(HitId::AutostartToggle, sw_r, false);
        draw_toggle(sw_r, self.autostart);

        let quit_r = rect(footer_r.right - 72.0, row2_top + 9.0, 58.0, 32.0);
        self.push_hit(HitId::QuitApp, quit_r, false);
        if self.hover == Some(HitId::QuitApp) {
            rt.FillRoundedRectangle(&rrect(quit_r, 9.0), &b_hover);
        }
        rt.DrawRoundedRectangle(&rrect(quit_r, 9.0), &b_border, 1.0, None);
        draw_text(
            rt,
            "退出",
            &self.gfx.fmt_pill,
            quit_r,
            &b_sec,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let top = footer_r.top + 104.0;
        rt.DrawLine(pt2(footer_r.left + 14.0, top - 1.0),
            pt2(footer_r.right - 14.0, top - 1.0), &b_border, 0.8, None);
        let (label, action) = if self.driver_task.is_some() {
            ("虚拟显示驱动", "处理中…")
        } else {
            self.driver_state.labels()
        };
        draw_text(rt, label, &self.gfx.fmt_body,
            rect(footer_r.left + 16.0, top, 238.0, 50.0), &b_text, DWRITE_TEXT_ALIGNMENT_LEADING);
        let button = rect(footer_r.right - 116.0, top + 9.0, 102.0, 32.0);
        if self.driver_task.is_none() {
            self.push_hit(HitId::DisplayDriver, button, false);
            if self.hover == Some(HitId::DisplayDriver) {
                rt.FillRoundedRectangle(&rrect(button, 9.0), &b_hover);
            }
        }
        rt.DrawRoundedRectangle(&rrect(button, 9.0), &b_border, 1.0, None);
        draw_text(rt, action, &self.gfx.fmt_pill, button, &b_text, DWRITE_TEXT_ALIGNMENT_CENTER);

        let top = footer_r.top + 156.0;
        rt.DrawLine(pt2(footer_r.left + 14.0, top - 1.0),
            pt2(footer_r.right - 14.0, top - 1.0), &b_border, 0.8, None);
        let path = self.runtime.effective_share_dir();
        let folder = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let short = if folder.chars().count() > 17 {
            format!("…{}", folder.chars().skip(folder.chars().count() - 16).collect::<String>())
        } else {
            folder.into_owned()
        };
        draw_text(rt, "共享文件夹", &self.gfx.fmt_body,
            rect(footer_r.left + 16.0, top + 3.0, 215.0, 23.0), &b_text, DWRITE_TEXT_ALIGNMENT_LEADING);
        draw_text(rt, &short, &self.gfx.fmt_small,
            rect(footer_r.left + 16.0, top + 25.0, 215.0, 20.0), &b_sec, DWRITE_TEXT_ALIGNMENT_LEADING);
        for (id, title, right) in [(HitId::SharePath, "路径", 138.0), (HitId::ShareOpen, "打开", 72.0)] {
            let button = rect(footer_r.right - right, top + 9.0, 58.0, 32.0);
            self.push_hit(id, button, false);
            if self.hover == Some(id) {
                rt.FillRoundedRectangle(&rrect(button, 9.0), &b_hover);
            }
            rt.DrawRoundedRectangle(&rrect(button, 9.0), &b_border, 1.0, None);
            draw_text(rt, title, &self.gfx.fmt_pill, button, &b_text, DWRITE_TEXT_ALIGNMENT_CENTER);
        }

        // Subtle outer border for crisp glass edge
        rt.DrawRoundedRectangle(
            &rrect(rect(0.5, 0.5, w - 1.0, h - 1.0), 8.0),
            &b_border,
            1.0,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_client_tab(
        &self,
        _w: f32,
        _h: f32,
        pad: f32,
        content_w: f32,
        start_y: f32,
        b_card: &ID2D1SolidColorBrush,
        b_card_sub: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_border_strong: &ID2D1SolidColorBrush,
        b_hover: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        b_sec: &ID2D1SolidColorBrush,
        b_muted: &ID2D1SolidColorBrush,
        b_accent: &ID2D1SolidColorBrush,
        b_accent_fg: &ID2D1SolidColorBrush,
    ) {
        let rt = &self.gfx.rt;
        let mut y = start_y;

        // Card 1: Remote Host Address
        let addr_card = rect(pad, y, content_w, 86.0);
        rt.FillRoundedRectangle(&rrect(addr_card, 14.0), b_card);
        rt.DrawRoundedRectangle(&rrect(addr_card, 14.0), b_border, 1.0, None);
        draw_text(
            rt,
            "远程地址",
            &self.gfx.fmt_label,
            rect(addr_card.left + 16.0, addr_card.top + 10.0, 120.0, 20.0),
            b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let addr_field = rect(addr_card.left + 16.0, addr_card.top + 36.0, content_w - 32.0, 36.0);
        self.push_hit(HitId::ClientAddrField, addr_field, true);
        rt.FillRoundedRectangle(&rrect(addr_field, 9.0), b_card_sub);
        let addr_focused = self.client_focus == ClientFocusField::Address;
        rt.DrawRoundedRectangle(
            &rrect(addr_field, 9.0),
            if addr_focused { b_border_strong } else { b_border },
            if addr_focused { 1.4 } else { 1.0 },
            None,
        );
        let addr_show = if self.client_addr_draft.is_empty() && !addr_focused {
            "IP 或 IP:21980".to_string()
        } else if addr_focused && self.caret_visible {
            format!("{}|", self.client_addr_draft)
        } else {
            self.client_addr_draft.clone()
        };
        draw_text(
            rt,
            &addr_show,
            &self.gfx.fmt_mono,
            rect(addr_field.left + 12.0, addr_field.top, addr_field.right - addr_field.left - 24.0, 36.0),
            if self.client_addr_draft.is_empty() && !addr_focused { b_muted } else { b_text },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Card 2: Secret
        y += 98.0;
        let sec_card = rect(pad, y, content_w, 86.0);
        rt.FillRoundedRectangle(&rrect(sec_card, 14.0), b_card);
        rt.DrawRoundedRectangle(&rrect(sec_card, 14.0), b_border, 1.0, None);
        draw_text(
            rt,
            "连接口令",
            &self.gfx.fmt_label,
            rect(sec_card.left + 16.0, sec_card.top + 10.0, 120.0, 20.0),
            b_sec,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let rev_btn = rect(sec_card.right - 60.0, sec_card.top + 8.0, 44.0, 22.0);
        self.push_hit(HitId::ClientSecretReveal, rev_btn, false);
        if self.hover == Some(HitId::ClientSecretReveal) {
            rt.FillRoundedRectangle(&rrect(rev_btn, 6.0), b_hover);
        }
        draw_text(
            rt,
            if self.client_reveal_secret { "隐藏" } else { "显示" },
            &self.gfx.fmt_small,
            rev_btn,
            b_sec,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        let sec_field = rect(sec_card.left + 16.0, sec_card.top + 36.0, content_w - 32.0, 36.0);
        self.push_hit(HitId::ClientSecretField, sec_field, true);
        rt.FillRoundedRectangle(&rrect(sec_field, 9.0), b_card_sub);
        let sec_focused = self.client_focus == ClientFocusField::Secret;
        rt.DrawRoundedRectangle(
            &rrect(sec_field, 9.0),
            if sec_focused { b_border_strong } else { b_border },
            if sec_focused { 1.4 } else { 1.0 },
            None,
        );
        let sec_show = if self.client_secret_draft.is_empty() && !sec_focused {
            "输入远端连接口令".to_string()
        } else {
            let base = if self.client_reveal_secret || sec_focused {
                self.client_secret_draft.clone()
            } else {
                "•".repeat(self.client_secret_draft.chars().count().clamp(6, 16))
            };
            if sec_focused && self.caret_visible {
                format!("{base}|")
            } else {
                base
            }
        };
        draw_text(
            rt,
            &sec_show,
            &self.gfx.fmt_mono,
            rect(sec_field.left + 12.0, sec_field.top, sec_field.right - sec_field.left - 24.0, 36.0),
            if self.client_secret_draft.is_empty() && !sec_focused { b_muted } else { b_text },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        // Card 3: Quality (FPS + Bitrate)
        y += 98.0;
        let q_card = rect(pad, y, content_w, 96.0);
        rt.FillRoundedRectangle(&rrect(q_card, 14.0), b_card);
        rt.DrawRoundedRectangle(&rrect(q_card, 14.0), b_border, 1.0, None);
        draw_text(
            rt,
            "帧率",
            &self.gfx.fmt_body,
            rect(q_card.left + 16.0, q_card.top + 10.0, 52.0, 32.0),
            b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        for (i, fps) in [30u8, 60, 90, 120].iter().enumerate() {
            let pill = rect(q_card.right - 256.0 + i as f32 * 62.0, q_card.top + 12.0, 56.0, 28.0);
            let id = HitId::ClientFps(*fps);
            self.push_hit(id, pill, false);
            let active = self.client_cfg.fps == *fps;
            if active {
                rt.FillRoundedRectangle(&rrect(pill, 8.0), b_accent);
            } else {
                if self.hover == Some(id) {
                    rt.FillRoundedRectangle(&rrect(pill, 8.0), b_hover);
                }
                rt.DrawRoundedRectangle(&rrect(pill, 8.0), b_border, 1.0, None);
            }
            draw_text(
                rt,
                &format!("{fps}"),
                &self.gfx.fmt_pill,
                pill,
                if active { b_accent_fg } else { b_text },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
        rt.DrawLine(
            pt2(q_card.left + 14.0, q_card.top + 48.0),
            pt2(q_card.right - 14.0, q_card.top + 48.0),
            b_border,
            0.8,
            None,
        );
        draw_text(
            rt,
            "码率",
            &self.gfx.fmt_body,
            rect(q_card.left + 16.0, q_card.top + 54.0, 52.0, 32.0),
            b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let cur_mbps = self.client_cfg.bitrate_kbps / 1000;
        for (i, mbps) in [35u32, 60, 80, 120].iter().enumerate() {
            let pill = rect(q_card.right - 256.0 + i as f32 * 62.0, q_card.top + 56.0, 56.0, 28.0);
            let id = HitId::ClientBitrate(*mbps);
            self.push_hit(id, pill, false);
            let active = cur_mbps == *mbps;
            if active {
                rt.FillRoundedRectangle(&rrect(pill, 8.0), b_accent);
            } else {
                if self.hover == Some(id) {
                    rt.FillRoundedRectangle(&rrect(pill, 8.0), b_hover);
                }
                rt.DrawRoundedRectangle(&rrect(pill, 8.0), b_border, 1.0, None);
            }
            draw_text(
                rt,
                &format!("{mbps}M"),
                &self.gfx.fmt_pill,
                pill,
                if active { b_accent_fg } else { b_text },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        // Card 4: Options (Ctrl<->Cmd + Audio)
        y += 108.0;
        let opt_card = rect(pad, y, content_w, 52.0);
        rt.FillRoundedRectangle(&rrect(opt_card, 14.0), b_card);
        rt.DrawRoundedRectangle(&rrect(opt_card, 14.0), b_border, 1.0, None);
        let draw_toggle = |r: D2D_RECT_F, on: bool| {
            let radius = (r.bottom - r.top) * 0.5;
            if on {
                rt.FillRoundedRectangle(&rrect(r, radius), b_accent);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt2(r.right - radius, (r.top + r.bottom) * 0.5),
                        radiusX: radius - 3.0,
                        radiusY: radius - 3.0,
                    },
                    b_accent_fg,
                );
            } else {
                rt.FillRoundedRectangle(&rrect(r, radius), b_card_sub);
                rt.DrawRoundedRectangle(&rrect(r, radius), b_border, 1.0, None);
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt2(r.left + radius, (r.top + r.bottom) * 0.5),
                        radiusX: radius - 3.5,
                        radiusY: radius - 3.5,
                    },
                    b_sec,
                );
            }
        };
        draw_text(
            rt,
            "Ctrl↔Cmd",
            &self.gfx.fmt_body,
            rect(opt_card.left + 16.0, opt_card.top, 84.0, 52.0),
            b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let swap_sw = rect(opt_card.left + 104.0, opt_card.top + 14.0, 42.0, 24.0);
        self.push_hit(HitId::ClientSwapCmd, swap_sw, false);
        draw_toggle(swap_sw, self.client_cfg.swap_ctrl_cmd);

        draw_text(
            rt,
            "同步声音",
            &self.gfx.fmt_body,
            rect(opt_card.right - 134.0, opt_card.top, 74.0, 52.0),
            b_text,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let audio_sw = rect(opt_card.right - 56.0, opt_card.top + 14.0, 42.0, 24.0);
        self.push_hit(HitId::ClientAudio, audio_sw, false);
        draw_toggle(audio_sw, self.client_cfg.audio_enabled);

        // Primary Connect Button
        y += 66.0;
        let conn_btn = rect(pad, y, content_w, 44.0);
        self.push_hit(HitId::ClientConnect, conn_btn, false);
        rt.FillRoundedRectangle(&rrect(conn_btn, 12.0), b_accent);
        draw_text(
            rt,
            "连接",
            &self.gfx.fmt_body,
            conn_btn,
            b_accent_fg,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn push_hit(&self, id: HitId, rect: D2D_RECT_F, cursor_ibeam: bool) {
        self.hit_zones.borrow_mut().push(HitZone {
            id,
            rect,
            cursor_ibeam,
        });
    }
}

fn pt2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn rrect(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    }
}

unsafe fn choose_share_dir(hwnd: HWND) -> Result<Option<String>> {
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    dialog.SetOptions(FOS_PICKFOLDERS | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM)?;
    if let Err(e) = dialog.Show(Some(hwnd)) {
        if e.code().0 as u32 == 0x800704C7 { return Ok(None); }
        return Err(e.into());
    }
    let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
    let result = path.to_string();
    windows::Win32::System::Com::CoTaskMemFree(Some(path.0.cast()));
    Ok(Some(result?))
}

unsafe fn draw_text(
    rt: &ID2D1DCRenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    layout: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) {
    let _ = fmt.SetTextAlignment(align);
    let wide: Vec<u16> = text.encode_utf16().collect();
    rt.DrawText(
        &wide,
        fmt,
        &layout,
        brush,
        Default::default(),
        Default::default(),
    );
}

unsafe fn draw_minimize_icon(rt: &ID2D1DCRenderTarget, r: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
    let cy = (r.top + r.bottom) * 0.5;
    let cx = (r.left + r.right) * 0.5;
    rt.DrawLine(pt2(cx - 5.0, cy), pt2(cx + 5.0, cy), brush, 1.3, None);
}

unsafe fn draw_close_icon(rt: &ID2D1DCRenderTarget, r: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
    let cx = (r.left + r.right) * 0.5;
    let cy = (r.top + r.bottom) * 0.5;
    let d = 4.6;
    rt.DrawLine(pt2(cx - d, cy - d), pt2(cx + d, cy + d), brush, 1.3, None);
    rt.DrawLine(pt2(cx + d, cy - d), pt2(cx - d, cy + d), brush, 1.3, None);
}

unsafe fn draw_theme_icon(
    rt: &ID2D1DCRenderTarget,
    r: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
    dark_mode: bool,
) {
    let cx = (r.left + r.right) * 0.5;
    let cy = (r.top + r.bottom) * 0.5;
    if dark_mode {
        // Monochrome Sun vector
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: pt2(cx, cy),
                radiusX: 3.4,
                radiusY: 3.4,
            },
            brush,
            1.25,
            None,
        );
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            rt.DrawLine(
                pt2(cx + c * 5.2, cy + s * 5.2),
                pt2(cx + c * 7.2, cy + s * 7.2),
                brush,
                1.2,
                None,
            );
        }
    } else {
        // Monochrome Crescent / contrast ring vector
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: pt2(cx, cy),
                radiusX: 5.5,
                radiusY: 5.5,
            },
            brush,
            1.3,
            None,
        );
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: pt2(cx - 1.6, cy),
                radiusX: 3.2,
                radiusY: 4.3,
            },
            brush,
        );
    }
}

unsafe fn draw_copy_icon(rt: &ID2D1DCRenderTarget, r: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
    let cx = (r.left + r.right) * 0.5;
    let cy = (r.top + r.bottom) * 0.5;
    let front = rect(cx - 5.5, cy - 3.0, 8.5, 9.5);
    rt.DrawRoundedRectangle(&rrect(front, 1.8), brush, 1.2, None);
    rt.DrawLine(pt2(cx - 2.5, cy - 5.8), pt2(cx + 5.5, cy - 5.8), brush, 1.2, None);
    rt.DrawLine(pt2(cx + 5.5, cy - 5.8), pt2(cx + 5.5, cy + 3.0), brush, 1.2, None);
}

unsafe fn draw_eye_icon(
    rt: &ID2D1DCRenderTarget,
    r: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
    revealed: bool,
) {
    let cx = (r.left + r.right) * 0.5;
    let cy = (r.top + r.bottom) * 0.5;
    rt.DrawEllipse(
        &D2D1_ELLIPSE {
            point: pt2(cx, cy),
            radiusX: 6.5,
            radiusY: 4.0,
        },
        brush,
        1.2,
        None,
    );
    rt.FillEllipse(
        &D2D1_ELLIPSE {
            point: pt2(cx, cy),
            radiusX: 2.0,
            radiusY: 2.0,
        },
        brush,
    );
    if !revealed {
        rt.DrawLine(pt2(cx - 6.0, cy + 5.0), pt2(cx + 6.0, cy - 5.0), brush, 1.3, None);
    }
}

/// Brings an already-running Zhichi host window to the foreground if one exists.
pub fn focus_existing_instance() -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(WINDOW_CLASS_NAME, PCWSTR::null()) {
            if !hwnd.0.is_null() {
                let _ = PostMessageW(Some(hwnd), WM_APP_SHOW, WPARAM(0), LPARAM(0));
                return true;
            }
        }
        false
    }
}

pub fn run_gui(
    runtime: Arc<HostRuntimeState>,
    privacy: Arc<PrivacyController>,
    embedded: Arc<EmbeddedServerController>,
    start_minimized: bool,
) -> Result<()> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();

        let res = run_gui_inner(runtime, privacy, embedded, start_minimized);

        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

unsafe fn run_gui_inner(
    runtime: Arc<HostRuntimeState>,
    privacy: Arc<PrivacyController>,
    embedded: Arc<EmbeddedServerController>,
    start_minimized: bool,
) -> Result<()> {
    let hinstance = GetModuleHandleW(None)?;
    let app_icon = LoadIconW(Some(hinstance.into()), PCWSTR(1 as *const u16))
        .unwrap_or_default();

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        hIcon: app_icon,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: WINDOW_CLASS_NAME,
        ..Default::default()
    };
    RegisterClassW(&wc);

    let initial_cfg = runtime.config_snapshot();
    let dark_mode = initial_cfg.theme.eq_ignore_ascii_case("dark");
    let gfx = GfxResources::new()?;

    let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1280);
    let screen_h = GetSystemMetrics(SM_CYSCREEN).max(720);
    // Borderless popup with minimize support so Win11 DWM applies rounded corners, shadow,
    // and Acrylic backdrop WITHOUT painting ghost native caption buttons (- [] x).
    let style = WS_POPUP | WS_MINIMIZEBOX;

    let hwnd = CreateWindowExW(
        WS_EX_APPWINDOW,
        WINDOW_CLASS_NAME,
        WINDOW_TITLE,
        style,
        (screen_w - 480) / 2,
        (screen_h - 600) / 2,
        480,
        600,
        None,
        None,
        Some(hinstance.into()),
        None,
    )
    .context("CreateWindowExW")?;

    let dpi = GetDpiForWindow(hwnd).max(96);
    let scale = dpi as f32 / 96.0;
    let phys_w = (LOGICAL_WIDTH * scale).round() as i32;
    let phys_h = (LOGICAL_HEIGHT * scale).round() as i32;
    let pos_x = (screen_w - phys_w) / 2;
    let pos_y = (screen_h - phys_h) / 2;
    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
        hwnd,
        None,
        pos_x,
        pos_y,
        phys_w,
        phys_h,
        windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
            | windows::Win32::UI::WindowsAndMessaging::SWP_FRAMECHANGED,
    );

    let initial_svc = service::is_service_running();
    let initial_remote = if initial_svc {
        ipc::query_status()
    } else {
        None
    };
    let client_cfg = crate::client::ClientConnectConfig::load_or_default(
        &crate::client::ClientConnectConfig::config_path(),
    );
    let client_addr_draft = client_cfg.display_address();
    let client_secret_draft = client_cfg.secret.clone();
    let state = Box::new(AppState {
        hwnd,
        runtime,
        privacy,
        embedded,
        driver_state: crate::driver::State::Error,
        driver_task: Some(crate::driver::start(None)),
        service_running: initial_svc || initial_remote.is_some(),
        service_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        remote_worker: initial_remote,
        gfx,
        dpi,
        dark_mode,
        addresses: enumerate_ipv4_addresses(),
        selected_nic: 0,
        reveal_secret: false,
        editing_secret: false,
        secret_draft: String::new(),
        caret_visible: true,
        autostart: is_autostart_enabled(),
        hover: None,
        tracking_mouse: false,
        hit_zones: RefCell::new(Vec::new()),
        toast_text: None,
        toast_until: Instant::now(),
        tray_added: false,
        tray_icon: app_icon,
        tick_counter: 0,
        active_tab: ActiveTab::Host,
        client_cfg,
        client_addr_draft,
        client_secret_draft,
        client_focus: ClientFocusField::None,
        client_reveal_secret: false,
    });
    let state_ptr = Box::into_raw(state);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

    (*state_ptr).apply_dwm_backdrop();
    (*state_ptr).add_tray_icon();
    SetTimer(Some(hwnd), TIMER_REFRESH, 500, None);

    if start_minimized {
        let _ = ShowWindow(hwnd, SW_HIDE);
    } else {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

unsafe fn get_state(hwnd: HWND) -> Option<&'static mut AppState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => LRESULT(0),
        WM_ERASEBKGND => LRESULT(1),
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCHITTEST => {
            let Some(st) = get_state(hwnd) else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            let screen_x = (lparam.0 & 0xFFFF) as i16 as i32;
            let screen_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT {
                x: screen_x,
                y: screen_y,
            };
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
            let scale = st.dpi_scale();
            let dx = pt.x as f32 / scale;
            let dy = pt.y as f32 / scale;
            if dy < 54.0 && st.hit_test_dip(dx, dy).is_none() {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_SETCURSOR => {
            if let Some(st) = get_state(hwnd) {
                if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                    let scale = st.dpi_scale();
                    let cursor_id = match st.hit_test_dip(pt.x as f32 / scale, pt.y as f32 / scale) {
                        Some(z) if z.cursor_ibeam => IDC_IBEAM,
                        Some(_) => IDC_HAND,
                        None => IDC_ARROW,
                    };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if let Some(st) = get_state(hwnd) {
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    st.tracking_mouse = true;
                }
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.dpi_scale();
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.dpi_scale();
                let next = st.hit_test_dip(x, y).map(|z| z.id);
                if st.hover != next {
                    st.hover = next;
                    st.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_ID => {
            if let Some(st) = get_state(hwnd) {
                st.tracking_mouse = false;
                if st.hover.is_some() {
                    st.hover = None;
                    st.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(st) = get_state(hwnd) {
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.dpi_scale();
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.dpi_scale();
                if let Some(zone) = st.hit_test_dip(x, y) {
                    st.handle_click(zone.id);
                } else if st.editing_secret {
                    st.commit_secret_edit();
                } else if st.client_focus != ClientFocusField::None {
                    st.client_focus = ClientFocusField::None;
                    st.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if let Some(st) = get_state(hwnd) {
                let vk = wparam.0 as u16;
                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                if st.active_tab == ActiveTab::Client && st.client_focus != ClientFocusField::None {
                    let target = match st.client_focus {
                        ClientFocusField::Address => &mut st.client_addr_draft,
                        ClientFocusField::Secret => &mut st.client_secret_draft,
                        ClientFocusField::None => unreachable!(),
                    };
                    if vk == VK_RETURN.0 {
                        st.launch_client_connection();
                    } else if vk == VK_ESCAPE.0 {
                        st.client_focus = ClientFocusField::None;
                        st.invalidate();
                    } else if vk == VK_BACK.0 {
                        target.pop();
                        st.caret_visible = true;
                        st.invalidate();
                    } else if ctrl && (vk == b'V' as u16) {
                        if let Some(clip) = read_clipboard_text() {
                            let clean: String = clip
                                .chars()
                                .filter(|c| !c.is_control())
                                .take(64)
                                .collect();
                            target.push_str(&clean);
                            target.truncate(96);
                            st.invalidate();
                        }
                    } else if ctrl && (vk == b'A' as u16) {
                        target.clear();
                        st.invalidate();
                    }
                } else if st.editing_secret {
                    if vk == VK_RETURN.0 {
                        st.commit_secret_edit();
                    } else if vk == VK_ESCAPE.0 {
                        st.editing_secret = false;
                        st.invalidate();
                    } else if vk == VK_BACK.0 {
                        st.secret_draft.pop();
                        st.caret_visible = true;
                        st.invalidate();
                    } else if ctrl && (vk == b'V' as u16) {
                        if let Some(clip) = read_clipboard_text() {
                            let clean: String = clip
                                .chars()
                                .filter(|c| !c.is_control())
                                .take(48)
                                .collect();
                            st.secret_draft.push_str(&clean);
                            st.secret_draft.truncate(64);
                            st.invalidate();
                        }
                    } else if ctrl && (vk == b'A' as u16) {
                        st.secret_draft.clear();
                        st.invalidate();
                    }
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(st) = get_state(hwnd) {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    if !ch.is_control() {
                        if st.active_tab == ActiveTab::Client
                            && st.client_focus != ClientFocusField::None
                        {
                            let target = match st.client_focus {
                                ClientFocusField::Address => &mut st.client_addr_draft,
                                ClientFocusField::Secret => &mut st.client_secret_draft,
                                ClientFocusField::None => unreachable!(),
                            };
                            if target.chars().count() < 64 {
                                target.push(ch);
                                st.caret_visible = true;
                                st.invalidate();
                            }
                        } else if st.editing_secret && st.secret_draft.chars().count() < 48 {
                            st.secret_draft.push(ch);
                            st.caret_visible = true;
                            st.invalidate();
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(st) = get_state(hwnd) {
                st.tick_counter = st.tick_counter.wrapping_add(1);
                if let Some((state, notice)) = st.driver_task.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    st.driver_task = None;
                    st.driver_state = state;
                    if let Some(text) = notice { st.show_toast(text); }
                }
                if st.editing_secret || st.client_focus != ClientFocusField::None {
                    st.caret_visible = !st.caret_visible;
                }
                if st.tick_counter % 2 == 0 {
                    st.poll_service_state();
                }
                if st.tick_counter % 10 == 0 {
                    st.addresses = enumerate_ipv4_addresses();
                }
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(st) = get_state(hwnd) {
                st.dpi = (wparam.0 & 0xFFFF) as u32;
                let suggested = *(lparam.0 as *const RECT);
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                );
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(st) = get_state(hwnd) {
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            if let Some(st) = get_state(hwnd) {
                st.paint();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PICK_SHARE => {
            let result = choose_share_dir(hwnd);
            if let Some(st) = get_state(hwnd) {
                match result {
                    Ok(Some(path)) => {
                        if st.runtime.set_share_dir(path).is_err() {
                            st.show_toast("路径保存失败");
                        } else if st.service_running && !ipc::send_reload() {
                            st.show_toast("服务重载失败");
                        }
                    }
                    Err(_) => st.show_toast("无法选择文件夹"),
                    Ok(None) => {}
                }
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            if let Some(st) = get_state(hwnd) {
                let ev = (lparam.0 & 0xFFFF) as u32;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                    st.invalidate();
                } else if ev == WM_RBUTTONUP {
                    st.show_tray_menu();
                }
            }
            LRESULT(0)
        }
        WM_APP_SHOW => {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if let Some(st) = get_state(hwnd) {
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(st) = get_state(hwnd) {
                match wparam.0 & 0xFFFF {
                    MENU_ID_SHOW => {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    MENU_ID_THEME => st.toggle_theme(),
                    MENU_ID_QUIT => {
                        st.remove_tray_icon();
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing window hides to system tray so remote session stays alive
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let mut boxed = Box::from_raw(ptr);
                boxed.remove_tray_icon();
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
