use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::probe::{FileMetadata, FileProbe, ProbeError};

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFileProbe;

impl FileProbe for SystemFileProbe {
    fn metadata(&self, path: &Path) -> Result<FileMetadata, ProbeError> {
        match fs::metadata(path) {
            Ok(metadata) => {
                let is_file = metadata.is_file();
                let is_dir = metadata.is_dir();
                Ok(FileMetadata {
                    exists: true,
                    is_file,
                    is_dir,
                    size: if is_file { metadata.len() } else { 0 },
                    modified_ms: metadata.modified().ok().and_then(system_time_ms),
                    content_hash: None,
                })
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(FileMetadata::missing()),
            Err(error) => Err(ProbeError::new(error.to_string())),
        }
    }

    fn file_version(&self, path: &Path) -> Result<Option<String>, ProbeError> {
        #[cfg(windows)]
        {
            Ok(windows_version::file_version(path))
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Ok(None)
        }
    }
}

fn system_time_ms(time: std::time::SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).ok(),
        Err(error) => {
            let millis = i64::try_from(error.duration().as_millis()).ok()?;
            Some(-millis)
        }
    }
}

#[cfg(windows)]
mod windows_version {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };

    pub(super) fn file_version(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
        if size == 0 {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        let loaded = unsafe {
            GetFileVersionInfoW(wide.as_ptr(), 0, size, buffer.as_mut_ptr().cast::<c_void>())
        };
        if loaded == 0 {
            return None;
        }
        let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
        let mut data: *mut c_void = std::ptr::null_mut();
        let mut length = 0u32;
        let queried = unsafe {
            VerQueryValueW(
                buffer.as_ptr().cast::<c_void>(),
                root.as_ptr(),
                &mut data,
                &mut length,
            )
        };
        if queried == 0 || data.is_null() || length < 16 {
            return None;
        }
        let bytes = data.cast::<u8>();
        let signature = unsafe { std::ptr::read_unaligned(bytes.cast::<u32>()) };
        if signature != 0xFEEF04BD {
            return None;
        }
        let ms = unsafe { std::ptr::read_unaligned(bytes.add(8).cast::<u32>()) };
        let ls = unsafe { std::ptr::read_unaligned(bytes.add(12).cast::<u32>()) };
        let version = super::format_pe_version(ms, ls);
        if version.split('.').all(|part| part == "0") {
            None
        } else {
            Some(version)
        }
    }
}

pub(crate) fn format_pe_version(ms: u32, ls: u32) -> String {
    let major = (ms >> 16) & 0xffff;
    let minor = ms & 0xffff;
    let build = (ls >> 16) & 0xffff;
    let revision = ls & 0xffff;
    format!("{major}.{minor}.{build}.{revision}")
}

#[cfg(test)]
mod tests {
    use super::format_pe_version;

    #[test]
    fn formats_windows_fixed_file_version_halves() {
        let ms = (7u32 << 16) | 4u32;
        let ls = (6u32 << 16) | 100u32;
        assert_eq!(format_pe_version(ms, ls), "7.4.6.100");
    }
}
