//! Android JNI Bridge for `net.cnhifi.hiresdap.core.NativeBridge` (`libhires_core.so`).
//!
//! Safety guarantees:
//! - Every `extern "system"` JNI entrypoint is wrapped in `std::panic::catch_unwind` so a Rust
//!   panic can NEVER unwind across FFI and crash the Android ART/JVM.
//! - `nativeInit` caches `JavaVM` + a `GlobalRef` to `net/cnhifi/hiresdap/core/NativeBridge`
//!   on the app ClassLoader thread, installs [`crate::crypto_keystore::JniKeystoreCipher`]
//!   (Android Keystore TEE `ks:v1:`), registers [`JniEventSink`], creates the global [`AppCore`],
//!   and restores the previous playback session.
//! - `nativePullAudioBytes` reads directly into the caller's `DirectByteBuffer` pointer via
//!   `get_direct_buffer_address` / `get_direct_buffer_capacity` with ZERO heap allocations on
//!   the `-19` urgent audio thread.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use jni::objects::{GlobalRef, JByteBuffer, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use tracing::{error, info, warn};

use crate::crypto_keystore::{
    new_jstring_utf16, read_jstring_utf16_lossy, GlobalSecretCipher, NATIVE_BRIDGE_CLASS,
};
use crate::error::{AppError, AppResult};
use crate::models::EventSink;
use crate::AppCore;

static GLOBAL_CORE: Lazy<RwLock<Option<Arc<AppCore>>>> = Lazy::new(|| RwLock::new(None));

/// Event sink bridging Rust `EventSink::emit_json` back to Kotlin
/// `net.cnhifi.hiresdap.core.NativeBridge.onNativeEvent(String, String)`.
pub struct JniEventSink {
    vm: JavaVM,
    bridge_class: GlobalRef,
}

impl JniEventSink {
    pub fn new(env: &mut JNIEnv<'_>) -> AppResult<Self> {
        let vm = env
            .get_java_vm()
            .map_err(|e| AppError::Internal(format!("JNI get_java_vm failed: {e}")))?;
        let cls = env.find_class(NATIVE_BRIDGE_CLASS).map_err(|e| {
            AppError::Internal(format!("JNI find_class({NATIVE_BRIDGE_CLASS}) failed: {e}"))
        })?;
        let bridge_class_res = env.new_global_ref(&cls);
        let _ = env.delete_local_ref(cls);
        let bridge_class = bridge_class_res.map_err(|e| {
            AppError::Internal(format!("JNI new_global_ref failed: {e}"))
        })?;
        Ok(Self { vm, bridge_class })
    }
}

impl EventSink for JniEventSink {
    fn emit_json(&self, topic: &str, payload_json: &str) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let Ok(mut env) = self.vm.attach_current_thread() else {
                return;
            };

            let _ = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
                let cls_obj = env.new_local_ref(self.bridge_class.as_obj())?;
                let cls = JClass::from(cls_obj);
                let j_topic = new_jstring_utf16(env, topic)?;
                let j_payload = new_jstring_utf16(env, payload_json)?;
                let j_topic_obj: JObject<'_> = j_topic.into();
                let j_payload_obj: JObject<'_> = j_payload.into();

                let call_res = env.call_static_method(
                    cls,
                    "onNativeEvent",
                    "(Ljava/lang/String;Ljava/lang/String;)V",
                    &[JValue::Object(&j_topic_obj), JValue::Object(&j_payload_obj)],
                );

                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                if let Err(err) = call_res {
                    warn!("JNI onNativeEvent('{topic}') call failed: {err}");
                }
                Ok(())
            });
        }));
    }
}

/// Format a successful JNI JSON envelope (`{"ok":true,"data":...}`).
pub fn format_ok_envelope(data: Value) -> String {
    json!({
        "ok": true,
        "data": data,
    })
    .to_string()
}

/// Format a failure JNI JSON envelope compatible with both flat (`code`/`message`) and nested
/// (`error.code`/`error.message`) Kotlin parsers (`DapJson.unwrapEnvelope` & `UsbDacHostController`).
pub fn format_err_envelope(code: &str, message: &str) -> String {
    json!({
        "ok": false,
        "code": code,
        "message": message,
        "error": {
            "code": code,
            "message": message,
        }
    })
    .to_string()
}

/// Format an `AppResult<Value>` into the canonical JNI response JSON string.
pub fn format_result_envelope(res: AppResult<Value>) -> String {
    match res {
        Ok(data) => format_ok_envelope(data),
        Err(err) => format_err_envelope(err.code(), &err.to_string()),
    }
}

