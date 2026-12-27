//! Android Hardware Keystore TEE Secret Encryption Bridge (REDLINE #3).
//!
//! - Production Android builds MUST install `JniKeystoreCipher` at JNI startup
//!   (`NativeBridge.nativeInit`), delegating encryption/decryption to Kotlin
//!   `net.cnhifi.hiresdap.core.NativeBridge.keystoreEncrypt/Decrypt` (Android Keystore
//!   AES-256-GCM TEE producing `ks:v1:` envelopes).
//! - On `target_os = "android"`, if the Android Keystore cipher has not been installed,
//!   every encrypt/decrypt call **fails closed** (`Err(AppError::Crypto)`).
//! - Plaintext base64 envelopes (`plain:v1:`) are unconditionally rejected everywhere.
//! - Non-Android hosts and `#[cfg(test)]` use a deterministic keyed SHA-256 CTR + MAC
//!   `TestOnlyCipher` (`test:v1:`) only when no JNI cipher is registered.

use std::sync::{Arc, RwLock};

#[cfg(any(test, not(target_os = "android")))]
use base64::engine::general_purpose::STANDARD as BASE64;
#[cfg(any(test, not(target_os = "android")))]
use base64::Engine;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jchar, jsize};
use jni::{JNIEnv, JavaVM};
use once_cell::sync::Lazy;
use tracing::warn;

use crate::error::{AppError, AppResult};

/// Production Android Keystore TEE envelope prefix (`ks:v1:<iv_b64>:<ct_b64>`).
pub const KEYSTORE_PREFIX: &str = "ks:v1:";

/// Deterministic keyed XOR+SHA-256 envelope prefix (host/test only; NEVER used on Android prod).
pub const TEST_CIPHER_PREFIX: &str = "test:v1:";

/// Forbidden plaintext base64 envelope prefix (always rejected).
const FORBIDDEN_PLAIN_PREFIX: &str = "plain:v1:";

/// Fully qualified JVM internal name of the Kotlin JNI bridge class.
pub const NATIVE_BRIDGE_CLASS: &str = "net/cnhifi/hiresdap/core/NativeBridge";

/// Object-safe secret encryption abstraction for SQLite at-rest credentials.
pub trait SecretCipher: Send + Sync + 'static {
    fn encrypt(&self, plain: &str) -> AppResult<String>;
    fn decrypt(&self, enc: &str) -> AppResult<String>;
}

struct CipherRegistry {
    slot: RwLock<Option<Arc<dyn SecretCipher>>>,
}

impl CipherRegistry {
    fn new() -> Self {
        Self {
            slot: RwLock::new(None),
        }
    }

    fn set(&self, cipher: Arc<dyn SecretCipher>) {
        let mut guard = self
            .slot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(cipher);
    }

    fn clear(&self) {
        let mut guard = self
            .slot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }

    fn is_installed(&self) -> bool {
        let guard = self
            .slot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.is_some()
    }

    fn current(&self) -> Option<Arc<dyn SecretCipher>> {
        let guard = self
            .slot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    }

    fn encrypt_with_policy(&self, plain: &str, fail_closed_if_missing: bool) -> AppResult<String> {
        if let Some(cipher) = self.current() {
            let enc = cipher.encrypt(plain)?;
            if enc.starts_with(FORBIDDEN_PLAIN_PREFIX) {
                return Err(AppError::Crypto(
                    "Refusing forbidden plaintext secret envelope".to_string(),
                ));
            }
            return Ok(enc);
        }

        if fail_closed_if_missing {
            return Err(AppError::Crypto(
                "SecretCipher is not initialized (fail-closed)".to_string(),
            ));
        }

        #[cfg(any(test, not(target_os = "android")))]
        {
            TestOnlyCipher::default().encrypt(plain)
        }

        #[cfg(all(target_os = "android", not(test)))]
        {
            Err(AppError::Crypto(
                "SecretCipher is not initialized (fail-closed)".to_string(),
            ))
        }
    }

