use crate::error::{AppError, AppResult};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

const DPAPI_PREFIX: &str = "dpapi:v1:";
const ENTROPY_BYTES: &[u8] = b"HiResDesk-DPAPI-v1-UserScope";

#[cfg(windows)]
pub fn encrypt_string(plaintext: &str) -> AppResult<String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input_bytes = plaintext.as_bytes().to_vec();
    let mut empty_sentinel = [0u8; 1];
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input_bytes.len() as u32,
        pbData: if input_bytes.is_empty() {
            empty_sentinel.as_mut_ptr()
        } else {
            input_bytes.as_mut_ptr()
        },
    };

    let mut entropy = ENTROPY_BYTES.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };

    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            null(),
            &entropy_blob,
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 {
        return Err(AppError::Crypto(format!(
            "CryptProtectData failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    let encrypted = unsafe {
        let slice = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize)
        };
        let copy = slice.to_vec();
        if !out_blob.pbData.is_null() {
            LocalFree(out_blob.pbData as _);
        }
        copy
    };

    Ok(format!("{}{}", DPAPI_PREFIX, BASE64.encode(encrypted)))
}

#[cfg(windows)]
pub fn decrypt_string(ciphertext: &str) -> AppResult<String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let b64 = ciphertext.strip_prefix(DPAPI_PREFIX).ok_or_else(|| {
        AppError::Crypto("Invalid DPAPI ciphertext prefix".to_string())
    })?;

    let mut encrypted = BASE64
        .decode(b64)
        .map_err(|e| AppError::Crypto(format!("Base64 decode failed: {e}")))?;

    let mut empty_sentinel = [0u8; 1];
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: encrypted.len() as u32,
        pbData: if encrypted.is_empty() {
            empty_sentinel.as_mut_ptr()
        } else {
            encrypted.as_mut_ptr()
        },
    };

    let mut entropy = ENTROPY_BYTES.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };

    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            null_mut(),
            &entropy_blob,
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 {
        return Err(AppError::Crypto(format!(
            "CryptUnprotectData failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    let decrypted = unsafe {
        let slice = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize)
        };
        let copy = slice.to_vec();
        if !out_blob.pbData.is_null() {
            LocalFree(out_blob.pbData as _);
        }
        copy
    };

    String::from_utf8(decrypted)
        .map_err(|e| AppError::Crypto(format!("Decrypted bytes are not valid UTF-8: {e}")))
}

#[cfg(not(windows))]
pub fn encrypt_string(plaintext: &str) -> AppResult<String> {
    Ok(format!("plain:v1:{}", BASE64.encode(plaintext.as_bytes())))
}

#[cfg(not(windows))]
pub fn decrypt_string(ciphertext: &str) -> AppResult<String> {
    let b64 = ciphertext
        .strip_prefix("plain:v1:")
        .ok_or_else(|| AppError::Crypto("Invalid ciphertext prefix".to_string()))?;
    let bytes = BASE64
        .decode(b64)
        .map_err(|e| AppError::Crypto(format!("Base64 decode failed: {e}")))?;
    String::from_utf8(bytes)
        .map_err(|e| AppError::Crypto(format!("Invalid UTF-8: {e}")))
}

/// Gracefully attempt to decrypt a DPAPI secret (e.g. from a cross-machine migrated SQLite DB
/// or corrupted ciphertext blob). Logs a warning and returns `None` instead of failing app
/// bootstrap or panicking when `CryptUnprotectData` / prefix / Base64 validation fails.
pub fn decrypt_string_or_none(ciphertext: &str, secret_label: &str) -> Option<String> {
    match decrypt_string(ciphertext) {
        Ok(plain) => Some(plain),
        Err(err) => {
            tracing::warn!(
                "DPAPI secret '{}' could not be decrypted (cross-machine migrated DB or corrupt blob): {}; degrading gracefully",
                secret_label,
                err
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_unicode_and_empty() {
        let secret = "PHPSESSID=abc123; 密码=测试!@#$%^&*()_+-=";
        let enc = encrypt_string(secret).expect("encrypt should succeed");
        assert!(enc.starts_with(DPAPI_PREFIX));
        assert!(!enc.contains("PHPSESSID"));
        assert!(!enc.contains("测试"));

        let dec = decrypt_string(&enc).expect("decrypt should succeed");
        assert_eq!(dec, secret);
        assert_eq!(
            decrypt_string_or_none(&enc, "test_secret").as_deref(),
            Some(secret)
        );

        let empty_enc = encrypt_string("").expect("encrypt empty should succeed");
        assert_eq!(decrypt_string(&empty_enc).unwrap(), "");
    }

    #[test]
    fn dpapi_rejects_tampered_ciphertext_and_graceful_fallback_returns_none() {
        let enc = encrypt_string("top-secret-token").unwrap();
        let tampered = format!("{}AAAA", &enc[..enc.len().saturating_sub(4)]);
        assert!(decrypt_string(&tampered).is_err());
        assert!(decrypt_string("not-dpapi-data").is_err());

        // Cross-machine migrated / corrupt blobs must degrade cleanly to None without panicking
        assert_eq!(decrypt_string_or_none(&tampered, "baidu_refresh_token"), None);
        assert_eq!(decrypt_string_or_none("not-dpapi-data", "site_cookies"), None);
        assert_eq!(decrypt_string_or_none("dpapi:v1:!!!invalid-b64!!!", "corrupt_b64"), None);
        assert_eq!(decrypt_string_or_none("dpapi:v1:", "empty_dpapi_blob"), None);
    }
}
