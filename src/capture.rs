use std::{
    mem::size_of,
    thread,
    time::{Duration, Instant},
};

use image::{GrayImage, RgbaImage, imageops};
use serde::Deserialize;
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        Graphics::{
            Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::{DataExchange::*, Memory::*},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, w},
};

type Result<T> = std::result::Result<T, String>;

pub fn hide_before_capture(hwnd: HWND) -> Result<()> {
    // Run on the window's UI thread so hiding finishes before the capture worker starts.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            let disable = windows::core::BOOL(1);
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&disable as *const windows::core::BOOL).cast(),
                size_of::<windows::core::BOOL>() as u32,
            )
            .map_err(|_| "Pencere geçişi kapatılamadı.")?;
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        if IsWindowVisible(hwnd).as_bool() {
            return Err("Pencere gizlenemedi.".into());
        }
    }
    Ok(())
}

pub fn flush_desktop() -> Result<()> {
    unsafe { DwmFlush() }.map_err(|_| "Ekran görüntüsü hazırlanamadı.".into())
}

pub fn wait_for_release() -> Result<()> {
    let started = Instant::now();
    while [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0 as i32) < 0 })
    {
        if started.elapsed() > Duration::from_secs(1) {
            return Err("Kısayol tuşlarını bırakıp tekrar dene.".into());
        }
        thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

struct Clipboard;
impl Clipboard {
    fn open(owner: HWND) -> Result<Self> {
        for _ in 0..12 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Ok(Self);
            }
            thread::sleep(Duration::from_millis(12));
        }
        Err("Windows panosuna erişilemedi. Tekrar dene.".into())
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

const UNICODE: u32 = 13;
enum SavedFormat {
    Buffer(u32, HGLOBAL),
    Bitmap(HBITMAP),
}
impl Drop for SavedFormat {
    fn drop(&mut self) {
        unsafe {
            match *self {
                Self::Buffer(_, ptr) if !ptr.is_invalid() => {
                    let _ = GlobalFree(Some(ptr));
                }
                Self::Bitmap(ptr) if !ptr.is_invalid() => {
                    let _ = DeleteObject(HGDIOBJ(ptr.0));
                }
                _ => {}
            }
        }
    }
}

impl SavedFormat {
    fn snapshot() -> Result<Vec<Self>> {
        let formats = [
            1,
            7,
            UNICODE,
            8,
            15,
            16,
            17,
            unsafe { RegisterClipboardFormatW(w!("HTML Format")) },
            unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) },
            unsafe { RegisterClipboardFormatW(w!("PNG")) },
        ];
        let mut saved = Vec::new();
        for id in formats.into_iter().chain([2]).filter(|id| *id != 0) {
            unsafe {
                if IsClipboardFormatAvailable(id).is_err() {
                    continue;
                }
                let handle = GetClipboardData(id).map_err(|_| "Pano içeriği yedeklenemedi.")?;
                if id == 2 {
                    let copy = CopyImage(handle, IMAGE_BITMAP, 0, 0, LR_CREATEDIBSECTION)
                        .map_err(|_| "Pano görüntüsü yedeklenemedi.")?;
                    saved.push(Self::Bitmap(HBITMAP(copy.0)));
                    continue;
                }
                let src = HGLOBAL(handle.0);
                let size = GlobalSize(src);
                if size == 0 || size > 128 * 1024 * 1024 {
                    return Err("Pano içeriği yedeklenemedi.".into());
                }
                let dest =
                    GlobalAlloc(GMEM_MOVEABLE, size).map_err(|_| "Pano içeriği yedeklenemedi.")?;
                let guard = Self::Buffer(id, dest);
                let from = GlobalLock(src);
                let to = GlobalLock(dest);
                if !from.is_null() && !to.is_null() {
                    std::ptr::copy_nonoverlapping(from.cast::<u8>(), to.cast(), size);
                }
                if !from.is_null() {
                    let _ = GlobalUnlock(src);
                }
                if !to.is_null() {
                    let _ = GlobalUnlock(dest);
                }
                if from.is_null() || to.is_null() {
                    return Err("Pano içeriği yedeklenemedi.".into());
                }
                saved.push(guard);
            }
        }
        if saved.is_empty() && unsafe { CountClipboardFormats() } > 0 {
            return Err("Panodaki biçim korunamadı. OCR ile deneyebilirsin.".into());
        }
        Ok(saved)
    }

    fn restore(&mut self) -> Result<()> {
        unsafe {
            let (id, handle) = match *self {
                Self::Buffer(id, ptr) => (id, HANDLE(ptr.0)),
                Self::Bitmap(ptr) => (2, HANDLE(ptr.0)),
            };
            SetClipboardData(id, Some(handle))
                .map_err(|_| "Önceki pano içeriğinin bir bölümü geri yüklenemedi.")?;
            match self {
                Self::Buffer(_, ptr) => *ptr = HGLOBAL::default(),
                Self::Bitmap(ptr) => *ptr = HBITMAP::default(),
            }
        }
        Ok(())
    }
}

