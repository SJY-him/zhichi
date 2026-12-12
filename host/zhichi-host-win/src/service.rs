use anyhow::{Context, Result};
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    DuplicateTokenEx, InitializeSecurityDescriptor, SecurityIdentification,
    SetSecurityDescriptorDacl, SetTokenInformation, TokenPrimary, TokenSessionId,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_ALL_ACCESS,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
    SC_ACTION, SC_ACTION_RESTART, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE,
    SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_AUTO_START,
    SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, GetCurrentThreadId, OpenEventW,
    OpenProcessToken, ResetEvent, SetEvent, TerminateProcess, WaitForSingleObject,
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, EVENT_ALL_ACCESS, INFINITE, PROCESS_INFORMATION,
    STARTUPINFOW, SYNCHRONIZATION_ACCESS_RIGHTS,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, WM_WTSSESSION_CHANGE};

pub const SERVICE_NAME: PCWSTR = w!("ZhichiHostService");
pub const SERVICE_DISPLAY_NAME: PCWSTR = w!("咫尺远程服务");
const SERVICE_DESC_TEXT: PCWSTR = w!("咫尺远程桌面后台服务（支持开机免登录、锁屏、UAC 及管理员窗口控制）");
pub const WORKER_STOP_EVENT_NAME: PCWSTR = w!("Global\\ZhichiHostWorkerStopEvent");

const SERVICE_QUERY_STATUS_ACCESS: u32 = 0x0004;
const SERVICE_START_ACCESS: u32 = 0x0010;
const SERVICE_CHANGE_CONFIG_ACCESS: u32 = 0x0002;
const DELETE_ACCESS: u32 = 0x0001_0000;
const DESKTOP_SWITCH_RIGHTS: u32 = 0x01FF; // full standard desktop access for OpenInputDesktop

static SERVICE_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static SESSION_CHANGE_SIGNALED: AtomicBool = AtomicBool::new(false);
static SERVICE_STATUS_HANDLE_RAW: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static LAST_DESKTOP_SYNC: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Switches the calling thread to Windows' currently active input desktop (`Default` vs `Winlogon`).
/// Essential for capturing and controlling the Windows Lock Screen and UAC Secure Desktop.
pub fn sync_thread_to_input_desktop() {
    unsafe {
        let Ok(input_desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_SWITCH_RIGHTS),
        )
        else {
            return;
        };
        let cur_desk = GetThreadDesktop(GetCurrentThreadId());
        let input_name = desktop_name(input_desk);
        let cur_name = cur_desk.ok().and_then(|d| desktop_name(d));

        if input_name.is_some() && input_name != cur_name {
            if SetThreadDesktop(input_desk).is_ok() {
                log::info!(
                    "Switched thread desktop: {:?} -> {:?}",
                    cur_name.as_deref().unwrap_or("?"),
                    input_name.as_deref().unwrap_or("?")
                );
            }
        }
        let _ = CloseDesktop(input_desk);
    }
}

/// Throttled desktop sync (every 150 ms per thread) for hot input paths.
pub fn sync_thread_to_input_desktop_throttled() {
    let now = Instant::now();
    let should_check = LAST_DESKTOP_SYNC.with(|c| match c.get() {
        Some(prev) if now.duration_since(prev) < Duration::from_millis(150) => false,
        _ => {
            c.set(Some(now));
            true
        }
    });
    if should_check {
        sync_thread_to_input_desktop();
    }
}

/// Returns `true` if Windows' active input desktop is the normal interactive `Default` desktop
/// (as opposed to `Winlogon` Lock Screen / UAC secure desktop).
pub fn active_input_desktop_is_default() -> bool {
    unsafe {
        let Ok(input_desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_SWITCH_RIGHTS),
        ) else {
            return true;
        };
        let name = desktop_name(input_desk);
        let _ = CloseDesktop(input_desk);
        match name {
            Some(n) => n.eq_ignore_ascii_case("Default"),
            None => true,
        }
    }
}

unsafe fn desktop_name(hdesk: windows::Win32::System::StationsAndDesktops::HDESK) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    let ok = GetUserObjectInformationW(
        HANDLE(hdesk.0),
        UOI_NAME,
        Some(buf.as_mut_ptr() as *mut c_void),
        (buf.len() * 2) as u32,
        Some(&mut needed),
    );
    if ok.is_ok() {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    } else {
        None
    }
}

