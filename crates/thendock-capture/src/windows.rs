//! Windows GDI screen source.
//!
//! This backend compiles and owns every GDI handle through RAII types. It is
//! intentionally not exercised by automated tests: real displays, mixed-DPI
//! layouts, protected content and occlusion remain environment-dependent.

use std::ffi::c_void;
use std::mem::size_of;

use thendock_core::{CoreError, CoreResult, DisplayInfo, WindowBounds};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDCW, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDIBits, GetMonitorInfoW, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::frame::RawFrame;
use crate::traits::{DisplaySession, ScreenSource};

const MONITORINFOF_PRIMARY: u32 = 1;

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsScreenSource;

impl WindowsScreenSource {
    pub fn new() -> Self {
        Self
    }
}

impl ScreenSource for WindowsScreenSource {
    fn enumerate_displays(&self) -> CoreResult<Vec<DisplayInfo>> {
        enumerate_displays()
    }

    fn open_display(&self, display_id: &str) -> CoreResult<Box<dyn DisplaySession>> {
        let display = enumerate_displays()?
            .into_iter()
            .find(|display| display.id == display_id)
            .ok_or_else(|| CoreError::NotFound(format!("display {display_id}")))?;
        let bounds = display
            .bounds
            .ok_or_else(|| CoreError::Unavailable(format!("display {display_id} has no bounds")))?;
        let width = i32::try_from(bounds.width)
            .map_err(|_| CoreError::Unavailable("display width exceeds GDI range".into()))?;
        let height = i32::try_from(bounds.height)
            .map_err(|_| CoreError::Unavailable("display height exceeds GDI range".into()))?;
        if width <= 0 || height <= 0 {
            return Err(CoreError::Unavailable(
                "display dimensions must be greater than zero".into(),
            ));
        }

        let mut device_name: Vec<u16> = display.id.encode_utf16().collect();
        device_name.push(0);
        let screen_dc = unsafe {
            CreateDCW(
                w!("DISPLAY"),
                PCWSTR(device_name.as_ptr()),
                PCWSTR::null(),
                None,
            )
        };
        if screen_dc.is_invalid() {
            return Err(CoreError::Unavailable(format!(
                "could not open GDI device context for {display_id}"
            )));
        }
        Ok(Box::new(WindowsDisplaySession {
            dc: OwnedDc(screen_dc),
            width: bounds.width,
            height: bounds.height,
        }))
    }
}