pub fn copy_selection(owner: HWND) -> Result<Option<String>> {
    wait_for_release()?;
    let foreground = unsafe { GetForegroundWindow() };
    let (mut saved, before) = {
        let _clipboard = Clipboard::open(owner)?;
        (SavedFormat::snapshot()?, unsafe {
            GetClipboardSequenceNumber()
        })
    };
    if unsafe { GetForegroundWindow() } != foreground
        || unsafe { GetClipboardSequenceNumber() } != before
    {
        return Err("Etkin pencere veya pano değişti. Tekrar dene.".into());
    }
    let keyboard = |key: VIRTUAL_KEY, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let keys = [
        keyboard(VK_CONTROL, Default::default()),
        keyboard(VK_C, Default::default()),
        keyboard(VK_C, KEYEVENTF_KEYUP),
        keyboard(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
    if sent != 4 {
        if sent > 0 {
            unsafe {
                SendInput(&keys[2..], size_of::<INPUT>() as i32);
            }
        }
        return Ok(None);
    }
    let start = Instant::now();
    while unsafe { GetClipboardSequenceNumber() } == before {
        if start.elapsed() >= Duration::from_millis(500) {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(12));
    }
    let after = unsafe { GetClipboardSequenceNumber() };
    let _clipboard = Clipboard::open(owner)?;
    if unsafe { GetClipboardSequenceNumber() } != after {
        return Err("Pano başka bir uygulama tarafından değiştirildi. Tekrar dene.".into());
    }
    if let Ok(clipboard_owner) = unsafe { GetClipboardOwner() } {
        let (mut source_pid, mut clipboard_pid) = (0, 0);
        unsafe {
            GetWindowThreadProcessId(foreground, Some(&mut source_pid));
            GetWindowThreadProcessId(clipboard_owner, Some(&mut clipboard_pid));
        }
        if source_pid != 0 && clipboard_pid != 0 && source_pid != clipboard_pid {
            return Err(
                "Kopyalama sırasında panoyu başka bir uygulama değiştirdi. Tekrar dene.".into(),
            );
        }
    }
    let text = unsafe {
        GetClipboardData(UNICODE).ok().and_then(|h| {
            let h = HGLOBAL(h.0);
            let size = GlobalSize(h) / 2;
            let data = GlobalLock(h).cast::<u16>();
            if data.is_null() {
                return None;
            }
            let slice = std::slice::from_raw_parts(data, size.min(1024));
            let length = slice.iter().position(|&c| c == 0);
            let result = length.and_then(|n| String::from_utf16(&slice[..n]).ok());
            let _ = GlobalUnlock(h);
            result
        })
    };
    unsafe { EmptyClipboard() }.map_err(|_| "Önceki pano içeriği geri yüklenemedi.")?;
    let mut failed = false;
    for format in &mut saved {
        failed |= format.restore().is_err();
    }
    if failed {
        return Err("Önceki pano içeriğinin bir bölümü geri yüklenemedi.".into());
    }
    Ok(text.filter(|text| !text.trim().is_empty()))
}

pub fn screenshot(x: i32, y: i32, width: u32, height: u32) -> Result<RgbaImage> {
    let length = width
        .checked_mul(height)
        .filter(|n| *n > 0 && *n <= 36_000_000)
        .ok_or("Ekran görüntüsü boyutu desteklenmiyor.")? as usize
        * 4;
    let error = "Ekran görüntüsü alınamadı.";
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(error.into());
        }
        let memory = CreateCompatibleDC(Some(screen));
        let result = (|| {
            if memory.is_invalid() {
                return Err(error.into());
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut data = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut data, None, 0)
                .map_err(|_| error)?;
            let object = HGDIOBJ(bitmap.0);
            let old = SelectObject(memory, object);
            let result = if old.is_invalid() || data.is_null() {
                Err(error.to_owned())
            } else {
                BitBlt(
                    memory,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    Some(screen),
                    x,
                    y,
                    SRCCOPY | CAPTUREBLT,
                )
                .map_err(|_| error.to_owned())
                .map(|_| {
                    let mut rgba = std::slice::from_raw_parts(data.cast::<u8>(), length).to_owned();
                    for pixel in rgba.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                        pixel[3] = 255;
                    }
                    RgbaImage::from_raw(width, height, rgba).unwrap()
                })
            };
            if !old.is_invalid() {
                SelectObject(memory, old);
            }
            let _ = DeleteObject(object);
            result
        })();
        if !memory.is_invalid() {
            let _ = DeleteDC(memory);
        }
        ReleaseDC(None, screen);
        result
    }
}

