package net.cnhifi.hiresdap.core

import android.content.Context
import android.util.Log
import net.cnhifi.hiresdap.security.AndroidKeystoreCrypto
import org.json.JSONObject
import java.nio.ByteBuffer
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.atomic.AtomicBoolean

fun interface NativeEventListener {
    fun onEvent(topic: String, payloadJson: String)
}

/**
 * JNI bridge between Android Kotlin runtime and Rust `libhires_core.so`.
 *
 * - External JNI functions map directly to `Java_net_cnhifi_hiresdap_core_NativeBridge_*`.
 * - `@JvmStatic` methods (`onNativeEvent`, `keystoreEncrypt`, `keystoreDecrypt`) are invoked
 *   by Rust over JNI `CallStatic*Method` using class `net/cnhifi/hiresdap/core/NativeBridge`.
 */
object NativeBridge {
    private const val TAG = "NativeBridge"

    @Volatile
    private var libraryLoaded: Boolean = false

    @Volatile
    private var libraryLoadError: String? = null

    private val initialized = AtomicBoolean(false)
    private val initLock = Any()
    private val listeners = CopyOnWriteArraySet<NativeEventListener>()

    init {
        try {
            System.loadLibrary("hires_core")
            libraryLoaded = true
        } catch (t: Throwable) {
            libraryLoaded = false
            libraryLoadError = t.message ?: t.javaClass.simpleName
            Log.e(TAG, "Failed to load native library libhires_core.so", t)
        }
    }

    external fun nativeInit(filesDir: String, cacheDir: String, nativeLibDir: String): Boolean

    external fun nativeInvoke(cmd: String, argsJson: String): String

    external fun nativePullAudioBytes(directBuffer: ByteBuffer, maxBytes: Int): Int

    external fun nativeOnTrimMemory(level: Int)

    external fun nativeAttachUsbDac(fd: Int, vid: Int, pid: Int, productName: String): String

    external fun nativeDetachUsbDac(): String

    external fun nativeUpdateHardwareLatencyNs(latencyNs: Long)

    external fun nativeSetUiVisibility(visible: Boolean)

    /** Lock-free packed live level meter snapshot; see [readLiveLevelMeterPackedSafe]. */
    external fun nativeReadLiveLevelMeterPacked(): Long

    /** Lock-free packed live stereo phase correlation & crest headroom snapshot. */
    external fun nativeReadLiveStereoTelemetryPacked(): Long

    /** Foreground-only stage gate (`true` only while NowPlayingStage / SignalPathSheet is visible). */
    external fun nativeSetMeterStageVisible(visible: Boolean)

    @JvmStatic
    fun onNativeEvent(topic: String, payloadJson: String) {
        for (listener in listeners) {
            try {
                listener.onEvent(topic, payloadJson)
            } catch (t: Throwable) {
                Log.e(TAG, "NativeEventListener error on topic '$topic'", t)
            }
        }
    }

    @JvmStatic
    fun keystoreEncrypt(plain: String): String = AndroidKeystoreCrypto.encrypt(plain)

    @JvmStatic
    fun keystoreDecrypt(enc: String): String = AndroidKeystoreCrypto.decrypt(enc)

    fun isNativeLoaded(): Boolean = libraryLoaded

    fun getNativeLoadError(): String? = libraryLoadError

    fun isInitialized(): Boolean = initialized.get()

    fun initIfNeeded(context: Context): Boolean {
        if (initialized.get()) return true
        synchronized(initLock) {
            if (initialized.get()) return true
            AndroidKeystoreCrypto.ensureInitialized()
            if (!libraryLoaded) return false
            val appCtx = context.applicationContext
            val ok = try {
                nativeInit(
                    appCtx.filesDir.absolutePath,
                    appCtx.cacheDir.absolutePath,
                    appCtx.applicationInfo.nativeLibraryDir,
                )
            } catch (t: Throwable) {
                Log.e(TAG, "nativeInit failed", t)
                false
            }
            if (ok) {
                initialized.set(true)
            }
            return ok
        }
    }

    fun invokeSafe(cmd: String, argsJson: String = "{}"): String {
        if (!libraryLoaded) {
            return buildErrorEnvelope(
                "NATIVE_UNAVAILABLE",
                "libhires_core.so not loaded: ${libraryLoadError ?: "unknown"}",
            )
        }
        return try {
            @Suppress("USELESS_CAST")
            (nativeInvoke(cmd, argsJson) as String?)
                ?: buildErrorEnvelope("JNI_NULL_RESPONSE", "Native bridge returned null response")
        } catch (t: Throwable) {
            Log.e(TAG, "nativeInvoke($cmd) threw exception", t)
            buildErrorEnvelope("JNI_ERROR", t.message ?: t.javaClass.simpleName)
        }
    }

    /**
     * Hot-path zero-allocation PCM / DoP frame pull invoked from the `-19` urgent audio thread.
     */
    fun pullAudioBytesSafe(directBuffer: ByteBuffer, maxBytes: Int): Int {
        if (!libraryLoaded || !initialized.get() || maxBytes <= 0 || !directBuffer.isDirect || directBuffer.isReadOnly) {
            return 0
        }
        val boundedMax = maxBytes.coerceAtMost(directBuffer.capacity())
        if (boundedMax <= 0) return 0
        return try {
            nativePullAudioBytes(directBuffer, boundedMax)
        } catch (t: Throwable) {
            Log.e(TAG, "nativePullAudioBytes failed", t)
            0
        }
    }

