use std::ptr;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, StructuredStorage::CreateStreamOnHGlobal,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
use zhichi_proto::MAX_CLIPBOARD_IMAGE;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_PIXELS: usize = 32 * 1024 * 1024;

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 { unsafe { CoUninitialize() }; }
    }
}

fn with_wic<T>(f: impl FnOnce(&IWICImagingFactory) -> Option<T>) -> Option<T> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() && hr != RPC_E_CHANGED_MODE { return None; }
        let _apartment = Apartment(hr.is_ok());
        let factory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        f(&factory)
    }
}

#[derive(Debug, PartialEq)]
struct Bitmap {
    width: u32,
    height: u32,
    pixels: Vec<u8>, // top-down BGRA
}

fn pixel_count(width: u32, height: u32) -> Option<usize> {
    let count = (width as usize).checked_mul(height as usize)?;
    (1..=MAX_PIXELS).contains(&count).then_some(count)
}

fn parse_dib(data: &[u8]) -> Option<Bitmap> {
    let word = |i: usize| Some(u16::from_le_bytes(data.get(i..i+2)?.try_into().ok()?));
    let dword = |i: usize| Some(u32::from_le_bytes(data.get(i..i+4)?.try_into().ok()?));
    let header = dword(0)? as usize;
    let width = dword(4)?;
    let h = dword(8)? as i32;
    let height = h.unsigned_abs();
    let count = pixel_count(width, height)?;
    let bits = word(14)?;
    let compression = dword(16)?;
    if !matches!(header, 40 | 52 | 56 | 108 | 124) || word(12)? != 1
        || !matches!((bits, compression), (24, 0) | (32, 0) | (32, 3)) {
        return None;
    }
    let masks = if compression == 3 { [dword(48)?, dword(44)?, dword(40)?] } else {
        [0xff, 0xff00, 0xff0000]
    };
    let alpha = if compression == 3 && header >= 56 { dword(52)? } else { 0 };
    let mut used = 0;
    for mask in masks.into_iter().chain((alpha != 0).then_some(alpha)) {
        if mask == 0 || used & mask != 0 { return None; }
        let field = mask >> mask.trailing_zeros();
        if field & field.wrapping_add(1) != 0 { return None; }
        used |= mask;
    }
    let mut start = if compression == 3 && header == 40 { 52 } else { header };
    start = start.checked_add((dword(32)? as usize).checked_mul(4)?)?;
    let bytes = bits as usize / 8;
    let stride = (width as usize * bytes + 3) & !3;
    let rows = data.get(start..)?.get(..stride * height as usize)?;
    let mut pixels = Vec::with_capacity(count * 4);
    for y in 0..height as usize {
        let row = if h > 0 { height as usize - 1 - y } else { y };
        let line = &rows[row * stride..][..width as usize * bytes];
        for px in line.chunks_exact(bytes) {
            if compression == 0 {
                pixels.extend_from_slice(&px[..3]);
                pixels.push(255); // BI_RGB's high byte is reserved.
            } else {
                let value = u32::from_le_bytes(px.try_into().ok()?);
                let component = |mask: u32| {
                    let shift = mask.trailing_zeros();
                    let max = (mask >> shift) as u64;
                    ((((value & mask) >> shift) as u64 * 255 + max / 2) / max) as u8
                };
                pixels.extend(masks.map(component));
                pixels.push(if alpha == 0 { 255 } else { component(alpha) });
            }
        }
    }
    Some(Bitmap { width, height, pixels })
}

fn make_dib(bitmap: &Bitmap) -> Vec<u8> {
    let mut data = vec![0; 40];
    data[..4].copy_from_slice(&40u32.to_le_bytes());
    data[4..8].copy_from_slice(&bitmap.width.to_le_bytes());
    data[8..12].copy_from_slice(&bitmap.height.to_le_bytes());
    data[12..14].copy_from_slice(&1u16.to_le_bytes());
    data[14..16].copy_from_slice(&32u16.to_le_bytes());
    data[20..24].copy_from_slice(&(bitmap.pixels.len() as u32).to_le_bytes());
    data.reserve(bitmap.pixels.len());
    for row in bitmap.pixels.chunks_exact(bitmap.width as usize * 4).rev() {
        data.extend_from_slice(row);
    }
    data
}

fn decode(wic: &IWICImagingFactory, data: &[u8]) -> Option<Bitmap> {
    if data.len() > MAX_CLIPBOARD_IMAGE || !(data.starts_with(PNG) || data.starts_with(&[255,216,255])) {
        return None;
    }
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true).ok()?;
        let mut written = 0;
        stream.Write(data.as_ptr().cast(), data.len() as u32, Some(&mut written)).ok().ok()?;
        if written as usize != data.len() { return None; }
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let decoder = wic.CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnLoad).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).ok()?;
        let len = pixel_count(width, height)? * 4;
        let converter = wic.CreateFormatConverter().ok()?;
        converter.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone,
                             None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut pixels = vec![0; len];
        converter.CopyPixels(ptr::null(), width * 4, &mut pixels).ok()?;
        Some(Bitmap { width, height, pixels })
    }
}