#[derive(Deserialize)]
pub struct Region {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}
impl Region {
    pub fn crop(self, image: &RgbaImage) -> Result<GrayImage> {
        let w = image.width() as f64;
        let h = image.height() as f64;
        let x = (self.left.clamp(0., 1.) * w).floor() as u32;
        let y = (self.top.clamp(0., 1.) * h).floor() as u32;
        let width = ((self.right.clamp(0., 1.) * w).ceil() as u32).saturating_sub(x);
        let height = ((self.bottom.clamp(0., 1.) * h).ceil() as u32).saturating_sub(y);
        if width < 6 || height < 6 {
            return Err("Okunacak metnin çevresini sürükleyerek seç.".into());
        }
        let crop = imageops::crop_imm(image, x, y, width, height).to_image();
        Ok(image::DynamicImage::ImageRgba8(crop).into_luma8())
    }
}

pub fn recognize(image: &GrayImage) -> Result<String> {
    let engine = OcrEngine::AvailableRecognizerLanguages()
        .ok()
        .into_iter()
        .flatten()
        .find(|language| {
            language
                .LanguageTag()
                .ok()
                .is_some_and(|s| s.to_string().split('-').next() == Some("en"))
        })
        .and_then(|language: Language| OcrEngine::TryCreateFromLanguage(&language).ok())
        .ok_or("Windows Ayarları’ndan İngilizce dil paketinin OCR özelliğini yükle.")?;
    let error = "Windows OCR bu alanı okuyamadı.";
    let limit = OcrEngine::MaxImageDimension().map_err(|_| error)? as f64 - 16.;
    let desired = if image.height() < 90 {
        2.0_f64
    } else {
        1.0_f64
    };
    let scale = desired.min(limit / image.width().max(image.height()) as f64);
    let w = ((image.width() as f64 * scale).round() as u32).max(1);
    let h = ((image.height() as f64 * scale).round() as u32).max(1);
    let resized = if (w, h) == image.dimensions() {
        image.clone()
    } else {
        imageops::resize(image, w, h, imageops::FilterType::Triangle)
    };
    let mut padded = GrayImage::from_pixel(w + 16, h + 16, *image.get_pixel(0, 0));
    imageops::replace(&mut padded, &resized, 8, 8);
    let stream = InMemoryRandomAccessStream::new().map_err(|_| error)?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|_| error)?;
    writer.WriteBytes(padded.as_raw()).map_err(|_| error)?;
    let buffer = writer.DetachBuffer().map_err(|_| error)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Gray8,
        padded.width() as i32,
        padded.height() as i32,
    )
    .map_err(|_| error)?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|_| error)?
        .join()
        .map_err(|_| error)?;
    let text: HSTRING = result.Text().map_err(|_| error)?;
    if text.is_empty() {
        return Err("Metin okunamadı. Daha net ve dar bir alan seç.".into());
    }
    Ok(text.to_string())
}