    fn decrypt_with_policy(&self, enc: &str, fail_closed_if_missing: bool) -> AppResult<String> {
        if enc.starts_with(FORBIDDEN_PLAIN_PREFIX) {
            return Err(AppError::Crypto(
                "Plaintext secret envelopes (plain:v1:) are forbidden".to_string(),
            ));
        }

        if let Some(cipher) = self.current() {
            return match cipher.decrypt(enc) {
                Ok(plain) => Ok(plain),
                Err(AppError::Crypto(ref detail))
                    if enc.starts_with(KEYSTORE_PREFIX)
                        && is_recoverable_keystore_unseal_error(detail) =>
                {
                    warn!(
                        "Android Keystore TEE key invalidated or AEAD tag mismatch; degrading unsealed secret to empty for clean re-login: {detail}"
                    );
                    Ok(String::new())
                }
                Err(err) => Err(err),
            };
        }

        if fail_closed_if_missing {
            return Err(AppError::Crypto(
                "SecretCipher is not initialized (fail-closed)".to_string(),
            ));
        }

        #[cfg(any(test, not(target_os = "android")))]
        {
            TestOnlyCipher::default().decrypt(enc)
        }

        #[cfg(all(target_os = "android", not(test)))]
        {
            Err(AppError::Crypto(
                "SecretCipher is not initialized (fail-closed)".to_string(),
            ))
        }
    }
}

static GLOBAL_CIPHER: Lazy<CipherRegistry> = Lazy::new(CipherRegistry::new);

/// Process-wide secret cipher registry installed by JNI during `NativeBridge.nativeInit`.
#[derive(Debug, Default, Clone, Copy)]
pub struct GlobalSecretCipher;

impl GlobalSecretCipher {
    /// Register an active [`SecretCipher`] implementation (e.g. [`JniKeystoreCipher`]).
    pub fn set(cipher: Arc<dyn SecretCipher>) {
        GLOBAL_CIPHER.set(cipher);
    }

    /// Construct and install [`JniKeystoreCipher`] from an active JNI environment.
    ///
    /// Must be invoked from an app-ClassLoader thread (such as `NativeBridge.nativeInit`)
    /// so `find_class("net/cnhifi/hiresdap/core/NativeBridge")` caches a `GlobalRef`
    /// usable from any background Tokio worker thread.
    pub fn install_jni(env: &mut JNIEnv<'_>) -> AppResult<()> {
        let cipher = JniKeystoreCipher::new(env)?;
        Self::set(Arc::new(cipher));
        Ok(())
    }

    /// Remove the currently installed global cipher (primarily for tests or shutdown).
    pub fn clear() {
        GLOBAL_CIPHER.clear();
    }

    /// Returns `true` if a global cipher (such as Android Keystore JNI) has been installed.
    pub fn is_installed() -> bool {
        GLOBAL_CIPHER.is_installed()
    }

    /// Encrypt plaintext through the installed cipher.
    ///
    /// Fails closed on `target_os = "android"` if no Android Keystore cipher is installed.
    pub fn encrypt(plain: &str) -> AppResult<String> {
        GLOBAL_CIPHER.encrypt_with_policy(plain, cfg!(target_os = "android"))
    }

    /// Decrypt ciphertext through the installed cipher.
    ///
    /// Always rejects `plain:v1:` envelopes and fails closed on Android if uninitialized.
    pub fn decrypt(enc: &str) -> AppResult<String> {
        GLOBAL_CIPHER.decrypt_with_policy(enc, cfg!(target_os = "android"))
    }
}

impl SecretCipher for GlobalSecretCipher {
    fn encrypt(&self, plain: &str) -> AppResult<String> {
        GlobalSecretCipher::encrypt(plain)
    }

    fn decrypt(&self, enc: &str) -> AppResult<String> {
        GlobalSecretCipher::decrypt(enc)
    }
}