fn get_global_core() -> Option<Arc<AppCore>> {
    GLOBAL_CORE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

const FALLBACK_JNI_ERR_JSON: &str = "{\"ok\":false,\"code\":\"JNI_STRING_ERROR\",\"message\":\"JNI UTF-16 string allocation failed\",\"error\":{\"code\":\"JNI_STRING_ERROR\",\"message\":\"JNI UTF-16 string allocation failed\"}}";

fn read_jstring_lossy(env: &mut JNIEnv<'_>, s: &JString<'_>) -> AppResult<String> {
    // Decode via UTF-16 `GetStringLength` + `GetStringRegion` (preserving supplementary-plane
    // CJK Extension B-G hanzi U+20000.. and isolating lone surrogates without allocating extra
    // local references) and strip raw NUL (`\0`) padding bytes (common in USB DAC string
    // descriptors and broken tags; valid JSON escapes `\u0000` are 6 ASCII chars and untouched).
    read_jstring_utf16_lossy(env, s, true)
        .map_err(|e| AppError::InvalidInput(format!("读取 JNI 字符串失败: {e}")))
}

fn make_jstring(env: &mut JNIEnv<'_>, text: &str) -> jstring {
    match new_jstring_utf16(env, text) {
        Ok(js) => js.into_raw(),
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            match new_jstring_utf16(env, FALLBACK_JNI_ERR_JSON) {
                Ok(fallback) => fallback.into_raw(),
                Err(_) => {
                    if env.exception_check().unwrap_or(false) {
                        let _ = env.exception_clear();
                    }
                    std::ptr::null_mut()
                }
            }
        }
    }
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "Rust native panic".to_string()
    }
}

/// `NativeBridge.nativeInit(filesDir: String, cacheDir: String, nativeLibDir: String): Boolean`
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    files_dir: JString<'local>,
    cache_dir: JString<'local>,
    native_lib_dir: JString<'local>,
) -> jboolean {
    let result = catch_unwind(AssertUnwindSafe(|| -> AppResult<bool> {
        if get_global_core().is_some() {
            // Idempotent re-init: ensure Keystore TEE cipher is installed and return true.
            if !GlobalSecretCipher::is_installed() {
                GlobalSecretCipher::install_jni(&mut env)?;
            }
            return Ok(true);
        }

        let files_str = read_jstring_lossy(&mut env, &files_dir)?;
        let cache_str = read_jstring_lossy(&mut env, &cache_dir)?;
        let native_lib_str = read_jstring_lossy(&mut env, &native_lib_dir)?;

        if files_str.trim().is_empty() || cache_str.trim().is_empty() {
            return Err(AppError::InvalidInput(
                "nativeInit 需要非空的 filesDir 和 cacheDir".to_string(),
            ));
        }

        // 1. Install Android Hardware Keystore TEE cipher (`ks:v1:`) before opening DB / services.
        GlobalSecretCipher::install_jni(&mut env)?;

        // 2. Cache JavaVM + GlobalRef to NativeBridge for reverse-JNI event delivery.
        let event_sink: Arc<dyn EventSink> = Arc::new(JniEventSink::new(&mut env)?);

        // 3. Construct global AppCore.
        let native_lib_opt = if native_lib_str.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(native_lib_str.trim()))
        };
        let core = Arc::new(AppCore::new(
            PathBuf::from(files_str.trim()),
            PathBuf::from(cache_str.trim()),
            native_lib_opt,
            event_sink,
        )?);

        // 4. Fast (< 5ms) deferred cold-start session restoration: batch-loads SQLite queue IDs
        //    without synchronous MicroSD stat() syscalls or upfront decoder prefill I/O,
        //    isolated with catch_unwind so a corrupt session can never abort nativeInit.
        match catch_unwind(AssertUnwindSafe(|| core.audio.restore_session())) {
            Ok(Ok(Some(restored))) => {
                info!(
                    "Deferred playback session restored ({} tracks, index={}, pos={:.1}s)",
                    restored.queue_total, restored.queue_index, restored.position_secs
                );
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                warn!("Playback session restore skipped: {err}");
            }
            Err(panic) => {
                warn!(
                    "Playback session restore panicked (continuing boot cleanly): {}",
                    panic_payload_message(panic)
                );
            }
        }

        {
            let mut slot = GLOBAL_CORE
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(core);
        }

        info!("HiResDesk Rust Core initialized via JNI");
        Ok(true)
    }));

    catch_unwind(AssertUnwindSafe(|| match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            error!("nativeInit failed: {err}");
            JNI_FALSE
        }
        Err(panic) => {
            error!("nativeInit panicked: {}", panic_payload_message(panic));
            JNI_FALSE
        }
    }))
    .unwrap_or(JNI_FALSE)
}