    /**
     * Allocation-free read of the live full-scale level meter, safe to call at 60 fps from the UI.
     *
     * Packed layout (Long):
     * - bit 63: active (meter has fresh data)
     * - bits 0-15: peak L attenuation in centi-dB (0 = 0.00 dBFS, 100 = -1.00 dBFS)
     * - bits 16-31: peak R attenuation in centi-dB
     * - bits 32-47: RMS L attenuation in centi-dB
     * - bits 48-62: RMS R attenuation in centi-dB
     *
     * Returns 0L when native is not loaded/initialized or the call fails (including
     * [UnsatisfiedLinkError]).
     */
    fun readLiveLevelMeterPackedSafe(): Long {
        if (!libraryLoaded || !initialized.get()) return 0L
        return try {
            nativeReadLiveLevelMeterPacked()
        } catch (_: Throwable) {
            0L
        }
    }

    /**
     * Allocation-free read of live bypass stereo phase correlation (`-1.00..+1.00`) & crest headroom (`0..48 dB`).
     * Bit 63: active; bits 0..15: `(phase + 1.0) * 1000`; bits 16..31: `crest_db * 100`.
     */
    fun readLiveStereoTelemetryPackedSafe(): Long {
        if (!libraryLoaded || !initialized.get()) return 0L
        return try {
            nativeReadLiveStereoTelemetryPacked()
        } catch (_: Throwable) {
            0L
        }
    }

    fun setMeterStageVisibleSafe(visible: Boolean) {
        if (!libraryLoaded || !initialized.get()) return
        try {
            nativeSetMeterStageVisible(visible)
        } catch (_: Throwable) {
        }
    }

    fun onTrimMemorySafe(level: Int) {
        if (!libraryLoaded || !initialized.get()) return
        try {
            nativeOnTrimMemory(level)
        } catch (t: Throwable) {
            Log.w(TAG, "nativeOnTrimMemory($level) failed", t)
        }
    }

    fun attachUsbDacSafe(fd: Int, vid: Int, pid: Int, productName: String): String {
        if (!libraryLoaded) {
            return buildErrorEnvelope("NATIVE_UNAVAILABLE", "libhires_core.so not loaded")
        }
        return try {
            @Suppress("USELESS_CAST")
            (nativeAttachUsbDac(fd, vid, pid, productName) as String?)
                ?: buildErrorEnvelope("USB_DAC_ATTACH_ERROR", "Native attachUsbDac returned null")
        } catch (t: Throwable) {
            Log.e(TAG, "nativeAttachUsbDac failed", t)
            buildErrorEnvelope("USB_DAC_ATTACH_ERROR", t.message ?: t.javaClass.simpleName)
        }
    }

    fun detachUsbDacSafe(): String {
        if (!libraryLoaded) {
            return buildErrorEnvelope("NATIVE_UNAVAILABLE", "libhires_core.so not loaded")
        }
        return try {
            @Suppress("USELESS_CAST")
            (nativeDetachUsbDac() as String?)
                ?: buildErrorEnvelope("USB_DAC_DETACH_ERROR", "Native detachUsbDac returned null")
        } catch (t: Throwable) {
            Log.e(TAG, "nativeDetachUsbDac failed", t)
            buildErrorEnvelope("USB_DAC_DETACH_ERROR", t.message ?: t.javaClass.simpleName)
        }
    }

    /**
     * Zero-JSON hot-path hardware buffer latency update (ns) subtracted inside Rust `live_position_secs()`.
     */
    fun updateHardwareLatencyNsSafe(latencyNs: Long) {
        if (!libraryLoaded || !initialized.get()) return
        try {
            nativeUpdateHardwareLatencyNs(latencyNs.coerceAtLeast(0L))
        } catch (t: Throwable) {
            Log.w(TAG, "nativeUpdateHardwareLatencyNs($latencyNs) failed: ${t.message}")
        }
    }

    /**
     * Zero-JSON visibility gate: toggles Rust 4 Hz telemetry push & `-19` peak `log10()` scanning
     * (0 Hz CPU overhead while screen is off or Activity is stopped).
     */
    fun setUiVisibilitySafe(visible: Boolean) {
        if (!libraryLoaded || !initialized.get()) return
        try {
            nativeSetUiVisibility(visible)
        } catch (t: Throwable) {
            Log.w(TAG, "nativeSetUiVisibility($visible) failed: ${t.message}")
        }
    }

    /**
     * Acknowledges completion of the two-phase hardware tail drain (`rate_switch` / `stream_eos`)
     * to Rust via `audio_complete_hardware_drain`.
     */
    fun completeHardwareDrainSafe(
        reason: String,
        drainedFrames: Long = 0L,
        elapsedMs: Long = 0L,
    ): String {
        val args = JSONObject()
            .put("reason", reason)
            .put("drainedFrames", drainedFrames.coerceAtLeast(0L))
            .put("elapsedMs", elapsedMs.coerceAtLeast(0L))
            .toString()
        return invokeSafe("audio_complete_hardware_drain", args)
    }

    fun addEventListener(listener: NativeEventListener) {
        listeners.add(listener)
    }

    fun removeEventListener(listener: NativeEventListener) {
        listeners.remove(listener)
    }

    fun subscribeTopic(topic: String, onPayload: (String) -> Unit): () -> Unit {
        val wrapped = NativeEventListener { incomingTopic, payloadJson ->
            if (incomingTopic == topic) {
                onPayload(payloadJson)
            }
        }
        listeners.add(wrapped)
        return { listeners.remove(wrapped) }
    }

    fun clearEventListeners() {
        listeners.clear()
    }

    private fun buildErrorEnvelope(code: String, message: String): String {
        val err = JSONObject()
            .put("code", code)
            .put("message", message)
        return JSONObject()
            .put("ok", false)
            .put("code", code)
            .put("message", message)
            .put("error", err)
            .toString()
    }
}