/// Encrypt a credential string using the active [`GlobalSecretCipher`].
pub fn encrypt_secret(plain: &str) -> AppResult<String> {
    GlobalSecretCipher::encrypt(plain)
}

/// Decrypt a credential string using the active [`GlobalSecretCipher`].
pub fn decrypt_secret(enc: &str) -> AppResult<String> {
    GlobalSecretCipher::decrypt(enc)
}

/// Desktop-parity alias for [`encrypt_secret`].
pub fn encrypt_string(plain: &str) -> AppResult<String> {
    encrypt_secret(plain)
}

/// Desktop-parity alias for [`decrypt_secret`].
pub fn decrypt_string(enc: &str) -> AppResult<String> {
    decrypt_secret(enc)
}

// ============================================================================
// UTF-16 <-> UTF-8 JNI String Bridge (Zero Modified-UTF-8 / Surrogate Corruption)
// ============================================================================

/// Encode a Rust UTF-8 `&str` into exact UTF-16 code units (`jchar`), encoding
/// supplementary-plane characters (`U+10000..=U+10FFFF`, e.g. rare CJK Extension B-G hanzi
/// `U+20000..`) as proper UTF-16 surrogate pairs and preserving embedded `\0` without truncation.
pub fn encode_utf8_to_jni_utf16(text: &str) -> Vec<jchar> {
    text.encode_utf16().collect()
}

/// Decode a UTF-16 `jchar` slice from JNI into a valid Rust UTF-8 `String`:
/// - Reconstructs all valid supplementary-plane surrogate pairs (`U+10000..=U+10FFFF`).
/// - Isolates any lone/unpaired surrogate as `U+FFFD` without corrupting neighboring characters.
/// - Optionally strips raw `U+0000` NUL code units (`strip_nul == true` for command/path/JSON
///   inputs; `strip_nul == false` for exact secret payloads).
pub fn decode_jni_utf16_lossy(units: &[jchar], strip_nul: bool) -> String {
    let mut out = String::with_capacity(units.len());
    for decoded in char::decode_utf16(units.iter().copied()) {
        let ch = decoded.unwrap_or(char::REPLACEMENT_CHARACTER);
        if strip_nul && ch == '\0' {
            continue;
        }
        out.push(ch);
    }
    out
}

/// Read a Java `JString` via JNI UTF-16 `GetStringLength` + `GetStringRegion` with ZERO
/// `find_class`/`get_object_class` local reference allocations and ZERO Modified-UTF-8 hazards.
pub fn read_jstring_utf16_lossy(
    env: &mut JNIEnv<'_>,
    s: &JString<'_>,
    strip_nul: bool,
) -> jni::errors::Result<String> {
    if s.is_null() {
        return Ok(String::new());
    }
    let raw_env = env.get_raw();
    if raw_env.is_null() {
        return Err(jni::errors::Error::NullPtr("JNIEnv raw pointer is null"));
    }
    let iface_ptr = unsafe { *raw_env };
    if iface_ptr.is_null() {
        return Err(jni::errors::Error::NullPtr(
            "JNINativeInterface pointer is null",
        ));
    }
    let vtable = unsafe { &*iface_ptr };
    let get_len = vtable
        .GetStringLength
        .ok_or(jni::errors::Error::NullPtr("JNI GetStringLength missing"))?;
    let get_region = vtable
        .GetStringRegion
        .ok_or(jni::errors::Error::NullPtr("JNI GetStringRegion missing"))?;

    let utf16_len: jsize = unsafe { get_len(raw_env, s.as_raw()) };
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return Err(jni::errors::Error::JavaException);
    }
    if utf16_len <= 0 {
        return Ok(String::new());
    }

    let len_usize = utf16_len as usize;
    if len_usize <= 256 {
        let mut stack_buf = [0u16; 256];
        unsafe {
            get_region(raw_env, s.as_raw(), 0, utf16_len, stack_buf.as_mut_ptr());
        }
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Err(jni::errors::Error::JavaException);
        }
        Ok(decode_jni_utf16_lossy(&stack_buf[..len_usize], strip_nul))
    } else {
        let mut heap_buf = vec![0u16; len_usize];
        unsafe {
            get_region(raw_env, s.as_raw(), 0, utf16_len, heap_buf.as_mut_ptr());
        }
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Err(jni::errors::Error::JavaException);
        }
        Ok(decode_jni_utf16_lossy(&heap_buf, strip_nul))
    }
}