/// `NativeBridge.nativeInvoke(cmd: String, argsJson: String): String`
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeInvoke<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    cmd: JString<'local>,
    args_json: JString<'local>,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| -> jstring {
        let response_json = match catch_unwind(AssertUnwindSafe(|| {
            let Some(core) = get_global_core() else {
                return format_err_envelope(
                    "NOT_INITIALIZED",
                    "Rust core 尚未初始化，请先调用 nativeInit",
                );
            };

            let cmd_str = match read_jstring_lossy(&mut env, &cmd) {
                Ok(s) => s,
                Err(err) => return format_err_envelope(err.code(), &err.to_string()),
            };
            let args_str = match read_jstring_lossy(&mut env, &args_json) {
                Ok(s) => s,
                Err(err) => return format_err_envelope(err.code(), &err.to_string()),
            };

            format_result_envelope(core.dispatch_command(&cmd_str, &args_str))
        })) {
            Ok(s) => s,
            Err(panic) => {
                let msg = panic_payload_message(panic);
                error!("nativeInvoke panicked: {msg}");
                format_err_envelope("NATIVE_PANIC", &msg)
            }
        };

        make_jstring(&mut env, &response_json)
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// `NativeBridge.nativePullAudioBytes(directBuffer: ByteBuffer, maxBytes: Int): Int`
///
/// Zero-copy, zero-heap-allocation hot path called from Android's `-19` urgent audio thread.
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativePullAudioBytes<'local>(
    env: JNIEnv<'local>,
    _this: JObject<'local>,
    direct_buffer: JByteBuffer<'local>,
    max_bytes: jint,
) -> jint {
    match catch_unwind(AssertUnwindSafe(|| -> jint {
        if max_bytes <= 0 || direct_buffer.is_null() {
            return 0;
        }
        let Some(core) = get_global_core() else {
            return 0;
        };
        let Ok(ptr) = env.get_direct_buffer_address(&direct_buffer) else {
            return 0;
        };
        let Ok(capacity) = env.get_direct_buffer_capacity(&direct_buffer) else {
            return 0;
        };
        if ptr.is_null() || capacity == 0 {
            return 0;
        }
        let len = (max_bytes as usize).min(capacity);
        if len == 0 {
            return 0;
        }
        // SAFETY: `direct_buffer` is a valid JNI DirectByteBuffer whose memory remains pinned
        // for the entire duration of this synchronous JNI call; `len <= capacity`.
        let out_slice = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        core.audio.pull_audio_bytes(out_slice) as jint
    })) {
        Ok(n) => n,
        Err(panic) => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                error!(
                    "nativePullAudioBytes panicked: {}",
                    panic_payload_message(panic)
                );
            }));
            0
        }
    }
}

/// `NativeBridge.nativeOnTrimMemory(level: Int)`
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeOnTrimMemory<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
    level: jint,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(core) = get_global_core() {
            let _ = core.on_trim_memory(level);
        }
    }));
}

/// `NativeBridge.nativeUpdateHardwareLatencyNs(latencyNs: Long)`
///
/// Zero-JSON hot path updating audible DAC pipeline latency subtracted from `live_position_secs()`.
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeUpdateHardwareLatencyNs<
    'local,
>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
    latency_ns: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(core) = get_global_core() {
            core.audio.update_hardware_latency_ns(latency_ns);
        }
    }));
}

/// `NativeBridge.nativeReadLiveLevelMeterPacked(): Long`
///
/// Zero-JSON, lock-free 60 FPS live level meter read (layout per `audio::pack_live_meter_u64`:
/// bits 0..16 peak L, 16..32 peak R, 32..48 RMS L, 48..63 RMS R in 0.01 dB attenuation below
/// 0 dBFS, bit 63 active). Returns `0` when the core is unavailable or on panic.
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeReadLiveLevelMeterPacked<
    'local,
>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| {
        get_global_core()
            .map(|core| core.audio.read_live_level_meter_packed() as jlong)
            .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// `NativeBridge.nativeReadLiveStereoTelemetryPacked(): Long`
///
/// Zero-JSON, lock-free 60 FPS stereo phase correlation (`-1.00..+1.00`) & crest headroom (`0..48 dB`).
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeReadLiveStereoTelemetryPacked<
    'local,
>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| {
        get_global_core()
            .map(|core| core.audio.read_live_stereo_telemetry_packed() as jlong)
            .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// `NativeBridge.nativeSetMeterStageVisible(visible: Boolean)`
///
/// Foreground-only stage gate (`true` only while NowPlayingStage or SignalPathSheet is visible).
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeSetMeterStageVisible<
    'local,
>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
    visible: jboolean,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(core) = get_global_core() {
            core.audio.set_meter_stage_visible(visible != JNI_FALSE);
        }
    }));
}