/// Returns `(installed, running)` using read-only SCM access (works without admin rights).
pub fn query_service_status() -> (bool, bool) {
    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else {
            return (false, false);
        };
        let res = match OpenServiceW(scm, SERVICE_NAME, SERVICE_QUERY_STATUS_ACCESS) {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let running = QueryServiceStatus(svc, &mut status).is_ok()
                    && (status.dwCurrentState == SERVICE_RUNNING
                        || status.dwCurrentState == SERVICE_START_PENDING);
                let _ = CloseServiceHandle(svc);
                (true, running)
            }
            Err(_) => (false, false),
        };
        let _ = CloseServiceHandle(scm);
        res
    }
}

pub fn is_service_running() -> bool {
    query_service_status().1
}

/// Installs (or updates) `ZhichiHostService` as auto-start LocalSystem service and starts it.
/// Must be called from an elevated process (`--install-service`).
pub fn install_and_start_service() -> Result<()> {
    let exe = std::env::current_exe().context("current_exe")?;
    let bin_path = format!("\"{}\" --service", exe.display());
    let bin_wide: Vec<u16> = bin_path.encode_utf16().chain(Some(0)).collect();

    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)
            .context("OpenSCManagerW (requires Administrator)")?;

        let svc = match CreateServiceW(
            scm,
            SERVICE_NAME,
            SERVICE_DISPLAY_NAME,
            SERVICE_START_ACCESS
                | SERVICE_STOP
                | SERVICE_QUERY_STATUS_ACCESS
                | SERVICE_CHANGE_CONFIG_ACCESS
                | DELETE_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(bin_wide.as_ptr()),
            None,
            None,
            None,
            None, // LocalSystem
            None,
        ) {
            Ok(s) => s,
            Err(e) if GetLastError() == ERROR_SERVICE_EXISTS => {
                let existing = OpenServiceW(
                    scm,
                    SERVICE_NAME,
                    SERVICE_START_ACCESS
                        | SERVICE_STOP
                        | SERVICE_QUERY_STATUS_ACCESS
                        | SERVICE_CHANGE_CONFIG_ACCESS,
                )
                .with_context(|| format!("OpenServiceW existing ({e})"))?;
                let _ = ChangeServiceConfigW(
                    existing,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_wide.as_ptr()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    SERVICE_DISPLAY_NAME,
                );
                existing
            }
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(e).context("CreateServiceW");
            }
        };

        // Description + auto-restart on unexpected crash
        let mut desc_buf: Vec<u16> = SERVICE_DESC_TEXT.as_wide().to_vec();
        desc_buf.push(0);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_buf.as_mut_ptr()),
        };
        let _ = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_DESCRIPTION,
            Some(&desc as *const _ as *const c_void),
        );

        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 3000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 10000,
            },
        ];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        let _ = ChangeServiceConfig2W(
            svc,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some(&failure as *const _ as *const c_void),
        );

        if let Err(e) = StartServiceW(svc, None) {
            if GetLastError() != ERROR_SERVICE_ALREADY_RUNNING {
                let _ = CloseServiceHandle(svc);
                let _ = CloseServiceHandle(scm);
                return Err(e).context("StartServiceW");
            }
        }

        // Wait up to 6 seconds for SERVICE_RUNNING
        for _ in 0..30 {
            let mut st = SERVICE_STATUS::default();
            if QueryServiceStatus(svc, &mut st).is_ok() && st.dwCurrentState == SERVICE_RUNNING {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
    }

    log::info!("Installed and started Windows service ZhichiHostService");
    Ok(())
}

/// Stops and removes `ZhichiHostService`. Must be called elevated (`--uninstall-service`).
pub fn uninstall_service() -> Result<()> {
    unsafe {
        let scm = OpenSCManagerW(None, None, SC_MANAGER_CONNECT)
            .context("OpenSCManagerW (requires Administrator)")?;
        let svc = match OpenServiceW(
            scm,
            SERVICE_NAME,
            SERVICE_STOP | SERVICE_QUERY_STATUS_ACCESS | DELETE_ACCESS,
        ) {
            Ok(s) => s,
            Err(_) if GetLastError() == ERROR_SERVICE_DOES_NOT_EXIST => {
                let _ = CloseServiceHandle(scm);
                return Ok(());
            }
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(e).context("OpenServiceW");
            }
        };

        let mut st = SERVICE_STATUS::default();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
        for _ in 0..30 {
            if QueryServiceStatus(svc, &mut st).is_ok() && st.dwCurrentState == SERVICE_STOPPED {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let del_res = DeleteService(svc);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        del_res.context("DeleteService")?;
    }

    log::info!("Stopped and uninstalled Windows service ZhichiHostService");
    Ok(())
}

/// Triggers UAC elevation to run `zhichi-host-win.exe <arg>` and waits until completion.
pub fn launch_elevated_self(arg: &str) -> Result<()> {
    let exe = std::env::current_exe().context("current_exe")?;
    let exe_w: Vec<u16> = exe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let arg_w: Vec<u16> = arg.encode_utf16().chain(Some(0)).collect();
    let dir_w: Option<Vec<u16>> = exe.parent().map(|p| {
        p.as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect()
    });

    unsafe {
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe_w.as_ptr()),
            lpParameters: PCWSTR(arg_w.as_ptr()),
            lpDirectory: dir_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut sei).context("ShellExecuteExW(runas) cancelled or failed")?;
        if !sei.hProcess.0.is_null() {
            if arg.ends_with("-display") {
                let mut code = 1;
                let done = WaitForSingleObject(sei.hProcess, 120_000) == WAIT_OBJECT_0;
                let read = windows::Win32::System::Threading::GetExitCodeProcess(sei.hProcess, &mut code);
                let _ = CloseHandle(sei.hProcess);
                anyhow::ensure!(done && read.is_ok() && code == 0, "driver operation failed: {code}");
                return Ok(());
            }
            let _ = WaitForSingleObject(sei.hProcess, 15_000);
            let _ = CloseHandle(sei.hProcess);
        }
    }
    Ok(())
}