/// Construct a Java `JString` directly from UTF-16 code units via JNI `NewString(unicode, len)`,
/// avoiding Android ART `CheckJNI` Modified-UTF-8 aborts on 4-byte supplementary codepoints
/// (`U+10000..=U+10FFFF`) and C-string truncation on embedded NULs (`\0`).
pub fn new_jstring_utf16<'local>(
    env: &mut JNIEnv<'local>,
    text: &str,
) -> jni::errors::Result<JString<'local>> {
    let raw_env = env.get_raw();
    if raw_env.is_null() {
        return Err(jni::errors::Error::NullPtr("JNIEnv raw pointer is null"));
    }
    let iface_ptr = unsafe { *raw_env };
    if iface_ptr.is_null() {
        return Err(jni::errors::Error::NullPtr(
            "JNINativeInterface pointer is null",
        ));
    }
    let new_str_fn = unsafe { (*iface_ptr).NewString }
        .ok_or(jni::errors::Error::NullPtr("JNI NewString missing"))?;

    let units = encode_utf8_to_jni_utf16(text);
    let len: jsize = jsize::try_from(units.len())
        .map_err(|_| jni::errors::Error::JniCall(jni::errors::JniError::InvalidArguments))?;
    let ptr = if units.is_empty() {
        // Non-null aligned pointer for empty string `NewString(env, ptr, 0)`
        (&0u16) as *const jchar
    } else {
        units.as_ptr()
    };

    let raw_jstr = unsafe { new_str_fn(raw_env, ptr, len) };
    if env.exception_check().unwrap_or(false) || raw_jstr.is_null() {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        return Err(jni::errors::Error::JavaException);
    }
    Ok(unsafe { JString::from_raw(raw_jstr) })
}

/// Return `true` when an Android Keystore decryption failure represents a recoverable TEE key
/// invalidation (`KeyPermanentlyInvalidatedException`, `UnrecoverableKeyException`, missing key)
/// or AEAD authentication tag mismatch (`AEADBadTagException`, `BadPaddingException`) after key
/// rotation / backup restore — which must degrade to an empty credential triggering re-login
/// rather than crashing startup.
pub fn is_recoverable_keystore_unseal_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("keypermanentlyinvalidatedexception")
        || lower.contains("unrecoverablekeyexception")
        || lower.contains("unrecoverableentryexception")
        || lower.contains("aeadbadtagexception")
        || lower.contains("badpaddingexception")
        || lower.contains("invalidkeyexception")
        || (lower.contains("master key") && lower.contains("not found"))
}

// ============================================================================
// JNI Android Keystore TEE Cipher (`ks:v1:`)
// ============================================================================

/// Production [`SecretCipher`] calling Kotlin `NativeBridge.keystoreEncrypt/Decrypt`
/// backed by Android Hardware Keystore TEE (`AES/GCM/NoPadding`, `ks:v1:` envelopes).
pub struct JniKeystoreCipher {
    vm: JavaVM,
    bridge_class: GlobalRef,
}

impl JniKeystoreCipher {
    /// Capture the `JavaVM` handle and a `GlobalRef` to `net.cnhifi.hiresdap.core.NativeBridge`.
    pub fn new(env: &mut JNIEnv<'_>) -> AppResult<Self> {
        let vm = env
            .get_java_vm()
            .map_err(|e| AppError::Crypto(format!("JNI get_java_vm failed: {e}")))?;
        let bridge_cls = env.find_class(NATIVE_BRIDGE_CLASS).map_err(|e| {
            AppError::Crypto(format!("JNI find_class({NATIVE_BRIDGE_CLASS}) failed: {e}"))
        })?;
        let bridge_class_res = env.new_global_ref(&bridge_cls);
        let _ = env.delete_local_ref(bridge_cls);
        let bridge_class = bridge_class_res.map_err(|e| {
            AppError::Crypto(format!("JNI new_global_ref(NativeBridge) failed: {e}"))
        })?;
        Ok(Self { vm, bridge_class })
    }