fn enumerate_displays() -> CoreResult<Vec<DisplayInfo>> {
    let mut displays = Vec::<DisplayInfo>::new();
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM((&mut displays as *mut Vec<DisplayInfo>) as isize),
        )
    };
    if !ok.as_bool() {
        return Err(CoreError::Unavailable("EnumDisplayMonitors failed".into()));
    }
    if displays.is_empty() {
        return Err(CoreError::Unavailable(
            "Windows reported no display monitors".into(),
        ));
    }
    Ok(displays)
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _hdc: HDC,
    rect: *mut RECT,
    lparam: LPARAM,
) -> windows::core::BOOL {
    let displays = &mut *(lparam.0 as *mut Vec<DisplayInfo>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(
        monitor,
        &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
    )
    .as_bool()
    {
        return true.into();
    }
    let end = info
        .szDevice
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(info.szDevice.len());
    let id = String::from_utf16_lossy(&info.szDevice[..end]);
    let bounds = if rect.is_null() {
        bounds_from_rect(info.monitorInfo.rcMonitor)
    } else {
        bounds_from_rect(*rect)
    };
    displays.push(DisplayInfo {
        id,
        bounds: Some(bounds),
        scale_factor: monitor_scale_factor(monitor),
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    true.into()
}

fn scale_factor_from_dpi(dpi_x: u32) -> Option<f64> {
    (dpi_x > 0).then(|| f64::from(dpi_x) / 96.0)
}

unsafe fn monitor_scale_factor(monitor: HMONITOR) -> Option<f64> {
    let mut dpi_x = 0_u32;
    let mut dpi_y = 0_u32;
    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).ok()?;
    scale_factor_from_dpi(dpi_x)
}

fn bounds_from_rect(rect: RECT) -> WindowBounds {
    let width = i64::from(rect.right) - i64::from(rect.left);
    let height = i64::from(rect.bottom) - i64::from(rect.top);
    WindowBounds {
        x: rect.left,
        y: rect.top,
        width: width.max(0) as u32,
        height: height.max(0) as u32,
    }
}

struct OwnedDc(HDC);

impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

struct WindowsDisplaySession {
    dc: OwnedDc,
    width: u32,
    height: u32,
}

// The HDC is owned exclusively and only used through `&mut self`; handles are
// process-wide GDI objects, so moving the session to another worker is sound.
unsafe impl Send for WindowsDisplaySession {}

impl DisplaySession for WindowsDisplaySession {
    fn capture(&mut self) -> CoreResult<RawFrame> {
        capture_dc(self.dc.0, self.width, self.height)
    }
}

fn capture_dc(screen_dc: HDC, width: u32, height: u32) -> CoreResult<RawFrame> {
    let width_i32 = i32::try_from(width)
        .map_err(|_| CoreError::Unavailable("display width exceeds GDI range".into()))?;
    let height_i32 = i32::try_from(height)
        .map_err(|_| CoreError::Unavailable("display height exceeds GDI range".into()))?;
    let memory_dc = OwnedDc(unsafe { CreateCompatibleDC(Some(screen_dc)) });
    if memory_dc.0.is_invalid() {
        return Err(CoreError::Unavailable("CreateCompatibleDC failed".into()));
    }
    let bitmap = OwnedBitmap(unsafe { CreateCompatibleBitmap(screen_dc, width_i32, height_i32) });
    if bitmap.0 .0.is_null() {
        return Err(CoreError::Unavailable(
            "CreateCompatibleBitmap failed".into(),
        ));
    }
    let previous = unsafe { SelectObject(memory_dc.0, HGDIOBJ(bitmap.0 .0)) };
    if previous.0.is_null() {
        return Err(CoreError::Unavailable("SelectObject failed".into()));
    }

    let bitblt = unsafe {
        BitBlt(
            memory_dc.0,
            0,
            0,
            width_i32,
            height_i32,
            Some(screen_dc),
            0,
            0,
            SRCCOPY,
        )
    };
    unsafe {
        SelectObject(memory_dc.0, previous);
    }
    bitblt.map_err(|error| CoreError::Unavailable(format!("BitBlt failed: {error}")))?;
    read_bitmap(memory_dc.0, bitmap.0, width, height, width_i32, height_i32)
}

fn read_bitmap(
    memory_dc: HDC,
    bitmap: HBITMAP,
    width: u32,
    height: u32,
    width_i32: i32,
    height_i32: i32,
) -> CoreResult<RawFrame> {
    let pixels = width as usize;
    let byte_len = pixels
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| CoreError::Unavailable("display buffer size overflow".into()))?;
    let mut bgra = vec![0_u8; byte_len];
    let mut bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_i32,
            biHeight: -height_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let lines = unsafe {
        GetDIBits(
            memory_dc,
            bitmap,
            0,
            height,
            Some(bgra.as_mut_ptr().cast::<c_void>()),
            &mut bitmap_info,
            DIB_RGB_COLORS,
        )
    };
    if lines != height_i32 {
        return Err(CoreError::Unavailable(format!(
            "GetDIBits returned {lines} of {height_i32} lines"
        )));
    }
    convert_bgra_to_rgba(&mut bgra);
    RawFrame::new(width, height, bgra)
}

fn convert_bgra_to_rgba(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let blue = pixel[0];
        let green = pixel[1];
        let red = pixel[2];
        pixel[0] = red;
        pixel[1] = green;
        pixel[2] = blue;
        pixel[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use super::{convert_bgra_to_rgba, scale_factor_from_dpi};

    #[test]
    fn bgra_pixels_convert_to_opaque_rgba() {
        let mut pixels = [10, 20, 30, 0, 40, 50, 60, 7];
        convert_bgra_to_rgba(&mut pixels);
        assert_eq!(pixels, [30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn scale_factor_maps_standard_windows_dpi_values() {
        assert_eq!(scale_factor_from_dpi(0), None);
        assert_eq!(scale_factor_from_dpi(96), Some(1.0));
        assert_eq!(scale_factor_from_dpi(120), Some(1.25));
        assert_eq!(scale_factor_from_dpi(144), Some(1.5));
        assert_eq!(scale_factor_from_dpi(168), Some(1.75));
        assert_eq!(scale_factor_from_dpi(192), Some(2.0));
    }

    /// Manual metadata-only hardware check: enables PMv2 and verifies every
    /// active monitor's captured frame dimensions match its physical bounds.
    /// Does not persist or print any pixel data.
    #[test]
    #[ignore = "requires live Windows desktop monitors"]
    fn live_displays_report_dpi_and_capture_matching_dimensions() {
        use crate::traits::ScreenSource;
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };

        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let source = super::WindowsScreenSource::new();
        let displays = source.enumerate_displays().expect("enumerate displays");
        assert!(!displays.is_empty());
        for display in &displays {
            let bounds = display.bounds.expect("display bounds");
            let scale = display.scale_factor.expect("display scale factor");
            assert!(scale.is_finite() && scale > 0.0);
            let mut session = source.open_display(&display.id).expect("open display");
            let frame = session.capture().expect("capture display dimensions");
            assert_eq!(
                frame.width, bounds.width,
                "width mismatch on {}",
                display.id
            );
            assert_eq!(
                frame.height, bounds.height,
                "height mismatch on {}",
                display.id
            );
            println!(
                "{} bounds=({},{} {}x{}) scale={scale:.2} primary={} frame={}x{}",
                display.id,
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                display.primary,
                frame.width,
                frame.height
            );
        }
    }
}