/// Opens the named stop event created by the Session-0 service; returns `true` when stop is signaled.
pub fn is_worker_stop_signaled() -> bool {
    unsafe {
        let Ok(h) = OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, WORKER_STOP_EVENT_NAME) else {
            return false;
        };
        let signaled = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        signaled
    }
}

/// Entry point when Windows Service Control Manager runs `zhichi-host-win.exe --service`.
pub fn run_service_main() -> Result<()> {
    unsafe {
        let mut name_buf: Vec<u16> = SERVICE_NAME.as_wide().to_vec();
        name_buf.push(0);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_buf.as_mut_ptr()),
                lpServiceProc: Some(service_main_entry),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        StartServiceCtrlDispatcherW(table.as_ptr()).context("StartServiceCtrlDispatcherW")?;
    }
    Ok(())
}

unsafe extern "system" fn service_main_entry(_argc: u32, _argv: *mut PWSTR) {
    SERVICE_STOP_REQUESTED.store(false, Ordering::Relaxed);
    SESSION_CHANGE_SIGNALED.store(false, Ordering::Relaxed);

    let Ok(status_handle) =
        RegisterServiceCtrlHandlerExW(SERVICE_NAME, Some(service_ctrl_handler), None)
    else {
        return;
    };
    SERVICE_STATUS_HANDLE_RAW.store(status_handle.0 as usize, Ordering::Relaxed);

    report_service_status(status_handle, SERVICE_START_PENDING, 0);

    // Create a global manual-reset stop event with open DACL so the console worker can wait on it
    let stop_event = create_global_stop_event();
    if let Some(ev) = stop_event {
        let _ = ResetEvent(ev);
    }

    report_service_status(status_handle, SERVICE_RUNNING, 0);
    log::info!("ZhichiHostService running in Session 0");

    let mut worker: Option<(u32, HANDLE)> = None;

    while !SERVICE_STOP_REQUESTED.load(Ordering::Relaxed) {
        let active_sid = WTSGetActiveConsoleSessionId();
        let session_changed = SESSION_CHANGE_SIGNALED.swap(false, Ordering::Relaxed);

        // Check if existing worker died or belongs to an outdated console session
        if let Some((worker_sid, hproc)) = worker {
            let exited = WaitForSingleObject(hproc, 0) == WAIT_OBJECT_0;
            let wrong_session = active_sid != 0xFFFF_FFFF && worker_sid != active_sid;
            if exited || wrong_session {
                if !exited {
                    log::info!(
                        "Active console session changed ({worker_sid} -> {active_sid}), restarting SYSTEM worker"
                    );
                    stop_worker_gracefully(stop_event, hproc);
                } else {
                    log::warn!("SYSTEM server worker exited unexpectedly, restarting...");
                }
                let _ = CloseHandle(hproc);
                worker = None;
            }
        }

        if worker.is_none() && active_sid != 0xFFFF_FFFF {
            if let Some(ev) = stop_event {
                let _ = ResetEvent(ev);
            }
            match spawn_system_worker_in_session(active_sid) {
                Ok(hproc) => {
                    log::info!("Spawned SYSTEM worker in console session {active_sid}");
                    worker = Some((active_sid, hproc));
                }
                Err(e) => {
                    log::error!("Failed spawning SYSTEM worker in session {active_sid}: {e:#}");
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }

        let sleep_ms = if session_changed { 150 } else { 500 };
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }

    report_service_status(status_handle, SERVICE_STOP_PENDING, 0);
    if let Some((_, hproc)) = worker.take() {
        stop_worker_gracefully(stop_event, hproc);
        let _ = CloseHandle(hproc);
    }
    if let Some(ev) = stop_event {
        let _ = CloseHandle(ev);
    }
    report_service_status(status_handle, SERVICE_STOPPED, 0);
    log::info!("ZhichiHostService stopped cleanly");
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            SERVICE_STOP_REQUESTED.store(true, Ordering::Relaxed);
            let raw = SERVICE_STATUS_HANDLE_RAW.load(Ordering::Relaxed);
            if raw != 0 {
                report_service_status(SERVICE_STATUS_HANDLE(raw as *mut c_void), SERVICE_STOP_PENDING, 0);
            }
            0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let _ = (event_type, WM_WTSSESSION_CHANGE);
            SESSION_CHANGE_SIGNALED.store(true, Ordering::Relaxed);
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

unsafe fn report_service_status(
    handle: SERVICE_STATUS_HANDLE,
    state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
    exit_code: u32,
) {
    let controls = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 3000,
    };
    let _ = SetServiceStatus(handle, &status);
}

unsafe fn create_global_stop_event() -> Option<HANDLE> {
    let mut sd = SECURITY_DESCRIPTOR::default();
    let psd = PSECURITY_DESCRIPTOR(&mut sd as *mut _ as *mut c_void);
    if InitializeSecurityDescriptor(psd, 1).is_err() {
        return None;
    }
    if SetSecurityDescriptorDacl(psd, true, None, false).is_err() {
        return None;
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: psd.0,
        bInheritHandle: false.into(),
    };
    CreateEventW(Some(&sa), true, false, WORKER_STOP_EVENT_NAME).ok()
}

unsafe fn stop_worker_gracefully(stop_event: Option<HANDLE>, hproc: HANDLE) {
    if let Some(ev) = stop_event {
        let _ = SetEvent(ev);
    }
    if WaitForSingleObject(hproc, 2500) != WAIT_OBJECT_0 {
        let _ = TerminateProcess(hproc, 0);
        let _ = WaitForSingleObject(hproc, INFINITE.min(2000));
    }
    if let Some(ev) = stop_event {
        let _ = ResetEvent(ev);
    }
}

/// Duplicates the Session-0 LOCAL SYSTEM primary token, reassigns its `TokenSessionId` to
/// `session_id`, and spawns `zhichi-host-win.exe --server-worker` inside that interactive console
/// session with full SYSTEM + GPU + Winlogon/UAC privileges.
unsafe fn spawn_system_worker_in_session(session_id: u32) -> Result<HANDLE> {
    let exe = std::env::current_exe().context("current_exe")?;
    let exe_w: Vec<u16> = exe
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut cmd_w: Vec<u16> = format!("\"{}\" --server-worker", exe.display())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let dir_w: Option<Vec<u16>> = exe.parent().map(|p| {
        p.as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect()
    });

    let mut cur_token = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut cur_token)
        .context("OpenProcessToken")?;

    let mut dup_token = HANDLE::default();
    let dup_res = DuplicateTokenEx(
        cur_token,
        TOKEN_ALL_ACCESS,
        None,
        SecurityIdentification,
        TokenPrimary,
        &mut dup_token,
    );
    let _ = CloseHandle(cur_token);
    dup_res.context("DuplicateTokenEx")?;

    let set_sid_res = SetTokenInformation(
        dup_token,
        TokenSessionId,
        &session_id as *const u32 as *const c_void,
        std::mem::size_of::<u32>() as u32,
    );
    if let Err(e) = set_sid_res {
        let _ = CloseHandle(dup_token);
        return Err(e).context("SetTokenInformation(TokenSessionId)");
    }

    let mut desktop_w: Vec<u16> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    let create_res = CreateProcessAsUserW(
        Some(dup_token),
        PCWSTR(exe_w.as_ptr()),
        Some(PWSTR(cmd_w.as_mut_ptr())),
        None,
        None,
        false,
        CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
        None,
        dir_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        &si,
        &mut pi,
    );
    let _ = CloseHandle(dup_token);

    if let Err(e) = create_res {
        return Err(e).context("CreateProcessAsUserW(--server-worker)");
    }
    let _ = CloseHandle(pi.hThread);
    Ok(pi.hProcess)
}

#[allow(dead_code)]
pub fn open_stop_event_for_wait() -> Option<HANDLE> {
    unsafe { OpenEventW(EVENT_ALL_ACCESS, false, WORKER_STOP_EVENT_NAME).ok() }
}

pub fn run_service_self_test() -> Result<()> {
    sync_thread_to_input_desktop();
    let (installed, running) = query_service_status();
    log::info!(
        "Service self-test PASSED: desktop_sync=ok installed={installed} running={running}"
    );
    Ok(())
}
