use std::ffi::c_void;
use std::ptr;
use std::slice;

use thendock_core::{CoreError, CoreResult};
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use crate::crypto::{KeyProtector, SecretBytes};

const DEFAULT_ENTROPY: &[u8] = b"ThenDock.Privacy.DPAPI.v1";

#[derive(Clone)]
pub struct DpapiKeyProtector {
    entropy: Vec<u8>,
}

impl Default for DpapiKeyProtector {
    fn default() -> Self {
        Self::new()
    }
}

impl DpapiKeyProtector {
    pub fn new() -> Self {
        Self {
            entropy: DEFAULT_ENTROPY.to_vec(),
        }
    }

    pub fn with_entropy(entropy: Vec<u8>) -> Self {
        Self { entropy }
    }
}

fn input_blob(bytes: &[u8]) -> CoreResult<CRYPT_INTEGER_BLOB> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| CoreError::InvalidInput("dpapi_input_too_large".into()))?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: length,
        pbData: bytes.as_ptr() as *mut u8,
    })
}

unsafe fn copy_and_free(output: CRYPT_INTEGER_BLOB, clear: bool) -> Vec<u8> {
    if output.pbData.is_null() {
        return Vec::new();
    }
    let length = output.cbData as usize;
    let copied = if length == 0 {
        Vec::new()
    } else {
        slice::from_raw_parts(output.pbData, length).to_vec()
    };
    if clear {
        ptr::write_bytes(output.pbData, 0, length);
    }
    LocalFree(output.pbData as HLOCAL);
    copied
}

impl KeyProtector for DpapiKeyProtector {
    fn protect(&self, key_material: &[u8]) -> CoreResult<Vec<u8>> {
        let input = input_blob(key_material)?;
        let entropy = input_blob(&self.entropy)?;
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let succeeded = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                &entropy,
                ptr::null_mut::<c_void>(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if succeeded == 0 {
            return Err(CoreError::Unavailable(format!(
                "dpapi_protect_failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(unsafe { copy_and_free(output, false) })
    }

    fn unprotect(&self, protected: &[u8]) -> CoreResult<SecretBytes> {
        let input = input_blob(protected)?;
        let entropy = input_blob(&self.entropy)?;
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let succeeded = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &entropy,
                ptr::null_mut::<c_void>(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if succeeded == 0 {
            return Err(CoreError::PermissionDenied("dpapi_unprotect_failed".into()));
        }
        Ok(SecretBytes::new(unsafe { copy_and_free(output, true) }))
    }
}
