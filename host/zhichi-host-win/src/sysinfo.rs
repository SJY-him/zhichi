use anyhow::{Context, Result};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

const CF_UNICODETEXT_U32: u32 = 13;
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "ZhichiHost";

#[derive(Debug, Clone)]
pub struct NetAddress {
    pub label: String,
    pub ip: String,
    pub priority: u8,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.0.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len))
}

/// Enumerates active IPv4 addresses, prioritizing EasyTier virtual NICs first,
/// followed by physical LAN/Wi-Fi adapters.
pub fn enumerate_ipv4_addresses() -> Vec<NetAddress> {
    let mut results = Vec::new();
    unsafe {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut buf_len: u32 = 16 * 1024;
        let mut buf: Vec<u8> = vec![0u8; buf_len as usize];

        let mut ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if ret == 111 {
            // ERROR_BUFFER_OVERFLOW
            buf.resize(buf_len as usize, 0);
            ret = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
        }
        if ret != 0 {
            return results;
        }

        let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cur.is_null() {
            let adapter = &*cur;
            // IfOperStatusUp == 1
            if adapter.OperStatus.0 == 1 {
                let friendly = pwstr_to_string(adapter.FriendlyName);
                let lower = friendly.to_ascii_lowercase();

                let mut ua = adapter.FirstUnicastAddress;
                while !ua.is_null() {
                    let addr = &*ua;
                    if !addr.Address.lpSockaddr.is_null() {
                        let sin = &*(addr.Address.lpSockaddr as *const SOCKADDR_IN);
                        let bytes = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                        let ip = format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]);

                        let is_loopback = bytes[0] == 127;
                        let is_apipa = bytes[0] == 169 && bytes[1] == 254;
                        let is_clash = bytes[0] == 198 && bytes[1] == 18;
                        if !is_loopback && !is_apipa && !is_clash {
                            let (label, priority) = if lower.starts_with("et_")
                                || lower.contains("easytier")
                            {
                                ("EasyTier".to_string(), 0)
                            } else if lower.contains("wi-fi")
                                || lower.contains("wlan")
                                || lower.contains("ethernet")
                                || lower.contains("以太网")
                            {
                                (friendly.clone(), 1)
                            } else if lower.contains("vethernet")
                                || lower.contains("wsl")
                                || lower.contains("vmware")
                                || lower.contains("virtual")
                            {
                                (friendly.clone(), 3)
                            } else {
                                (friendly.clone(), 2)
                            };

                            results.push(NetAddress {
                                label,
                                ip,
                                priority,
                            });
                        }
                    }
                    ua = addr.Next;
                }
            }
            cur = adapter.Next;
        }
    }

    results.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.ip.cmp(&b.ip)));
    results.dedup_by(|a, b| a.ip == b.ip);
    if results.is_empty() {
        results.push(NetAddress {
            label: "本机".to_string(),
            ip: "127.0.0.1".to_string(),
            priority: 9,
        });
    }
    results
}

pub fn clipboard_sequence_number() -> u32 {
    crate::service::sync_thread_to_input_desktop_throttled();
    unsafe { GetClipboardSequenceNumber() }
}

pub fn write_clipboard_text(text: &str) {
    crate::service::sync_thread_to_input_desktop_throttled();
    let wide = to_wide_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        let mut opened = false;
        for _ in 0..3 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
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

pub fn read_clipboard_text() -> Option<String> {
    crate::service::sync_thread_to_input_desktop_throttled();
    unsafe {
        let mut opened = false;
        for _ in 0..3 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return None;
        }
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT_U32).ok()?;
            let hmem = HGLOBAL(handle.0);
            let max_u16 = (GlobalSize(hmem) / 2).min(131_072);
            if max_u16 == 0 {
                return None;
            }
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hmem);
            Some(s)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(RUN_VALUE_NAME);
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut size = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
            && size > 2;
        let _ = RegCloseKey(hkey);
        exists
    }
}

pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(RUN_VALUE_NAME);
        let mut hkey = Default::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
        .ok()
        .context("RegOpenKeyExW Run")?;

        let res = if enabled {
            let exe = std::env::current_exe().context("current_exe")?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide = to_wide_null(&cmd);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * std::mem::size_of::<u16>(),
            );
            RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                Some(0),
                REG_SZ,
                Some(bytes),
            )
            .ok()
            .context("RegSetValueExW")
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        res
    }
}