    /// Construct directly from an already-captured `JavaVM` and `NativeBridge` `GlobalRef`.
    pub fn from_parts(vm: JavaVM, bridge_class: GlobalRef) -> Self {
        Self { vm, bridge_class }
    }

    fn call_static_string_method(&self, method_name: &str, arg: &str) -> AppResult<String> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|e| AppError::Crypto(format!("JNI attach_current_thread failed: {e}")))?;

        env.with_local_frame(16, |env| -> jni::errors::Result<AppResult<String>> {
            let cls_obj = match env.new_local_ref(self.bridge_class.as_obj()) {
                Ok(o) => o,
                Err(e) => {
                    return Ok(Err(AppError::Crypto(format!(
                        "JNI new_local_ref failed: {e}"
                    ))))
                }
            };
            let cls = JClass::from(cls_obj);

            let j_input = match new_jstring_utf16(env, arg) {
                Ok(s) => s,
                Err(e) => {
                    return Ok(Err(AppError::Crypto(format!("JNI NewString failed: {e}"))))
                }
            };
            let j_input_obj: JObject<'_> = j_input.into();

            let call_result = env.call_static_method(
                cls,
                method_name,
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&j_input_obj)],
            );

            if env.exception_check().unwrap_or(false) {
                let exc_detail = env
                    .exception_occurred()
                    .ok()
                    .and_then(|throwable| {
                        let _ = env.exception_clear();
                        let msg = env
                            .call_method(throwable, "toString", "()Ljava/lang/String;", &[])
                            .ok()
                            .and_then(|v| v.l().ok())
                            .filter(|o| !o.is_null())
                            .and_then(|o| {
                                let js = JString::from(o);
                                read_jstring_utf16_lossy(env, &js, true).ok()
                            });
                        if env.exception_check().unwrap_or(false) {
                            let _ = env.exception_clear();
                        }
                        msg
                    })
                    .unwrap_or_else(|| {
                        let _ = env.exception_clear();
                        "unknown Java exception".to_string()
                    });
                return Ok(Err(AppError::Crypto(format!(
                    "JNI method NativeBridge.{method_name} failed: {exc_detail}"
                ))));
            }

            let value = match call_result {
                Ok(v) => v,
                Err(e) => {
                    return Ok(Err(AppError::Crypto(format!(
                        "JNI call_static_method NativeBridge.{method_name} failed: {e}"
                    ))))
                }
            };

            let ret_obj = match value.l() {
                Ok(o) => o,
                Err(e) => {
                    return Ok(Err(AppError::Crypto(format!(
                        "JNI NativeBridge.{method_name} returned unexpected type: {e}"
                    ))))
                }
            };
            if ret_obj.is_null() {
                return Ok(Err(AppError::Crypto(format!(
                    "JNI NativeBridge.{method_name} returned null"
                ))));
            }

            let ret_jstr = JString::from(ret_obj);
            let out: String = match read_jstring_utf16_lossy(env, &ret_jstr, false) {
                Ok(s) => s,
                Err(e) => {
                    return Ok(Err(AppError::Crypto(format!(
                        "JNI GetStringRegion failed: {e}"
                    ))))
                }
            };
            Ok(Ok(out))
        })
        .map_err(|e| AppError::Crypto(format!("JNI local frame error: {e}")))?
    }
}

impl SecretCipher for JniKeystoreCipher {
    fn encrypt(&self, plain: &str) -> AppResult<String> {
        let enc = self.call_static_string_method("keystoreEncrypt", plain)?;
        if !enc.starts_with(KEYSTORE_PREFIX) {
            return Err(AppError::Crypto(
                "Hardware cipher encrypt returned invalid envelope prefix (expected ks:v1:)"
                    .to_string(),
            ));
        }
        Ok(enc)
    }

