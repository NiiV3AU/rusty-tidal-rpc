use std::slice;

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    },
    core::PCWSTR,
};

/// Output buffer that the Data Protection API allocates with `LocalAlloc`.
struct SystemBlob(CRYPT_INTEGER_BLOB);

impl SystemBlob {
    fn empty() -> Self {
        Self(CRYPT_INTEGER_BLOB::default())
    }

    fn to_vec(&self) -> Vec<u8> {
        if self.0.pbData.is_null() {
            return Vec::new();
        }
        // SAFETY: The API reported `cbData` initialized bytes at `pbData`.
        unsafe { slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }.to_vec()
    }
}

impl Drop for SystemBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: `pbData` was allocated by the API with `LocalAlloc` and is freed once.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.pbData.cast())));
            }
        }
    }
}

fn input_blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())?,
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Encrypts `data` so that only the current Windows user can read it.
pub(crate) fn protect(data: &[u8]) -> Result<Vec<u8>> {
    let input = input_blob(data)?;
    let mut output = SystemBlob::empty();
    // SAFETY: `input` borrows `data` for the call and is only read; `output` is owned here.
    unsafe {
        CryptProtectData(
            &raw const input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output.0,
        )
    }
    .context("CryptProtectData failed")?;
    Ok(output.to_vec())
}

pub(crate) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    let input = input_blob(data)?;
    let mut output = SystemBlob::empty();
    // SAFETY: `input` borrows `data` for the call and is only read; `output` is owned here.
    unsafe {
        CryptUnprotectData(
            &raw const input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output.0,
        )
    }
    .context("CryptUnprotectData failed")?;
    Ok(output.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_data_is_unreadable_and_round_trips() {
        let encrypted = protect(b"client-secret").expect("protect");
        assert!(
            !encrypted
                .windows(b"client-secret".len())
                .any(|window| window == b"client-secret")
        );
        assert_eq!(unprotect(&encrypted).expect("unprotect"), b"client-secret");
    }

    #[test]
    fn damaged_data_is_rejected() {
        let mut encrypted = protect(b"client-secret").expect("protect");
        if let Some(last) = encrypted.last_mut() {
            *last ^= 0xFF;
        }
        assert!(unprotect(&encrypted).is_err());
        assert!(unprotect(b"not encrypted").is_err());
    }
}