/// `NativeBridge.nativeSetUiVisibility(visible: Boolean)`
///
/// Zero-JSON screen-off silent mode toggle (`false` suppresses 4 Hz telemetry & `-19` peak `log10()`).
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeSetUiVisibility<'local>(
    _env: JNIEnv<'local>,
    _this: JObject<'local>,
    visible: jboolean,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(core) = get_global_core() {
            core.audio.set_ui_visible(visible != JNI_FALSE);
        }
    }));
}

/// `NativeBridge.nativeAttachUsbDac(fd: Int, vid: Int, pid: Int, productName: String): String`
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeAttachUsbDac<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    fd: jint,
    vid: jint,
    pid: jint,
    product_name: JString<'local>,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| -> jstring {
        let response_json = match catch_unwind(AssertUnwindSafe(|| {
            let Some(core) = get_global_core() else {
                return format_err_envelope("NOT_INITIALIZED", "Rust core 尚未初始化");
            };
            let name = match read_jstring_lossy(&mut env, &product_name) {
                Ok(s) => s,
                Err(err) => return format_err_envelope(err.code(), &err.to_string()),
            };
            let res = core
                .attach_usb_dac(fd, (vid & 0xFFFF) as u16, (pid & 0xFFFF) as u16, name)
                .and_then(|info| serde_json::to_value(info).map_err(AppError::from));
            format_result_envelope(res)
        })) {
            Ok(s) => s,
            Err(panic) => {
                let msg = panic_payload_message(panic);
                error!("nativeAttachUsbDac panicked: {msg}");
                format_err_envelope("NATIVE_PANIC", &msg)
            }
        };

        make_jstring(&mut env, &response_json)
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// `NativeBridge.nativeDetachUsbDac(): String`
#[no_mangle]
pub extern "system" fn Java_net_cnhifi_hiresdap_core_NativeBridge_nativeDetachUsbDac<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| -> jstring {
        let response_json = match catch_unwind(AssertUnwindSafe(|| {
            let Some(core) = get_global_core() else {
                return format_err_envelope("NOT_INITIALIZED", "Rust core 尚未初始化");
            };
            let res = core
                .detach_usb_dac()
                .and_then(|info| serde_json::to_value(info).map_err(AppError::from));
            format_result_envelope(res)
        })) {
            Ok(s) => s,
            Err(panic) => {
                let msg = panic_payload_message(panic);
                error!("nativeDetachUsbDac panicked: {msg}");
                format_err_envelope("NATIVE_PANIC", &msg)
            }
        };

        make_jstring(&mut env, &response_json)
    }))
    .unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto_keystore::{decode_jni_utf16_lossy, encode_utf8_to_jni_utf16};
    use jni::sys::{jchar, jsize};

    #[test]
    fn utf16_bridge_preserves_supplementary_cjk_ext_bg_and_isolates_unpaired_surrogates() {
        // Rare CJK Unified Ideographs Extension B-G (4-byte UTF-8 -> UTF-16 surrogate pairs)
        let rare_tag = "{\"title\":\"𠀀𪚥𫠝𰻞𱁬 · 古琴母带\",\"artist\":\"查阜西\"}";
        let units: Vec<jchar> = encode_utf8_to_jni_utf16(rare_tag);
        assert!(units.len() as jsize > rare_tag.chars().count() as jsize);
        let roundtrip = decode_jni_utf16_lossy(&units, true);
        assert_eq!(roundtrip, rare_tag);
        let parsed: Value = serde_json::from_str(&roundtrip).expect("valid JSON");
        assert_eq!(parsed["title"], "𠀀𪚥𫠝𰻞𱁬 · 古琴母带");

        // Inject an unpaired high surrogate (0xD840) AND embedded raw NUL (0x0000) next to
        // valid CJK Extension B surrogate pairs: valid Extension B characters and JSON must stay intact!
        let mut mixed: Vec<jchar> = Vec::new();
        mixed.extend(encode_utf8_to_jni_utf16("{\"tag\":\"𠀀"));
        mixed.push(0xD840); // lone high surrogate
        mixed.push(0x0000); // raw NUL padding byte
        mixed.extend(encode_utf8_to_jni_utf16("𪚥\"}"));

        let healed = decode_jni_utf16_lossy(&mixed, true);
        let healed_json: Value =
            serde_json::from_str(&healed).expect("JSON must remain parseable after surrogate heal");
        assert_eq!(healed_json["tag"], "𠀀\u{FFFD}𪚥");
    }

    #[test]
    fn error_envelope_contains_both_flat_and_nested_error_fields() {
        let env_str = format_err_envelope("NEED_BAIDU_LOGIN", "请重新登录");
        let v: Value = serde_json::from_str(&env_str).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "NEED_BAIDU_LOGIN");
        assert_eq!(v["error"]["code"], "NEED_BAIDU_LOGIN");
        assert_eq!(v["message"], "请重新登录");
        assert_eq!(v["error"]["message"], "请重新登录");
    }
}