    fn decrypt(&self, enc: &str) -> AppResult<String> {
        if !enc.starts_with(KEYSTORE_PREFIX) {
            return Err(AppError::Crypto(
                "Invalid hardware ciphertext prefix (expected ks:v1:)".to_string(),
            ));
        }
        match self.call_static_string_method("keystoreDecrypt", enc) {
            Ok(plain) => Ok(plain),
            Err(AppError::Crypto(ref detail)) if is_recoverable_keystore_unseal_error(detail) => {
                warn!(
                    "JniKeystoreCipher recoverable TEE unseal failure; returning empty secret for clean re-login: {detail}"
                );
                Ok(String::new())
            }
            Err(err) => Err(err),
        }
    }
}

// ============================================================================
// Host / Test-Only Deterministic Keyed XOR + SHA-256 MAC Cipher (`test:v1:`)
// ============================================================================

/// Deterministic keyed SHA-256 stream cipher + MAC tag (`test:v1:`), compiled ONLY
/// for `#[cfg(test)]` or non-Android host development builds when JNI is not attached.
#[cfg(any(test, not(target_os = "android")))]
#[derive(Debug, Clone)]
pub struct TestOnlyCipher {
    key: [u8; 32],
}

#[cfg(any(test, not(target_os = "android")))]
impl Default for TestOnlyCipher {
    fn default() -> Self {
        Self::from_passphrase(b"HiResDesk-AndroidDAP-HostTestOnlyCipher-v1")
    }
}

#[cfg(any(test, not(target_os = "android")))]
impl TestOnlyCipher {
    pub fn from_passphrase(passphrase: &[u8]) -> Self {
        let key = sha256_chunks(&[b"hires-dap:test-key:v1:", passphrase]);
        Self { key }
    }

    fn xor_keystream(&self, nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut counter: u32 = 0;
        let mut offset = 0usize;
        while offset < data.len() {
            let ctr_bytes = counter.to_be_bytes();
            let block = sha256_chunks(&[b"hires-dap:stream:v1:", &self.key, nonce, &ctr_bytes]);
            let take = (data.len() - offset).min(block.len());
            for i in 0..take {
                out.push(data[offset + i] ^ block[i]);
            }
            offset += take;
            counter = counter.wrapping_add(1);
        }
        out
    }

    fn compute_tag(&self, nonce: &[u8; 16], ciphertext: &[u8]) -> [u8; 16] {
        let digest = sha256_chunks(&[b"hires-dap:mac:v1:", &self.key, nonce, ciphertext]);
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&digest[..16]);
        tag
    }
}

#[cfg(any(test, not(target_os = "android")))]
impl SecretCipher for TestOnlyCipher {
    fn encrypt(&self, plain: &str) -> AppResult<String> {
        let plain_bytes = plain.as_bytes();
        let nonce_full = sha256_chunks(&[b"hires-dap:nonce:v1:", &self.key, plain_bytes]);
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&nonce_full[..16]);

        let ciphertext = self.xor_keystream(&nonce, plain_bytes);
        let tag = self.compute_tag(&nonce, &ciphertext);

        let mut payload = Vec::with_capacity(32 + ciphertext.len());
        payload.extend_from_slice(&nonce);
        payload.extend_from_slice(&tag);
        payload.extend_from_slice(&ciphertext);