fn encode_png(wic: &IWICImagingFactory, bitmap: &Bitmap) -> Option<Vec<u8>> {
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true).ok()?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, ptr::null()).ok()?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options).ok()?;
        let frame = frame?;
        frame.Initialize(options.as_ref()).ok()?;
        frame.SetSize(bitmap.width, bitmap.height).ok()?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format).ok()?;
        if format != GUID_WICPixelFormat32bppBGRA { return None; }
        frame.WritePixels(bitmap.height, bitmap.width * 4, &bitmap.pixels).ok()?;
        frame.Commit().ok()?;
        encoder.Commit().ok()?;
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).ok()?;
        let n = u32::try_from(stat.cbSize).ok()?;
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut data = vec![0; n as usize];
        let mut read = 0;
        stream.Read(data.as_mut_ptr().cast(), n, Some(&mut read)).ok().ok()?;
        (read == n && data.starts_with(PNG)).then_some(data)
    }
}

struct Clipboard(Option<HWND>);
impl Clipboard {
    unsafe fn open(write: bool) -> Option<Self> {
        // EmptyClipboard needs a real owner. Keep this message-only window on the calling desktop.
        let owner = if write {
            Some(CreateWindowExW(Default::default(), w!("STATIC"), w!(""), Default::default(),
                0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).ok()?)
        } else { None };
        for _ in 0..4 {
            if OpenClipboard(owner).is_ok() { return Some(Self(owner)); }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if let Some(hwnd) = owner { let _ = DestroyWindow(hwnd); }
        None
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
            if let Some(hwnd) = self.0 { let _ = DestroyWindow(hwnd); }
        }
    }
}

unsafe fn read_format<T>(format: u32, limit: usize, parse: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    if format == 0 { return None; }
    let mem = HGLOBAL(GetClipboardData(format).ok()?.0);
    let n = GlobalSize(mem);
    if n == 0 || n > limit { return None; }
    let p = GlobalLock(mem);
    if p.is_null() { return None; }
    let result = parse(std::slice::from_raw_parts(p.cast(), n));
    let _ = GlobalUnlock(mem);
    result
}

struct OwnedMem(HGLOBAL);
impl Drop for OwnedMem {
    fn drop(&mut self) { unsafe { let _ = GlobalFree(Some(self.0)); } }
}

pub(super) fn write_formats(formats: &[(u32, &[u8])]) {
    unsafe {
        let mut prepared = Vec::new();
        for &(format, bytes) in formats {
            if format == 0 { continue; }
            let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else { return };
            let owned = OwnedMem(mem);
            let p = GlobalLock(mem);
            if p.is_null() { return; }
            ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), bytes.len());
            let _ = GlobalUnlock(mem);
            prepared.push((format, owned));
        }
        let Some(_clipboard) = Clipboard::open(true) else { return };
        if prepared.is_empty() || EmptyClipboard().is_err() { return; }
        for (format, mem) in prepared {
            if SetClipboardData(format, Some(HANDLE(mem.0.0))).is_ok() {
                std::mem::forget(mem); // Clipboard owns this HGLOBAL now.
            }
        }
    }
}

pub fn read_clipboard_image() -> Option<Vec<u8>> {
    crate::service::sync_thread_to_input_desktop_throttled();
    let bitmap = unsafe {
        let _clipboard = Clipboard::open(false)?;
        let png = RegisterClipboardFormatW(w!("PNG"));
        if let Some(bytes) = read_format(png, MAX_CLIPBOARD_IMAGE, |b| b.starts_with(PNG).then(|| b.to_vec())) {
            return Some(bytes);
        }
        [17, 8].into_iter().find_map(|fmt| read_format(fmt, MAX_PIXELS * 4 + 4096, parse_dib))?
    };
    with_wic(|wic| encode_png(wic, &bitmap)).filter(|data| data.len() <= MAX_CLIPBOARD_IMAGE)
}

pub fn write_clipboard_image(data: &[u8]) {
    crate::service::sync_thread_to_input_desktop_throttled();
    let _ = with_wic(|wic| {
        let bitmap = decode(wic, data)?;
        let converted;
        let png: &[u8] = if data.starts_with(PNG) { data } else {
            converted = encode_png(wic, &bitmap)?;
            &converted
        };
        let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        write_formats(&[(8, &make_dib(&bitmap)), (format, png)]);
        Some(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Bitmap {
        Bitmap { width: 1, height: 2, pixels: vec![1,2,3,255, 4,5,6,255] }
    }

    #[test]
    fn dib_orientation_stride_and_bounds() {
        let mut dib = make_dib(&sample());
        assert_eq!(parse_dib(&dib), Some(sample()));
        assert!(parse_dib(&dib[..47]).is_none());
        dib[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        dib[14] = 24;
        dib[40..].copy_from_slice(&[1,2,3,0, 4,5,6,0]);
        assert_eq!(parse_dib(&dib), Some(sample()));
        dib[4..8].fill(255);
        assert!(parse_dib(&dib).is_none());
        assert!(parse_dib(&[]).is_none());
    }

    #[test]
    fn bitfields_and_v5() {
        for header in [40usize, 124] {
            let mut dib = make_dib(&sample());
            let pixels = dib.split_off(40);
            dib.resize(header.max(52), 0);
            dib[0] = header as u8;
            dib[16] = 3;
            dib[42] = 255;
            dib[45] = 255;
            dib[48] = 255;
            dib.extend(pixels);
            assert_eq!(parse_dib(&dib), Some(sample()));
            dib[48] = 0;
            assert!(parse_dib(&dib).is_none());
        }
    }

    #[test]
    fn wic_png_roundtrip() {
        let result = with_wic(|wic| decode(wic, &encode_png(wic, &sample())?));
        assert_eq!(result, Some(sample()));
    }
}