        Ok(format!("{TEST_CIPHER_PREFIX}{}", BASE64.encode(&payload)))
    }

    fn decrypt(&self, enc: &str) -> AppResult<String> {
        if enc.starts_with(FORBIDDEN_PLAIN_PREFIX) {
            return Err(AppError::Crypto(
                "Plaintext secret envelopes (plain:v1:) are forbidden".to_string(),
            ));
        }
        let b64 = enc.strip_prefix(TEST_CIPHER_PREFIX).ok_or_else(|| {
            AppError::Crypto("Invalid ciphertext prefix for TestOnlyCipher".to_string())
        })?;
        let raw = BASE64
            .decode(b64)
            .map_err(|e| AppError::Crypto(format!("Base64 decode failed: {e}")))?;
        if raw.len() < 32 {
            return Err(AppError::Crypto(
                "Ciphertext envelope is truncated".to_string(),
            ));
        }

        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&raw[..16]);
        let stored_tag = &raw[16..32];
        let ciphertext = &raw[32..];

        let expected_tag = self.compute_tag(&nonce, ciphertext);
        let mut diff = 0u8;
        for (a, b) in stored_tag.iter().zip(expected_tag.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(AppError::Crypto(
                "Ciphertext authentication tag mismatch".to_string(),
            ));
        }

        let plain_bytes = self.xor_keystream(&nonce, ciphertext);
        String::from_utf8(plain_bytes)
            .map_err(|e| AppError::Crypto(format!("Decrypted bytes are not valid UTF-8: {e}")))
    }
}

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-256 (Zero Extra Crate Dependencies)
// ============================================================================

#[cfg(any(test, not(target_os = "android")))]
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[cfg(any(test, not(target_os = "android")))]
fn sha256_chunks(chunks: &[&[u8]]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;
    let mut total_len = 0u64;

    let compress = |st: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *st;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        st[0] = st[0].wrapping_add(a);
        st[1] = st[1].wrapping_add(b);
        st[2] = st[2].wrapping_add(c);
        st[3] = st[3].wrapping_add(d);
        st[4] = st[4].wrapping_add(e);
        st[5] = st[5].wrapping_add(f);
        st[6] = st[6].wrapping_add(g);
        st[7] = st[7].wrapping_add(h);
    };

    for &chunk in chunks {
        let mut data = chunk;
        total_len = total_len.wrapping_add(data.len() as u64);
        if buf_len > 0 {
            let need = 64 - buf_len;
            if data.len() < need {
                buf[buf_len..buf_len + data.len()].copy_from_slice(data);
                buf_len += data.len();
                continue;
            }
            buf[buf_len..64].copy_from_slice(&data[..need]);
            compress(&mut state, &buf);
            buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            compress(&mut state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            buf[..data.len()].copy_from_slice(data);
            buf_len = data.len();
        }
    }

    let bit_len = total_len.wrapping_mul(8);
    buf[buf_len] = 0x80;
    buf_len += 1;
    if buf_len > 56 {
        buf[buf_len..64].fill(0);
        compress(&mut state, &buf);
        buf_len = 0;
    }
    buf[buf_len..56].fill(0);
    buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut state, &buf);

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockKeystoreCipher;

    impl SecretCipher for MockKeystoreCipher {
        fn encrypt(&self, plain: &str) -> AppResult<String> {
            let inner = TestOnlyCipher::from_passphrase(b"mock-tee-key").encrypt(plain)?;
            let body = inner.strip_prefix(TEST_CIPHER_PREFIX).unwrap();
            Ok(format!("{KEYSTORE_PREFIX}{body}"))
        }

        fn decrypt(&self, enc: &str) -> AppResult<String> {
            let body = enc
                .strip_prefix(KEYSTORE_PREFIX)
                .ok_or_else(|| AppError::Crypto("expected ks:v1:".into()))?;
            TestOnlyCipher::from_passphrase(b"mock-tee-key")
                .decrypt(&format!("{TEST_CIPHER_PREFIX}{body}"))
        }
    }

    #[test]
    fn test_only_cipher_round_trip_determinism_and_tamper_rejection() {
        let cipher = TestOnlyCipher::default();
        let secret = "BDUSS=xyz123; 密码=发烧母带!@#$%^&*()";
        let enc1 = cipher.encrypt(secret).expect("encrypt 1");
        let enc2 = cipher.encrypt(secret).expect("encrypt 2");
        assert_eq!(enc1, enc2, "TestOnlyCipher must be deterministic");
        assert!(enc1.starts_with(TEST_CIPHER_PREFIX));
        assert!(!enc1.contains("BDUSS"));
        assert!(!enc1.contains("发烧母带"));

        assert_eq!(cipher.decrypt(&enc1).unwrap(), secret);
        assert_eq!(cipher.decrypt(&cipher.encrypt("").unwrap()).unwrap(), "");

        // Reject tampered ciphertext and plain:v1:
        let tampered = format!("{}AAAA", &enc1[..enc1.len().saturating_sub(4)]);
        assert!(cipher.decrypt(&tampered).is_err());
        assert!(cipher.decrypt("plain:v1:YWJj").is_err());
        assert!(cipher.decrypt("not-an-envelope").is_err());
    }

    #[test]
    fn registry_uses_installed_keystore_and_enforces_android_fail_closed() {
        let reg = CipherRegistry::new();
        assert!(!reg.is_installed());

        // Android production policy: fail closed when no Keystore cipher is attached
        assert!(reg.encrypt_with_policy("secret", true).is_err());
        assert!(reg.decrypt_with_policy("ks:v1:abc", true).is_err());

        // Installing Keystore cipher enables ks:v1: round-trip even under fail-closed policy
        reg.set(Arc::new(MockKeystoreCipher));
        assert!(reg.is_installed());
        let enc = reg.encrypt_with_policy("refresh-token-123", true).unwrap();
        assert!(enc.starts_with(KEYSTORE_PREFIX));
        assert_eq!(
            reg.decrypt_with_policy(&enc, true).unwrap(),
            "refresh-token-123"
        );
        assert!(reg.decrypt_with_policy("plain:v1:c2VjcmV0", true).is_err());

        reg.clear();
        assert!(!reg.is_installed());
        assert!(reg.encrypt_with_policy("secret", true).is_err());

        // Process-wide helper round-trip on non-Android host rejects plain:v1:
        let host_enc = encrypt_secret("host-only-test").unwrap();
        assert!(host_enc.starts_with(TEST_CIPHER_PREFIX));
        assert_eq!(decrypt_secret(&host_enc).unwrap(), "host-only-test");
        assert!(decrypt_secret("plain:v1:c2VjcmV0").is_err());
    }

    #[test]
    fn sha256_matches_known_fips_test_vector() {
        let digest = sha256_chunks(&[b"abc"]);
        assert_eq!(
            hex::encode(digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    struct InvalidatedKeystoreMock(&'static str);

    impl SecretCipher for InvalidatedKeystoreMock {
        fn encrypt(&self, plain: &str) -> AppResult<String> {
            MockKeystoreCipher.encrypt(plain)
        }

        fn decrypt(&self, _enc: &str) -> AppResult<String> {
            Err(AppError::Crypto(self.0.to_string()))
        }
    }

    #[test]
    fn recoverable_keystore_invalidation_and_aead_tag_failure_degrade_to_empty_secret() {
        let reg = CipherRegistry::new();

        for exc in [
            "android.security.keystore.KeyPermanentlyInvalidatedException: Key permanently invalidated",
            "javax.crypto.AEADBadTagException: Signature/MAC verification failed",
            "java.security.UnrecoverableKeyException: Failed to obtain information about key",
            "AndroidKeyStore master key 'hiresdap_master_aes256_v1' not found",
        ] {
            reg.set(Arc::new(InvalidatedKeystoreMock(exc)));
            let unsealed = reg
                .decrypt_with_policy("ks:v1:BBBBBBBBBBBBBBBB:CCCCCCCCCCCCCCCCCCCCCCCC", true)
                .expect("must degrade gracefully instead of crashing startup");
            assert_eq!(unsealed, "");
            // Forbidden plain:v1: must STILL fail closed
            assert!(reg.decrypt_with_policy("plain:v1:c2VjcmV0", true).is_err());
        }
    }
}
