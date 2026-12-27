package net.cnhifi.hiresdap.audio

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioMixerAttributes
import android.media.AudioProfile
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.util.Log
import androidx.annotation.RequiresApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import net.cnhifi.hiresdap.core.NativeBridge
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/**
 * Reason signaled by Rust `AudioEngineCoordinator` when requesting a two-phase
 * hardware tail drain (`45ms` anti-pop zero frames -> `track.stop()` -> poll
 * `playbackHeadPosition` -> `completeHardwareDrain(reason)`).
 */
enum class HardwareDrainReason(val wireName: String) {
    RateSwitch("rate_switch"),
    StreamEos("stream_eos");

    companion object {
        fun fromWire(raw: String?): HardwareDrainReason? {
            return when (raw?.trim()?.lowercase()) {
                "rate_switch", "rateswitch", "rate-switch", "clock_switch" -> RateSwitch
                "stream_eos", "streameos", "stream-eos", "eos" -> StreamEos
                else -> null
            }
        }
    }
}

private const val RAW_ENCODING_PCM_24BIT_PACKED: Int = 21
private const val RAW_ENCODING_PCM_32BIT: Int = 22

enum class OutputPcmFormat(
    val encoding: Int,
    val bytesPerSample: Int,
    val bitDepth: Int,
    val wireName: String,
) {
    PCM_16BIT(AudioFormat.ENCODING_PCM_16BIT, 2, 16, "PCM_16BIT"),
    PCM_24BIT_PACKED(RAW_ENCODING_PCM_24BIT_PACKED, 3, 24, "PCM_24BIT_PACKED"),
    PCM_32BIT(RAW_ENCODING_PCM_32BIT, 4, 32, "PCM_32BIT");

    companion object {
        const val ENCODING_PCM_24BIT_PACKED_COMPAT: Int = RAW_ENCODING_PCM_24BIT_PACKED
        const val ENCODING_PCM_32BIT_COMPAT: Int = RAW_ENCODING_PCM_32BIT

        /** Alias supporting both `OutputPcmFormat.PCM_16` and `OutputPcmFormat.PCM_16BIT`. */
        @JvmField
        val PCM_16: OutputPcmFormat = PCM_16BIT

        fun fromSpec(bitDepth: Int, wireFormat: String? = null): OutputPcmFormat {
            val normalized = wireFormat?.uppercase()
            if (normalized != null) {
                when {
                    normalized.contains("32") -> return PCM_32BIT
                    normalized.contains("24") -> return PCM_24BIT_PACKED
                    normalized.contains("16") -> return PCM_16BIT
                }
            }
            return when {
                bitDepth >= 32 -> PCM_32BIT
                bitDepth >= 24 -> PCM_24BIT_PACKED
                else -> PCM_16BIT
            }
        }
    }
}

data class DirectStreamConfig(
    val sampleRateHz: Int,
    val channelCount: Int = 2,
    val format: OutputPcmFormat = OutputPcmFormat.PCM_32BIT,
    val isDop: Boolean = false,
    val preferredDeviceId: Int? = null,
)

data class AudioOutputDeviceInfo(
    val id: Int,
    val productName: String,
    val type: Int,
    val typeLabel: String,
    val isWiredAnalog: Boolean,
    val isUsbDac: Boolean,
    val sampleRates: List<Int>,
    val encodings: List<String>,
)

data class HardwareAudioCapabilities(
    val activeOutputName: String,
    val activeOutputType: String,
    val directPcmSupported: Boolean,
    val supportedSampleRates: List<Int>,
    val directSampleRates: List<Int>,
    val supportedEncodings: List<String>,
    val maxBitDepth: Int,
    val maxSampleRateHz: Int,
    val supportsDop64: Boolean,
    val supportsDop128: Boolean,
    val supportsDop256: Boolean,
    val wiredOutputConnected: Boolean,
    val usbDacConnected: Boolean,
    val outputDevices: List<AudioOutputDeviceInfo>,
    val androidApiLevel: Int,
    val routedSampleRate: Int = 0,
    val usbVendorId: Int = 0,
    val usbProductId: Int = 0,
    val usbProductName: String? = null,
    val uac2ExclusiveActive: Boolean = false,
) {
    fun toJson(): String {
        val supportedBitDepths = buildList {
            if (supportedEncodings.contains("PCM_16BIT") || maxBitDepth >= 16) add(16)
            if (supportedEncodings.contains("PCM_24BIT_PACKED") || maxBitDepth >= 24) add(24)
            if (supportedEncodings.contains("PCM_32BIT") || maxBitDepth >= 32) add(32)
        }
        val mappedRouteType = when {
            uac2ExclusiveActive -> "usbUac2"
            directPcmSupported -> "builtinDirect"
            activeOutputType == "bluetooth" -> "bluetooth"
            activeOutputType == "speaker" -> "speaker"
            else -> "androidTrackFallback"
        }
        val rustOutputMode = when {
            uac2ExclusiveActive -> "usbUac2Exclusive"
            directPcmSupported -> "builtInDirectDac"
            else -> "androidTrackFallback"
        }
        val deviceId = when {
            usbVendorId > 0 || usbProductId > 0 ->
                String.format("usb:%04x:%04x", usbVendorId and 0xFFFF, usbProductId and 0xFFFF)
            activeOutputType == "usb_dac" -> "usb-dac"
            activeOutputType == "wired_direct" -> "wired-direct"
            activeOutputType == "bluetooth" -> "bluetooth-output"
            activeOutputType == "speaker" -> "builtin-speaker"
            else -> "builtin-dac"
        }
        val usbDevice = outputDevices.firstOrNull { it.isUsbDac }
        val resolvedUsbName = usbProductName?.takeIf { it.isNotBlank() } ?: usbDevice?.productName
        val nativeDsd = supportedEncodings.contains("DSD_NATIVE")
        val nowEpochMs = System.currentTimeMillis()

        val obj = JSONObject()
            // 1:1 Rust `models::HardwareAudioCapabilities` + Kotlin `DapJson.parseHardwareAudioCapabilities`
            .put("activeOutputMode", rustOutputMode)
            .put("deviceId", deviceId)
            .put("deviceName", activeOutputName)
            .put("activeRouteType", mappedRouteType)
            .put("directPcmSupported", directPcmSupported)
            .put("isUsbDacConnected", usbDacConnected)
            .put("usbUac2Connected", usbDacConnected && uac2ExclusiveActive)
            .put("uac2ExclusiveActive", uac2ExclusiveActive)
            .put("uac2ExclusiveSupported", uac2ExclusiveActive)
            .put("usbDacName", resolvedUsbName ?: JSONObject.NULL)
            .put("usbVendorId", if (usbVendorId > 0) usbVendorId else JSONObject.NULL)
            .put("usbProductId", if (usbProductId > 0) usbProductId else JSONObject.NULL)
            .put("usbDacVid", usbVendorId)
            .put("usbDacPid", usbProductId)
            .put("supportedSampleRates", JSONArray(supportedSampleRates))
            .put("supportedBitDepths", JSONArray(supportedBitDepths))
            .put("maxChannels", 2)
            .put("dop64Supported", supportsDop64)
            .put("dop128Supported", supportsDop128)
            .put("dop256Supported", supportsDop256)
            .put("nativeDsdSupported", nativeDsd)
            // CRITICAL: 0 when probing static capabilities; actual streamConfig.sampleRateHz when streaming!
            .put("routedSampleRate", routedSampleRate.coerceAtLeast(0))
            .put("fixedVolume0db", true)
            .put("dspDisabled", true)
            .put("probedAt", nowEpochMs)
            // Extended HAL diagnostic fields
            .put("activeOutputName", activeOutputName)
            .put("activeOutputType", activeOutputType)
            .put("directSampleRates", JSONArray(directSampleRates))
            .put("supportedEncodings", JSONArray(supportedEncodings))
            .put("maxBitDepth", maxBitDepth)
            .put("maxSampleRateHz", maxSampleRateHz)
            .put("supportsDop64", supportsDop64)
            .put("supportsDop128", supportsDop128)
            .put("supportsDop256", supportsDop256)
            .put("wiredOutputConnected", wiredOutputConnected)
            .put("usbDacConnected", usbDacConnected)
            .put("androidApiLevel", androidApiLevel)

        val devArray = JSONArray()
        for (dev in outputDevices) {
            devArray.put(
                JSONObject()
                    .put("id", dev.id)
                    .put("productName", dev.productName)
                    .put("type", dev.type)
                    .put("typeLabel", dev.typeLabel)
                    .put("isWiredAnalog", dev.isWiredAnalog)
                    .put("isUsbDac", dev.isUsbDac)
                    .put("sampleRates", JSONArray(dev.sampleRates))
                    .put("encodings", JSONArray(dev.encodings))
            )
        }
        obj.put("outputDevices", devArray)
        return obj.toString()
    }
}

data class DirectAudioRouteState(
    val isRunning: Boolean = false,
    val isPaused: Boolean = false,
    val isExternalUsbBypassActive: Boolean = false,
    val isDirectHardware: Boolean = false,
    val directRouteReason: String = "idle",
    val requestedSampleRate: Int = 0,
    val routedSampleRate: Int = 0,
    val routedFormat: String = "NONE",
    val routedBitDepth: Int = 0,
    val channelCount: Int = 2,
    val isDop: Boolean = false,
    val volumeGainLinear: Float = DirectAudioTrackEngine.LOCKED_DIGITAL_VOLUME_GAIN,
    val volumeDb: Float = DirectAudioTrackEngine.LOCKED_DIGITAL_VOLUME_DB,
    val eqBypassed: Boolean = true,
    val routedDeviceName: String = "",
    val routedDeviceType: String = "builtin_dac",
    val framesPlayed: Long = 0L,
    val underrunCount: Int = 0,
    val timestampValid: Boolean = false,
    val timestampFramePosition: Long = 0L,
    val timestampNanoTime: Long = 0L,
    val hardwareLatencyNs: Long = 0L,
    val seekBarrierActive: Boolean = false,
    val drainInProgress: Boolean = false,
    val lastDrainReason: String? = null,
    val lastError: String? = null,
    val sourceFormat: String = "NONE",
    val sourceBitDepth: Int = 0,
    val bitDepthPromoted: Boolean = false,
) {
    fun toJson(): String = JSONObject()
        .put("isRunning", isRunning)
        .put("isPaused", isPaused)
        .put("isExternalUsbBypassActive", isExternalUsbBypassActive)
        .put("isDirectHardware", isDirectHardware)
        .put("directRouteReason", directRouteReason)
        .put("requestedSampleRate", requestedSampleRate)
        .put("routedSampleRate", routedSampleRate)
        .put("routedFormat", routedFormat)
        .put("routedBitDepth", routedBitDepth)
        .put("sourceFormat", sourceFormat)
        .put("sourceBitDepth", sourceBitDepth)
        .put("bitDepthPromoted", bitDepthPromoted)
        .put("channelCount", channelCount)
        .put("isDop", isDop)
        .put("volumeGainLinear", volumeGainLinear.toDouble())
        .put("volumeDb", volumeDb.toDouble())
        .put("eqBypassed", eqBypassed)
        .put("routedDeviceName", routedDeviceName)
        .put("routedDeviceType", routedDeviceType)
        .put("framesPlayed", framesPlayed)
        .put("underrunCount", underrunCount)
        .put("timestampValid", timestampValid)
        .put("timestampFramePosition", timestampFramePosition)
        .put("timestampNanoTime", timestampNanoTime)
        .put("hardwareLatencyNs", hardwareLatencyNs)
        .put("seekBarrierActive", seekBarrierActive)
        .put("drainInProgress", drainInProgress)
        .put("lastDrainReason", lastDrainReason ?: JSONObject.NULL)
        .put("lastError", lastError ?: JSONObject.NULL)
        .toString()
}

/**
 * Bit-Perfect Direct PCM AudioTrack engine for built-in DAP DACs (Android 10-14).
 *
 * REDLINE #0 & #1 guarantees:
 * - Zero AudioEffect, zero EQ, zero ReplayGain, zero software volume attenuation.
 * - `audioTrack.setVolume(1.0f)` locked permanently (`0.0 dB` unity digital gain).
 * - Strictly avoids `PERFORMANCE_MODE_LOW_LATENCY` (FastMixer 48 kHz SRC).
 * - NEVER opens `ENCODING_PCM_24BIT_PACKED` (`21` / 6B frame) on Android `AudioTrack`
 *   (prevents FiiO M21 `AudioOut_1D` 8-byte HAL stride mismatch / 1.346x static).
 *   Always uses `ENCODING_PCM_32BIT` (`22` / 8B frame) for 24-bit, 32-bit, DoP, and
 *   promoted 16-bit streams (`s16le -> s32le [0, 0, lo, hi]`, `s24_3le -> s32le [0, b0, b1, b2]`).
 * - Supports `dacLockDelayMs` (`0..500ms`) crystal/relay lock preamble and `45ms` anti-pop drain.
 * - Dedicated `THREAD_PRIORITY_URGENT_AUDIO` (-19) zero-allocation direct ByteBuffer pump.
 * - Two-phase hardware tail drain handshake (`45ms` zero frames -> `track.stop()` ->
 *   `playbackHeadPosition` wrap-safe poll -> `completeHardwareDrain(reason)`).
 * - Atomic `seekBarrierActive` blocking the `-19` writer thread during `AudioTrack.flush()`.
 * - Lock-free (~8 Hz) Rust `NativeBridge.updateHardwareLatencyNsSafe` sync on the `-19` thread,
 *   plus throttled (`>= 250ms`) main-Handler dispatch for UI observers (`onHardwareLatencyNs`).
 */
class DirectAudioTrackEngine(
    context: Context,
    private val pullAudioBytes: ((ByteBuffer, Int) -> Int)? = null,
    private val onAudioFocusLost: ((permanent: Boolean) -> Unit)? = null,
    private val onHardwareDrainCompleted: ((HardwareDrainReason) -> Unit)? = null,
    private val onHardwareLatencyNs: ((Long) -> Unit)? = null,
    private val isScreenOnProvider: (() -> Boolean)? = null,
    private val onAudioFocusGained: (() -> Unit)? = null,
) {
    private val appContext: Context = context.applicationContext
    private val audioManager: AudioManager =
        appContext.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    private val powerManager: PowerManager =
        appContext.getSystemService(Context.POWER_SERVICE) as PowerManager
    private val mainHandler: Handler? = runCatching {
        Looper.getMainLooper()?.let { Handler(it) }
    }.getOrNull()

    private val stateLock = Any()
    private val pauseMonitor = Any()
    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val externalUsbBypassActive = AtomicBoolean(false)
    private val dacLockDelayMsAtomic = AtomicInteger(DEFAULT_DAC_LOCK_DELAY_MS)
    private val antiPopDrainEnabledAtomic = AtomicBoolean(true)
    private val flushGeneration = AtomicLong(0L)

    // Atomic seek barrier preventing `-19` writer thread from pushing stale pre-seek ring bytes
    private val seekBarrierActive = AtomicBoolean(false)
    private val wasPlayingBeforeSeekBarrier = AtomicBoolean(false)
    private val writerInCriticalIo = AtomicBoolean(false)
    private val resetFrameCounters = AtomicBoolean(false)
    private val lastFramesWritten = AtomicLong(0L)
    private val lastReportedLatencyNs = AtomicLong(0L)
    private val pendingObserverLatencyNs = AtomicLong(0L)
    private val latencyObserverDispatchPending = AtomicBoolean(false)

    // Lock-free telemetry atomics updated by `-19` thread and published off-thread on mainHandler
    private val telemetryFramesWritten = AtomicLong(0L)
    private val telemetryTimestampValid = AtomicBoolean(false)
    private val telemetryTimestampFramePos = AtomicLong(0L)
    private val telemetryTimestampNanoTime = AtomicLong(0L)
    private val telemetryLatencyNs = AtomicLong(0L)
    private val telemetryDispatchPending = AtomicBoolean(false)

    // Pre-allocated primitive scratch slots written by `sampleCalibratedHardwareLatency` on `-19` thread (0 alloc)
    @Volatile
    private var sampledTimestampNanoTime: Long = 0L

    @Volatile
    private var sampledProjectedRelativePlayedFrames: Long = 0L

    @Volatile
    private var sampledLatencyNs: Long = 0L

    @Volatile
    private var sampledLatencyValid: Boolean = false

    // Pre-allocated Runnable so UI/Compose observers ALWAYS run on the main Handler (never -19 thread)
    private val dispatchLatencyObserverRunnable = Runnable {
        latencyObserverDispatchPending.set(false)
        if (!running.get() || paused.get() || seekBarrierActive.get() || drainInProgress.get()) {
            return@Runnable
        }
        val latencyNs = pendingObserverLatencyNs.get()
        val listener = hardwareLatencyListener ?: onHardwareLatencyNs ?: return@Runnable
        runCatching { listener.invoke(latencyNs) }
    }

    // Pre-allocated Runnable so AudioTrack route/underrun telemetry & StateFlow updates NEVER allocate on -19 thread
    private val dispatchTelemetryRunnable = Runnable {
        telemetryDispatchPending.set(false)
        publishTelemetryFromMainOrFallback()
    }

    // Active AudioTrack buffer geometry & calibrated AudioTimestamp baseline across flush()/stop()
    private val activeBufferSizeInBytes = AtomicInteger(0)
    private val activeBufferFrames = AtomicLong(0L)
    private val flushFrameOffset = AtomicLong(0L)
    private val flushBaselineNanoTime = AtomicLong(0L)
    private val lastProjectedHwFrames = AtomicLong(0L)
    private val needsTimestampCalibration = AtomicBoolean(false)

    // Single-shot two-phase hardware tail drain ticket guaranteeing deterministic completion on abort/pause/seek/EOS
    private class DrainTicket(
        val reason: HardwareDrainReason,
    ) {
        private val completed = AtomicBoolean(false)

        fun tryMarkCompleted(): Boolean = completed.compareAndSet(false, true)

        fun isCompleted(): Boolean = completed.get()
    }

    private val pendingDrainTicket = AtomicReference<DrainTicket?>(null)
    private val activeDrainTicket = AtomicReference<DrainTicket?>(null)
    private val drainInProgress = AtomicBoolean(false)

    @Volatile
    private var hardwareDrainCompletedListener: ((HardwareDrainReason) -> Unit)? = null

    @Volatile
    private var hardwareLatencyListener: ((Long) -> Unit)? = null

    @Volatile
    private var audioFocusGainedListener: (() -> Unit)? = null

    @Volatile
    private var screenOnOverrideProvider: (() -> Boolean)? = null

    @Volatile
    private var cachedSupportedSampleRates: List<Int> = emptyList()

    // Pre-allocated direct buffers & byte scratches (zero GC allocations on the -19 audio thread)
    private val directBuffer: ByteBuffer = ByteBuffer
        .allocateDirect(DIRECT_BUFFER_CAPACITY_BYTES)
        .order(ByteOrder.LITTLE_ENDIAN)

    private val promotedDirectBuffer: ByteBuffer = ByteBuffer
        .allocateDirect(PROMOTED_BUFFER_CAPACITY_BYTES)
        .order(ByteOrder.LITTLE_ENDIAN)

    // Dedicated direct buffer exclusively for `drainTrackTailAndWait` so caller-thread teardown
    // after `thread.join()` timeout can NEVER race with `-19` thread's `promotedDirectBuffer`.
    private val drainDirectBuffer: ByteBuffer = ByteBuffer
        .allocateDirect(PROMOTED_BUFFER_CAPACITY_BYTES)
        .order(ByteOrder.LITTLE_ENDIAN)

    private val pullScratchBytes = ByteArray(DIRECT_BUFFER_CAPACITY_BYTES)
    private val promoteScratchBytes = ByteArray(PROMOTED_BUFFER_CAPACITY_BYTES)
    private val zeroScratchBytes = ByteArray(PROMOTED_BUFFER_CAPACITY_BYTES)

    private val reusableTimestamp = AudioTimestamp()

    @Volatile
    private var activeTrack: AudioTrack? = null

    @Volatile
    private var audioThread: Thread? = null

    @Volatile
    private var activeConfig: DirectStreamConfig? = null

    @Volatile
    private var activeRequestedSampleRateHz: Int = 0

    @Volatile
    private var activeTargetFormat: OutputPcmFormat? = null

    @Volatile
    private var activeChannelMask: Int = AudioFormat.CHANNEL_OUT_STEREO

    @Volatile
    private var activeAttributes: AudioAttributes? = null

    @Volatile
    private var activeVendorFlagApplied: Boolean = false

    @Volatile
    private var activeDirectFellBackToMixer: Boolean = false

    @Volatile
    private var activeApi34BitPerfect: Boolean = false

    @Volatile
    private var activeApi34BitPerfectDevice: AudioDeviceInfo? = null

    @Volatile
    private var activePromotedFrom16Bit: Boolean = false

    @Volatile
    private var lastLockedSampleRateHz: Int = 0

    @Volatile
    private var lastLockedIsDop: Boolean = false

    private var activeFocusRequest: AudioFocusRequest? = null
    private val audioFocusLock = Any()

    private val _routeState = MutableStateFlow(DirectAudioRouteState())
    val routeState: StateFlow<DirectAudioRouteState> = _routeState.asStateFlow()

    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                // Permanent loss: never duck software volume (0.0 dB locked). Pause & release focus cleanly.
                pauseStream()
                abandonAudioFocus()
                onAudioFocusLost?.invoke(true)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                // Transient loss (incoming call / alarm): pause cleanly while retaining focus registration for GAIN.
                pauseStream()
                onAudioFocusLost?.invoke(false)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                // REDLINE #0: Never apply digital attenuation / ducking below 0.0 dB.
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                val gainHandler = audioFocusGainedListener ?: onAudioFocusGained
                gainHandler?.let { runCatching { it.invoke() } }
            }
        }
    }

    fun setDacLockDelayMs(delayMs: Int) {
        dacLockDelayMsAtomic.set(delayMs.coerceIn(0, MAX_DAC_LOCK_DELAY_MS))
    }

    fun getDacLockDelayMs(): Int = dacLockDelayMsAtomic.get()

    fun setAntiPopDrainEnabled(enabled: Boolean) {
        antiPopDrainEnabledAtomic.set(enabled)
    }

    fun isAntiPopDrainEnabled(): Boolean = antiPopDrainEnabledAtomic.get()

    fun setOnHardwareDrainCompletedListener(listener: ((HardwareDrainReason) -> Unit)?) {
        hardwareDrainCompletedListener = listener
    }

    fun setOnHardwareLatencyNsListener(listener: ((Long) -> Unit)?) {
        hardwareLatencyListener = listener
    }

    fun setOnAudioFocusGainedListener(listener: (() -> Unit)?) {
        audioFocusGainedListener = listener
    }

    fun ensureAudioFocus() {
        requestAudioFocus()
    }

    fun abandonAudioFocusIfIdle() {
        val isActivelyPlayingTrack = running.get() && !paused.get() && !externalUsbBypassActive.get()
        if (!isActivelyPlayingTrack) {
            abandonAudioFocus()
        }
    }

    @Suppress("PLATFORM_CLASS_MAPPED_TO_KOTLIN")
    private fun notifyPauseMonitor() {
        synchronized(pauseMonitor) {
            (pauseMonitor as java.lang.Object).notifyAll()
        }
    }

    private fun stealPendingAndActiveDrainTickets(): List<DrainTicket> {
        val p = pendingDrainTicket.getAndSet(null)
        val a = activeDrainTicket.getAndSet(null)
        return when {
            p != null && a != null && p !== a -> listOf(p, a)
            p != null -> listOf(p)
            a != null -> listOf(a)
            else -> emptyList()
        }
    }

    private fun completeDrainTicketAsync(
        ticket: DrainTicket,
        drainedFrames: Long = 0L,
        elapsedMs: Long = 0L,
    ) {
        if (!ticket.tryMarkCompleted()) return
        if (Thread.currentThread() === audioThread) {
            drainAckExecutor.execute {
                completeHardwareDrain(ticket.reason, drainedFrames, elapsedMs)
            }
        } else {
            val listener = hardwareDrainCompletedListener ?: onHardwareDrainCompleted
            if (listener != null) {
                runCatching { listener.invoke(ticket.reason) }
                    .onFailure { err -> Log.w(TAG, "onHardwareDrainCompleted error (${ticket.reason}): ${err.message}") }
            } else {
                drainAckExecutor.execute {
                    completeHardwareDrain(ticket.reason, drainedFrames, elapsedMs)
                }
            }
        }
    }

    fun setScreenOnProvider(provider: (() -> Boolean)?) {
        screenOnOverrideProvider = provider
    }

    fun getLastReportedLatencyNs(): Long = lastReportedLatencyNs.get()

    fun isSeekBarrierActive(): Boolean = seekBarrierActive.get()

    fun isDrainInProgress(): Boolean = drainInProgress.get()

    fun getActiveStreamConfig(): DirectStreamConfig? = activeConfig

    /**
     * Returns `true` iff the engine is actively running, unpaused, not draining, and the
     * underlying `AudioTrack` is initialized in `PLAYSTATE_PLAYING` (or external USB bypass is active).
     */
    fun isStreamActivelyPlaying(): Boolean {
        if (!running.get() || paused.get() || drainInProgress.get()) return false
        if (externalUsbBypassActive.get()) return true
        val track = activeTrack ?: return false
        return try {
            track.state == AudioTrack.STATE_INITIALIZED &&
                track.playState == AudioTrack.PLAYSTATE_PLAYING
        } catch (_: Throwable) {
            false
        }
    }

    /** Returns cached or freshly probed hardware-supported sample rates (44.1..384 kHz built-in, up to 768 kHz on UAC2). */
    fun getSupportedSampleRates(): List<Int> {
        val cached = cachedSupportedSampleRates
        if (cached.isNotEmpty()) return cached
        val probed = probeLiveHardwareCapabilities(usbState = null).supportedSampleRates
        cachedSupportedSampleRates = probed
        return probed
    }

    /** Checks whether the active output hardware supports [sampleRateHz]. */
    fun supportsRate(sampleRateHz: Int): Boolean {
        if (sampleRateHz <= 0) return false
        return getSupportedSampleRates().contains(sampleRateHz)
    }

    fun isHalDirectProfileSupported(
        sampleRateHz: Int,
        format: OutputPcmFormat,
        channelMask: Int = AudioFormat.CHANNEL_OUT_STEREO,
    ): Boolean = Companion.isHalDirectProfileSupported(sampleRateHz, format.encoding, channelMask)

    fun isHalDirectProfileSupported(
        sampleRateHz: Int,
        encoding: Int,
        channelMask: Int = AudioFormat.CHANNEL_OUT_STEREO,
    ): Boolean = Companion.isHalDirectProfileSupported(sampleRateHz, encoding, channelMask)

    fun probeHardwareCapabilities(): HardwareAudioCapabilities =
        probeLiveHardwareCapabilities(usbState = null)

    /**
     * Merges static HAL capabilities with live active stream routing (`routedSampleRate`,
     * `isDirectHardware`, Bluetooth fallback interlock, and external USB UAC2 state).
     */
    fun probeLiveHardwareCapabilities(
        usbState: UsbDacState? = null,
        forceStaticRefresh: Boolean = false,
    ): HardwareAudioCapabilities {
        val liveRoute = _routeState.value
        val usbAttached = usbState?.exclusiveAttached == true || liveRoute.isExternalUsbBypassActive
        val staticCaps = Companion.probeHardwareCapabilitiesInternal(
            context = appContext,
            unlockUac2Rates = usbAttached,
            forceRefresh = forceStaticRefresh,
        )
        val usbConnected = usbAttached || usbState?.connected == true || staticCaps.usbDacConnected

        if (usbAttached) {
            cachedSupportedSampleRates = staticCaps.supportedSampleRates
            val usbName = usbState?.productName?.takeIf { it.isNotBlank() }
                ?: liveRoute.routedDeviceName.takeIf { it.isNotBlank() }
                ?: staticCaps.activeOutputName
            val activeRate = liveRoute.routedSampleRate.takeIf { liveRoute.isRunning && it > 0 } ?: 0
            return staticCaps.copy(
                activeOutputName = usbName,
                activeOutputType = "usb_dac",
                directPcmSupported = true,
                usbDacConnected = true,
                routedSampleRate = activeRate,
                usbVendorId = usbState?.vendorId ?: 0,
                usbProductId = usbState?.productId ?: 0,
                usbProductName = usbName,
                uac2ExclusiveActive = true,
                supportsDop64 = true,
                supportsDop128 = staticCaps.maxSampleRateHz >= 352_800,
                supportsDop256 = staticCaps.maxSampleRateHz >= 705_600,
            )
        }

        // Built-in non-UAC2 Android AudioTrack path: cap advertised rates at <= 384 kHz
        // (352.8 kHz / 384 kHz) so AudioOut_1D never triggers fiioaudio 705600 -> 176400 resampling.
        val builtinSupportedRates = staticCaps.supportedSampleRates
            .filter { it <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ }
            .ifEmpty { listOf(44100, 48000) }
        val builtinDirectRates = staticCaps.directSampleRates
            .filter { it <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ }
        val builtinMaxSampleRate = (builtinDirectRates.maxOrNull()
            ?: builtinSupportedRates.maxOrNull()
            ?: staticCaps.maxSampleRateHz)
            .coerceAtMost(BUILTIN_MAX_PCM_SAMPLE_RATE_HZ)
        cachedSupportedSampleRates = builtinSupportedRates

        if (liveRoute.isRunning) {
            val liveType = liveRoute.routedDeviceType.ifBlank { staticCaps.activeOutputType }
            // Authoritative routedDevice wins over static device list so a paired/idle BT device
            // can never poison an active built-in DAC / wired direct stream.
            val isBluetooth = if (liveRoute.routedDeviceType.isNotBlank()) {
                liveType == "bluetooth"
            } else {
                staticCaps.activeOutputType == "bluetooth"
            }
            val isSpeakerFallback = liveType == "speaker"
            val rateMatched = liveRoute.requestedSampleRate <= 0 ||
                liveRoute.routedSampleRate == liveRoute.requestedSampleRate
            val realDirect = !isBluetooth && !isSpeakerFallback && rateMatched && liveRoute.isDirectHardware
            val activeRate = liveRoute.routedSampleRate.takeIf { it > 0 }
                ?: activeConfig?.sampleRateHz
                ?: 0
            val mergedDirectRates = if (realDirect && activeRate in 44100..BUILTIN_MAX_PCM_SAMPLE_RATE_HZ &&
                !builtinDirectRates.contains(activeRate)
            ) {
                (builtinDirectRates + activeRate).sorted()
            } else {
                builtinDirectRates
            }
            return staticCaps.copy(
                activeOutputName = liveRoute.routedDeviceName.ifBlank { staticCaps.activeOutputName },
                activeOutputType = when {
                    isBluetooth -> "bluetooth"
                    isSpeakerFallback -> "speaker"
                    else -> liveType
                },
                directPcmSupported = realDirect,
                supportedSampleRates = builtinSupportedRates,
                directSampleRates = mergedDirectRates,
                maxSampleRateHz = maxOf(builtinMaxSampleRate, mergedDirectRates.maxOrNull() ?: 0)
                    .coerceAtMost(BUILTIN_MAX_PCM_SAMPLE_RATE_HZ),
                usbDacConnected = usbConnected,
                routedSampleRate = activeRate,
                usbVendorId = usbState?.vendorId ?: staticCaps.usbVendorId,
                usbProductId = usbState?.productId ?: staticCaps.usbProductId,
                usbProductName = usbState?.productName?.takeIf { it.isNotBlank() } ?: staticCaps.usbProductName,
                uac2ExclusiveActive = false,
                supportsDop64 = false,
                supportsDop128 = false,
                supportsDop256 = false,
            )
        }

        // Static / idle state: routedSampleRate MUST be 0 (never maxSampleRateHz!)
        return staticCaps.copy(
            supportedSampleRates = builtinSupportedRates,
            directSampleRates = builtinDirectRates,
            maxSampleRateHz = builtinMaxSampleRate,
            usbDacConnected = usbConnected,
            routedSampleRate = 0,
            usbVendorId = usbState?.vendorId ?: staticCaps.usbVendorId,
            usbProductId = usbState?.productId ?: staticCaps.usbProductId,
            usbProductName = usbState?.productName?.takeIf { it.isNotBlank() } ?: staticCaps.usbProductName,
            uac2ExclusiveActive = false,
        )
    }

    fun setExternalUsbBypassActive(
        active: Boolean,
        usbDeviceName: String = "",
        activeSampleRateHz: Int = 0,
        isDop: Boolean = false,
        sourceBitDepth: Int = 0,
    ) {
        synchronized(stateLock) {
            val resolvedName = usbDeviceName.ifBlank { "外接 USB-C 解码器 (UAC2)" }
            if (active) {
                val cur = _routeState.value
                val nextRate = if (activeSampleRateHz > 0) activeSampleRateHz else cur.routedSampleRate
                val nextBitDepth = if (sourceBitDepth > 0) sourceBitDepth else cur.routedBitDepth
                // Never suppress cross-track UAC2 sample-rate or DoP state updates!
                if (externalUsbBypassActive.get() &&
                    cur.isExternalUsbBypassActive &&
                    cur.routedDeviceName == resolvedName &&
                    cur.routedSampleRate == nextRate &&
                    cur.isDop == isDop &&
                    cur.routedBitDepth == nextBitDepth
                ) {
                    return
                }
                val wasAlreadyBypass = externalUsbBypassActive.getAndSet(true)
                if (!wasAlreadyBypass) {
                    stopStreamInternal(clearUsbBypassState = false, drainAntiPopSilence = false)
                }
                _routeState.value = DirectAudioRouteState(
                    isRunning = true,
                    isPaused = false,
                    isExternalUsbBypassActive = true,
                    isDirectHardware = true,
                    directRouteReason = "usb_uac2_kernel_bypass",
                    requestedSampleRate = nextRate,
                    routedSampleRate = nextRate,
                    routedFormat = if (isDop) "DOP_32_LE" else cur.routedFormat.takeIf { it != "NONE" } ?: "PCM_32BIT",
                    routedBitDepth = nextBitDepth,
                    sourceFormat = if (isDop) "DSD_DOP" else cur.sourceFormat,
                    sourceBitDepth = nextBitDepth,
                    isDop = isDop,
                    volumeGainLinear = LOCKED_DIGITAL_VOLUME_GAIN,
                    volumeDb = LOCKED_DIGITAL_VOLUME_DB,
                    eqBypassed = true,
                    routedDeviceName = resolvedName,
                    routedDeviceType = "usb_dac",
                )
            } else {
                val wasBypass = externalUsbBypassActive.getAndSet(false)
                if (wasBypass || _routeState.value.isExternalUsbBypassActive) {
                    lastLockedSampleRateHz = 0
                    lastLockedIsDop = false
                    _routeState.value = DirectAudioRouteState()
                }
            }
        }
    }

    fun startStream(config: DirectStreamConfig): DirectAudioRouteState {
        return openOrReuseStream(config, allowIdempotentReuse = true)
    }

    fun reconfigureStream(newConfig: DirectStreamConfig): DirectAudioRouteState {
        return openOrReuseStream(newConfig, allowIdempotentReuse = true)
    }

    private fun openOrReuseStream(
        config: DirectStreamConfig,
        allowIdempotentReuse: Boolean,
    ): DirectAudioRouteState {
        synchronized(stateLock) {
            if (externalUsbBypassActive.get()) {
                return _routeState.value
            }

            // P0 SAFETY INTERLOCK: Built-in Android AudioTrack / AudioFlinger (e.g. FiiO M21 AudioOut_1D)
            // has ZERO DoP (0x05/0xFA) marker detection and renders Dop32Le as full-scale static.
            // Raw DoP is strictly reserved for External USB-C UAC2 kernel-bypass (`usbfs`).
            if (config.isDop) {
                Log.e(TAG, "Blocked raw DoP stream on Built-in Android AudioTrack (${config.sampleRateHz} Hz)")
                stopStreamInternal(clearUsbBypassState = false, drainAntiPopSilence = false)
                val blocked = DirectAudioRouteState(
                    isRunning = false,
                    isDirectHardware = false,
                    directRouteReason = "dop_blocked_on_audiotrack",
                    requestedSampleRate = config.sampleRateHz,
                    routedSampleRate = 0,
                    routedFormat = config.format.wireName,
                    routedBitDepth = config.format.bitDepth,
                    sourceFormat = config.format.wireName,
                    sourceBitDepth = config.format.bitDepth,
                    isDop = true,
                    lastError = "Built-in Android AudioTrack does not decode raw DoP; use Linear-Phase DSD->PCM32",
                )
                _routeState.value = blocked
                return blocked
            }

            // Built-in non-UAC2 Android AudioTrack safety cap: cap PCM sample rates above 384 kHz
            // to their integer family ceiling (352_800 for 44.1k-family, 384_000 for 48k-family) so
            // AudioOut_1D never triggers fiioaudio 705600 -> 176400 software resampling.
            val cappedSampleRateHz = capBuiltinSampleRateHz(config.sampleRateHz)
            val effectiveConfig = if (cappedSampleRateHz != config.sampleRateHz) {
                Log.i(
                    TAG,
                    "Capping built-in AudioTrack PCM rate ${config.sampleRateHz} Hz -> $cappedSampleRateHz Hz to avoid HAL resampling",
                )
                config.copy(sampleRateHz = cappedSampleRateHz)
            } else {
                config
            }

            // Idempotent guard: prevents double-reconfigure races when both HiResPlaybackService
            // and MainActivity react to the same stream configuration event.
            // If the existing same-config track was paused or stopped (e.g. after a two-phase
            // RateSwitch auto-skip or StreamEos replay), flush/restart it in-place if healthy,
            // otherwise fall through to full reopen so playback never stalls silently!
            val existingTrack = activeTrack
            if (allowIdempotentReuse &&
                running.get() &&
                !drainInProgress.get() &&
                existingTrack != null &&
                existingTrack.state == AudioTrack.STATE_INITIALIZED &&
                activeConfig == effectiveConfig &&
                activeRequestedSampleRateHz == config.sampleRateHz &&
                _routeState.value.lastError == null
            ) {
                val existingPlayState = runCatching { existingTrack.playState }
                    .getOrDefault(AudioTrack.PLAYSTATE_STOPPED)
                if (!paused.get() && existingPlayState == AudioTrack.PLAYSTATE_PLAYING) {
                    existingTrack.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)
                    return _routeState.value
                }
                val restartedInPlace = runCatching {
                    if (existingPlayState == AudioTrack.PLAYSTATE_STOPPED) {
                        existingTrack.flush()
                        recordPostFlushOrStopBaseline(existingTrack, preBaseline = null)
                    }
                    seekBarrierActive.set(false)
                    wasPlayingBeforeSeekBarrier.set(false)
                    requestAudioFocus()
                    existingTrack.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)
                    paused.set(false)
                    flushGeneration.incrementAndGet()
                    notifyPauseMonitor()
                    existingTrack.play()
                    existingTrack.playState == AudioTrack.PLAYSTATE_PLAYING
                }.getOrDefault(false)
                if (restartedInPlace) {
                    val resumedState = _routeState.value.copy(
                        isRunning = true,
                        isPaused = false,
                        drainInProgress = false,
                        seekBarrierActive = false,
                        lastError = null,
                    )
                    _routeState.value = resumedState
                    return resumedState
                }
            }

            val prevConfig = activeConfig
            val prevSampleRate = _routeState.value.routedSampleRate.takeIf { it > 0 }
                ?: prevConfig?.sampleRateHz
                ?: lastLockedSampleRateHz
            val prevIsDop = prevConfig?.isDop ?: lastLockedIsDop
            val wasActivelyPlaying = running.get() && !paused.get() && existingTrack != null

            val isClockOrModeSwitch = prevSampleRate > 0 &&
                (prevSampleRate != effectiveConfig.sampleRateHz || prevIsDop != effectiveConfig.isDop)
            val isInitialClockLock = prevSampleRate <= 0

            val shouldDrainBeforeTeardown = wasActivelyPlaying &&
                isClockOrModeSwitch &&
                antiPopDrainEnabledAtomic.get()

            stopStreamInternal(
                clearUsbBypassState = false,
                drainAntiPopSilence = shouldDrainBeforeTeardown,
                drainReason = if (isClockOrModeSwitch) HardwareDrainReason.RateSwitch else HardwareDrainReason.StreamEos,
                resetRouteState = false,
            )

            val opened = openDirectAudioTrack(
                config = effectiveConfig,
                rawRequestedSampleRateHz = config.sampleRateHz,
            )
            if (opened == null) {
                val failed = DirectAudioRouteState(
                    isRunning = false,
                    isDirectHardware = false,
                    directRouteReason = "open_failed",
                    requestedSampleRate = config.sampleRateHz,
                    routedSampleRate = 0,
                    routedFormat = effectiveConfig.format.wireName,
                    routedBitDepth = effectiveConfig.format.bitDepth,
                    sourceFormat = effectiveConfig.format.wireName,
                    sourceBitDepth = effectiveConfig.format.bitDepth,
                    isDop = effectiveConfig.isDop,
                    lastError = if (effectiveConfig.isDop) {
                        "Hardware HAL rejected 32-bit direct DoP at ${effectiveConfig.sampleRateHz} Hz"
                    } else {
                        "Failed to open Direct PCM AudioTrack at ${effectiveConfig.sampleRateHz} Hz"
                    },
                )
                _routeState.value = failed
                return failed
            }

            val track = opened.track
            val targetFormat = opened.targetFormat
            val sourceFormat = effectiveConfig.format

            // REDLINE #0: Lock digital volume permanently to 1.0f (0.0 dB)
            track.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)
            requestAudioFocus()

            activeTrack = track
            activeConfig = effectiveConfig
            activeRequestedSampleRateHz = config.sampleRateHz
            activeTargetFormat = targetFormat
            activeChannelMask = opened.channelMask
            activeAttributes = opened.attributes
            activeVendorFlagApplied = opened.vendorFlagApplied
            activeDirectFellBackToMixer = opened.directAttemptFellBackToMixer
            activeApi34BitPerfect = opened.api34BitPerfectActive
            activeApi34BitPerfectDevice = opened.api34BitPerfectDevice
            activePromotedFrom16Bit = opened.promotedFrom16Bit
            val actualBufFrames = runCatching { track.bufferSizeInFrames.toLong() }
                .getOrDefault(0L)
                .takeIf { it > 0L }
                ?: (opened.bufferSizeInBytes.toLong() / opened.targetFrameSize.toLong()).coerceAtLeast(1L)
            activeBufferSizeInBytes.set(opened.bufferSizeInBytes)
            activeBufferFrames.set(actualBufFrames)
            flushFrameOffset.set(0L)
            flushBaselineNanoTime.set(System.nanoTime())
            lastProjectedHwFrames.set(0L)
            needsTimestampCalibration.set(true)
            pendingDrainTicket.set(null)
            activeDrainTicket.set(null)
            drainInProgress.set(false)
            seekBarrierActive.set(false)
            wasPlayingBeforeSeekBarrier.set(false)
            resetFrameCounters.set(false)
            lastFramesWritten.set(0L)
            lastReportedLatencyNs.set(0L)
            telemetryFramesWritten.set(0L)
            telemetryTimestampValid.set(false)
            telemetryTimestampFramePos.set(0L)
            telemetryTimestampNanoTime.set(0L)
            telemetryLatencyNs.set(0L)
            paused.set(false)
            running.set(true)
            flushGeneration.incrementAndGet()
            notifyPauseMonitor()

            val routedDev = runCatching { track.routedDevice }.getOrNull()
            val actualSampleRate = track.sampleRate
            val (effectiveDirect, effectiveReason) = evaluateTrackRouteHonesty(
                rawRequestedSampleRateHz = config.sampleRateHz,
                configuredSampleRateHz = effectiveConfig.sampleRateHz,
                actualTrackSampleRateHz = actualSampleRate,
                targetFormat = targetFormat,
                channelMask = opened.channelMask,
                attributes = opened.attributes,
                routedDevice = routedDev,
                performanceMode = runCatching { track.performanceMode }.getOrDefault(AudioTrack.PERFORMANCE_MODE_NONE),
                bluetoothRouteActive = isBluetoothCurrentlyActive(audioManager),
                directAttemptFellBackToMixer = opened.directAttemptFellBackToMixer,
                vendorFlagApplied = opened.vendorFlagApplied,
                api34BitPerfectActive = opened.api34BitPerfectActive,
                promotedFrom16Bit = opened.promotedFrom16Bit,
            )
            val devType = resolveDeviceCategory(routedDev, isDirectHardware = effectiveDirect)
            val devName = resolveDeviceName(routedDev, isDirectHardware = effectiveDirect)

            val needDacLockPreamble = (isInitialClockLock || isClockOrModeSwitch) &&
                dacLockDelayMsAtomic.get() > 0
            val preambleBytes = if (needDacLockPreamble) {
                buildHardwareSilenceBytes(
                    sampleRateHz = actualSampleRate,
                    channelCount = effectiveConfig.channelCount,
                    targetFormat = targetFormat,
                    isDop = effectiveConfig.isDop,
                    durationMs = dacLockDelayMsAtomic.get(),
                    evenFrameCountForDop = true,
                )
            } else {
                null
            }

            lastLockedSampleRateHz = actualSampleRate
            lastLockedIsDop = effectiveConfig.isDop

            val initialState = DirectAudioRouteState(
                isRunning = true,
                isPaused = false,
                isExternalUsbBypassActive = false,
                isDirectHardware = effectiveDirect,
                directRouteReason = effectiveReason,
                requestedSampleRate = config.sampleRateHz,
                routedSampleRate = actualSampleRate,
                routedFormat = targetFormat.wireName,
                routedBitDepth = targetFormat.bitDepth,
                channelCount = effectiveConfig.channelCount,
                isDop = effectiveConfig.isDop,
                volumeGainLinear = LOCKED_DIGITAL_VOLUME_GAIN,
                volumeDb = LOCKED_DIGITAL_VOLUME_DB,
                eqBypassed = true,
                routedDeviceName = devName,
                routedDeviceType = devType,
                sourceFormat = sourceFormat.wireName,
                sourceBitDepth = sourceFormat.bitDepth,
                bitDepthPromoted = opened.bitDepthPromoted,
            )
            _routeState.value = initialState

            try {
                track.play()
            } catch (t: Throwable) {
                Log.e(TAG, "AudioTrack.play() failed", t)
                stopStreamInternal(clearUsbBypassState = false, drainAntiPopSilence = false)
                val errState = initialState.copy(
                    isRunning = false,
                    lastError = t.message ?: "AudioTrack.play failed",
                )
                _routeState.value = errState
                return errState
            }

            val channels = effectiveConfig.channelCount.coerceIn(1, 2)
            val pumpThread = Thread(
                {
                    runUrgentAudioLoop(
                        track = track,
                        channels = channels,
                        sourceFormat = sourceFormat,
                        targetFormat = targetFormat,
                        preambleSilenceBytes = preambleBytes,
                    )
                },
                "HiRes-DirectAudio-${effectiveConfig.sampleRateHz}",
            ).apply {
                isDaemon = true
                start()
            }
            audioThread = pumpThread
            return initialState
        }
    }

    fun pauseStream() {
        val stolenTickets: List<DrainTicket>
        synchronized(stateLock) {
            if (!running.get()) {
                stolenTickets = stealPendingAndActiveDrainTickets()
            } else {
                stolenTickets = stealPendingAndActiveDrainTickets()
                wasPlayingBeforeSeekBarrier.set(false)
                val alreadyPaused = paused.getAndSet(true)
                notifyPauseMonitor()
                runCatching {
                    val track = activeTrack
                    if (track != null && track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                        track.pause()
                    }
                }
                if (!alreadyPaused || !_routeState.value.isPaused || _routeState.value.drainInProgress) {
                    _routeState.value = _routeState.value.copy(isPaused = true, drainInProgress = false)
                }
            }
        }
        for (ticket in stolenTickets) {
            completeDrainTicketAsync(ticket)
        }
    }

    /**
     * Emergency sub-millisecond anti-speaker-blast unplug pause:
     * Halts the `-19` writer loop BEFORE waiting on [stateLock], immediately pauses AND flushes
     * any buffered `0.0 dB` full-scale PCM frames sitting in AudioFlinger's shared cblk buffer so
     * zero samples can leak to the built-in loudspeaker during headphone/USB route teardown, and
     * acknowledges any pending two-phase drain ticket so `hires-audio-loader` never stalls.
     */
    fun pauseForUnplugSafety() {
        if (running.get()) {
            paused.set(true)
            flushGeneration.incrementAndGet()
            notifyPauseMonitor()
            activeTrack?.let { fastTrack ->
                runCatching {
                    if (fastTrack.playState == AudioTrack.PLAYSTATE_PLAYING) {
                        fastTrack.pause()
                    }
                }
            }
        }
        val stolenTickets: List<DrainTicket>
        synchronized(stateLock) {
            stolenTickets = stealPendingAndActiveDrainTickets()
            if (running.get()) {
                wasPlayingBeforeSeekBarrier.set(false)
                paused.set(true)
                notifyPauseMonitor()
                val track = activeTrack
                if (track != null) {
                    runCatching {
                        if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                            track.pause()
                        }
                    }
                    val afterPauseBaseline = capturePausedHardwareFramePosition(track)
                    runCatching { track.flush() }
                    recordPostFlushOrStopBaseline(track, preBaseline = afterPauseBaseline)
                }
                _routeState.value = _routeState.value.copy(
                    isPaused = true,
                    drainInProgress = false,
                    hardwareLatencyNs = 0L,
                )
            }
        }
        for (ticket in stolenTickets) {
            completeDrainTicketAsync(ticket)
        }
    }

    fun resumeStream() {
        val stolenTickets: List<DrainTicket>
        synchronized(stateLock) {
            stolenTickets = stealPendingAndActiveDrainTickets()
            if (!running.get() || externalUsbBypassActive.get()) {
                // Fall through outside lock to ack any stale tickets
            } else {
                val track = activeTrack
                if (track != null && track.state == AudioTrack.STATE_INITIALIZED) {
                    val wasStopped = runCatching {
                        track.playState == AudioTrack.PLAYSTATE_STOPPED
                    }.getOrDefault(false)
                    if (wasStopped) {
                        runCatching { track.flush() }
                        recordPostFlushOrStopBaseline(track, preBaseline = null)
                    }
                    seekBarrierActive.set(false)
                    wasPlayingBeforeSeekBarrier.set(false)
                    requestAudioFocus()
                    track.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)
                    paused.set(false)
                    notifyPauseMonitor()
                    runCatching {
                        if (track.playState != AudioTrack.PLAYSTATE_PLAYING) {
                            track.play()
                        }
                    }
                    if (_routeState.value.isPaused || _routeState.value.drainInProgress) {
                        _routeState.value = _routeState.value.copy(isPaused = false, drainInProgress = false)
                    }
                }
            }
        }
        for (ticket in stolenTickets) {
            completeDrainTicketAsync(ticket)
        }
    }

    /**
     * Phase 1 of the atomic seek barrier: immediately blocks the `-19` writer thread from
     * pulling or pushing stale pre-seek ring bytes and pauses `AudioTrack` to unblock any
     * in-flight `WRITE_BLOCKING` call cleanly. Must be paired with [endSeekBarrierAndFlush].
     */
    fun beginSeekBarrier() {
        val stolenTickets: List<DrainTicket>
        synchronized(stateLock) {
            val wasAlreadyActive = seekBarrierActive.getAndSet(true)
            flushGeneration.incrementAndGet()
            stolenTickets = stealPendingAndActiveDrainTickets()
            notifyPauseMonitor()
            if (!wasAlreadyActive) {
                val track = activeTrack
                val wasPlaying = running.get() && !paused.get() &&
                    track != null && track.playState == AudioTrack.PLAYSTATE_PLAYING
                wasPlayingBeforeSeekBarrier.set(wasPlaying)
                if (track != null && track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    runCatching { track.pause() }
                }
                _routeState.value = _routeState.value.copy(seekBarrierActive = true, drainInProgress = false)
            }
        }
        for (ticket in stolenTickets) {
            completeDrainTicketAsync(ticket)
        }
    }

    /**
     * Phase 2 of the atomic seek barrier: waits briefly for any in-flight pull/write to exit,
     * flushes `AudioTrack`, resets frame/latency counters (since `AudioTrack.flush()` resets
     * `playbackHeadPosition` to 0), resumes playback if it was playing before the barrier,
     * and releases `seekBarrierActive`.
     */
    fun endSeekBarrierAndFlush() {
        val stolenTickets: List<DrainTicket>
        synchronized(stateLock) {
            flushGeneration.incrementAndGet()
            stolenTickets = stealPendingAndActiveDrainTickets()

            // Wait briefly for the `-19` writer thread to leave any active pull/write section
            val waitDeadlineMs = SystemClock.elapsedRealtime() + SEEK_BARRIER_EXIT_WAIT_MS
            while (writerInCriticalIo.get() && SystemClock.elapsedRealtime() < waitDeadlineMs) {
                try {
                    Thread.sleep(2L)
                } catch (_: InterruptedException) {
                    break
                }
            }

            val track = activeTrack
            val shouldResume = running.get() && !paused.get() &&
                (wasPlayingBeforeSeekBarrier.getAndSet(false) ||
                    (track != null && track.playState == AudioTrack.PLAYSTATE_PLAYING))

            if (track != null) {
                runCatching {
                    if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                        track.pause()
                    }
                }
                val afterPauseBaseline = capturePausedHardwareFramePosition(track)
                runCatching { track.flush() }
                recordPostFlushOrStopBaseline(track, preBaseline = afterPauseBaseline)
                if (shouldResume) {
                    track.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)
                    runCatching { track.play() }
                }
            } else {
                wasPlayingBeforeSeekBarrier.set(false)
            }

            seekBarrierActive.set(false)
            notifyPauseMonitor()
            _routeState.value = _routeState.value.copy(
                seekBarrierActive = false,
                hardwareLatencyNs = 0L,
                framesPlayed = 0L,
                drainInProgress = false,
            )
        }
        for (ticket in stolenTickets) {
            completeDrainTicketAsync(ticket)
        }
    }

    /**
     * Requests a two-phase hardware tail drain handshake from the `-19` writer thread.
     * Writes `45ms` format-aware zero frames, calls `track.stop()` (NOT `pause(); flush()`),
     * polls `playbackHeadPosition` (32-bit wrap-safe, dynamic `(bufferedMs + 300ms).coerceIn(650ms, 2500ms)`
     * timeout) until the DAC finishes playing the tail, and then invokes [completeHardwareDrain].
     *
     * Guarantees deterministic, bounded single-shot completion even if paused, seeked, interrupted
     * by AudioFocus, or stopped mid-drain, so Rust `hires-audio-loader` never hangs.
     */
    fun requestHardwareDrain(reason: HardwareDrainReason) {
        val freshTicket = DrainTicket(reason)
        var supersededPending: DrainTicket? = null
        val shouldCompleteImmediately = synchronized(stateLock) {
            val track = activeTrack
            val pump = audioThread
            if (!running.get() || paused.get() || seekBarrierActive.get() || externalUsbBypassActive.get() ||
                track == null || track.state != AudioTrack.STATE_INITIALIZED ||
                track.playState != AudioTrack.PLAYSTATE_PLAYING ||
                pump == null || !pump.isAlive
            ) {
                true
            } else {
                supersededPending = pendingDrainTicket.getAndSet(freshTicket)
                notifyPauseMonitor()
                false
            }
        }
        supersededPending?.let { completeDrainTicketAsync(it) }
        if (shouldCompleteImmediately) {
            completeDrainTicketAsync(freshTicket, drainedFrames = 0L, elapsedMs = 0L)
        }
    }

    /**
     * Finalizes the two-phase hardware drain handshake back to Wave 2 / Rust.
     * Invokes `onHardwareDrainCompleted` (or dynamic listener) if registered; otherwise
     * falls back to `NativeBridge.invokeSafe("audio_complete_hardware_drain", ...)`
     * so Wave 1/Wave 2 stay strictly single-shot with zero duplicate acknowledgements.
     */
    fun completeHardwareDrain(
        reason: HardwareDrainReason,
        drainedFrames: Long = 0L,
        elapsedMs: Long = 0L,
    ) {
        val listener = hardwareDrainCompletedListener ?: onHardwareDrainCompleted
        if (listener != null) {
            runCatching { listener.invoke(reason) }
                .onFailure { err -> Log.w(TAG, "onHardwareDrainCompleted error ($reason): ${err.message}") }
            return
        }
        if (NativeBridge.isInitialized()) {
            runCatching {
                val payload = JSONObject()
                    .put("reason", reason.wireName)
                    .put("drainedFrames", drainedFrames)
                    .put("elapsedMs", elapsedMs)
                    .toString()
                NativeBridge.invokeSafe(CMD_COMPLETE_HARDWARE_DRAIN, payload)
            }.onFailure { err ->
                Log.w(TAG, "$CMD_COMPLETE_HARDWARE_DRAIN fallback failed: ${err.message}")
            }
        }
    }

    fun flushStream() {
        beginSeekBarrier()
        endSeekBarrierAndFlush()
    }

    /** Public seek-flush entry point ensuring zero stale pre-seek PCM/DoP frames remain buffered. */
    fun flushForSeek() {
        beginSeekBarrier()
        endSeekBarrierAndFlush()
    }

    fun stopStream() {
        synchronized(stateLock) {
            lastLockedSampleRateHz = 0
            lastLockedIsDop = false
            stopStreamInternal(clearUsbBypassState = true, drainAntiPopSilence = false)
        }
    }

    fun release() {
        stopStream()
    }

    private fun stopStreamInternal(
        clearUsbBypassState: Boolean,
        drainAntiPopSilence: Boolean,
        drainReason: HardwareDrainReason = HardwareDrainReason.RateSwitch,
        resetRouteState: Boolean = true,
    ) {
        val wasPlaying = running.get() && !paused.get()
        val prevCfg = activeConfig
        val prevTargetFmt = activeTargetFormat
        val prevAttrs = activeAttributes
        val prevApi34Device = activeApi34BitPerfectDevice
        val framesWrittenSnapshot = lastFramesWritten.get()

        running.set(false)
        paused.set(false)
        seekBarrierActive.set(false)
        wasPlayingBeforeSeekBarrier.set(false)
        val stolenTickets = stealPendingAndActiveDrainTickets()
        flushGeneration.incrementAndGet()
        notifyPauseMonitor()

        val track = activeTrack
        activeTrack = null
        activeConfig = null
        activeRequestedSampleRateHz = 0
        activeTargetFormat = null
        activeAttributes = null
        activeVendorFlagApplied = false
        activeDirectFellBackToMixer = false
        activeApi34BitPerfect = false
        activeApi34BitPerfectDevice = null
        activePromotedFrom16Bit = false

        val thread = audioThread
        audioThread = null

        var drainedCleanly = false
        if (drainAntiPopSilence && wasPlaying && track != null && prevCfg != null && prevTargetFmt != null) {
            // Allow in-flight write to exit cleanly before appending 45ms anti-pop silence
            if (thread != null && thread !== Thread.currentThread()) {
                runCatching { thread.join(85L) }
                if (thread.isAlive) {
                    thread.interrupt()
                    runCatching { thread.join(140L) }
                }
            }
            val effectiveDrainReason = stolenTickets.lastOrNull()?.reason ?: drainReason
            val outcome = drainTrackTailAndWait(
                track = track,
                sampleRateHz = track.sampleRate.takeIf { it > 0 } ?: prevCfg.sampleRateHz,
                channelCount = prevCfg.channelCount,
                targetFormat = prevTargetFmt,
                isDop = prevCfg.isDop,
                baseFramesWritten = maxOf(framesWrittenSnapshot, lastFramesWritten.get()),
                reason = effectiveDrainReason,
                abortCheck = { seekBarrierActive.get() || Thread.currentThread().isInterrupted },
            )
            drainedCleanly = !outcome.aborted
            if (stolenTickets.isNotEmpty()) {
                for (ticket in stolenTickets) {
                    completeDrainTicketAsync(ticket, outcome.drainedFrames, outcome.elapsedMs)
                }
            } else if (drainedCleanly) {
                drainAckExecutor.execute {
                    completeHardwareDrain(effectiveDrainReason, outcome.drainedFrames, outcome.elapsedMs)
                }
            }
        } else {
            for (ticket in stolenTickets) {
                completeDrainTicketAsync(ticket)
            }
        }

        // Only pause & flush immediately when we did NOT perform a two-phase hardware tail drain
        if (track != null && !drainedCleanly) {
            runCatching { track.pause() }
            runCatching { track.flush() }
        }

        if (thread != null && thread !== Thread.currentThread() && thread.isAlive) {
            thread.interrupt()
            notifyPauseMonitor()
            runCatching { thread.join(300L) }
        }

        if (track != null) {
            if (!drainedCleanly) {
                runCatching { track.stop() }
            }
            runCatching { track.release() }
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
            prevAttrs != null &&
            prevApi34Device != null
        ) {
            clearApi34BitPerfectMixer(prevAttrs, prevApi34Device)
        }

        drainInProgress.set(false)
        activeBufferSizeInBytes.set(0)
        activeBufferFrames.set(0L)
        flushFrameOffset.set(0L)
        flushBaselineNanoTime.set(0L)
        lastProjectedHwFrames.set(0L)
        needsTimestampCalibration.set(false)
        lastFramesWritten.set(0L)
        lastReportedLatencyNs.set(0L)
        pendingObserverLatencyNs.set(0L)
        latencyObserverDispatchPending.set(false)
        telemetryDispatchPending.set(false)
        mainHandler?.removeCallbacks(dispatchLatencyObserverRunnable)
        mainHandler?.removeCallbacks(dispatchTelemetryRunnable)
        NativeBridge.updateHardwareLatencyNsSafe(0L)
        if (clearUsbBypassState || !externalUsbBypassActive.get()) {
            abandonAudioFocus()
        }

        if (clearUsbBypassState || !externalUsbBypassActive.get()) {
            externalUsbBypassActive.set(false)
            if (resetRouteState) {
                _routeState.value = DirectAudioRouteState()
            }
        }
    }

    private data class DrainOutcome(
        val drainedFrames: Long,
        val elapsedMs: Long,
        val aborted: Boolean,
    )

    /**
     * Two-phase hardware tail drain:
     * 1. Writes `45ms` format-aware digital zero frames.
     * 2. Calls `track.stop()` (NOT `track.pause(); track.flush()`!).
     * 3. Polls `track.playbackHeadPosition` (32-bit unsigned wrap-safe) with a dynamic timeout
     *    `(bufferedMs + 300L).coerceIn(650L, 2500L)` computed from actual unplayed frames /
     *    `bufferSizeInBytes` so `DEEP_BUFFER` outputs never truncate the end of a track on
     *    cross-sample-rate switches (`RateSwitch`).
     */
    private fun drainTrackTailAndWait(
        track: AudioTrack,
        sampleRateHz: Int,
        channelCount: Int,
        targetFormat: OutputPcmFormat,
        isDop: Boolean,
        baseFramesWritten: Long,
        reason: HardwareDrainReason,
        abortCheck: () -> Boolean,
    ): DrainOutcome {
        if (sampleRateHz <= 0 || track.state != AudioTrack.STATE_INITIALIZED) {
            return DrainOutcome(0L, 0L, aborted = false)
        }
        val startMs = SystemClock.elapsedRealtime()
        val drainFlushGen = flushGeneration.get()
        var trackStopped = false
        drainInProgress.set(true)
        updateDrainRouteStateIfCurrent(
            track = track,
            expectedFlushGen = drainFlushGen,
            inProgress = true,
            reasonWire = reason.wireName,
        )
        return try {
            val frameSize = (channelCount.coerceIn(1, 2) * targetFormat.bytesPerSample).coerceAtLeast(2)
            var silenceFrames = 0L

            if (antiPopDrainEnabledAtomic.get() &&
                track.state == AudioTrack.STATE_INITIALIZED &&
                track.playState == AudioTrack.PLAYSTATE_PLAYING &&
                !abortCheck()
            ) {
                if (!isDop) {
                    // Zero-allocation PCM digital zero drain via isolated drainDirectBuffer
                    val totalSilenceFrames = ((sampleRateHz.toLong() * ANTI_POP_DRAIN_MS.toLong()) / 1000L)
                        .toInt()
                        .coerceAtLeast(2)
                    var bytesLeft = totalSilenceFrames * frameSize
                    val chunkCap = (PROMOTED_BUFFER_CAPACITY_BYTES / frameSize) * frameSize
                    while (bytesLeft > 0 && !abortCheck() && track.state == AudioTrack.STATE_INITIALIZED) {
                        val chunkBytes = minOf(bytesLeft, chunkCap)
                        drainDirectBuffer.clear()
                        drainDirectBuffer.put(zeroScratchBytes, 0, chunkBytes)
                        drainDirectBuffer.flip()
                        var rem = chunkBytes
                        while (rem > 0 && !abortCheck() && track.state == AudioTrack.STATE_INITIALIZED) {
                            val w = try {
                                track.write(drainDirectBuffer, rem, AudioTrack.WRITE_BLOCKING)
                            } catch (_: Throwable) {
                                AudioTrack.ERROR_INVALID_OPERATION
                            }
                            if (w > 0) {
                                rem -= w
                                bytesLeft -= w
                                silenceFrames += (w / frameSize)
                            } else {
                                bytesLeft = 0
                                break
                            }
                        }
                    }
                } else {
                    val silence = buildHardwareSilenceBytes(
                        sampleRateHz = sampleRateHz,
                        channelCount = channelCount,
                        targetFormat = targetFormat,
                        isDop = true,
                        durationMs = ANTI_POP_DRAIN_MS,
                        evenFrameCountForDop = true,
                    )
                    if (silence.isNotEmpty()) {
                        var offset = 0
                        val chunkCap = (PROMOTED_BUFFER_CAPACITY_BYTES / frameSize) * frameSize
                        while (offset < silence.size && !abortCheck() && track.state == AudioTrack.STATE_INITIALIZED) {
                            val chunkBytes = minOf(silence.size - offset, chunkCap)
                            drainDirectBuffer.clear()
                            drainDirectBuffer.put(silence, offset, chunkBytes)
                            drainDirectBuffer.flip()
                            var rem = chunkBytes
                            while (rem > 0 && !abortCheck() && track.state == AudioTrack.STATE_INITIALIZED) {
                                val w = try {
                                    track.write(drainDirectBuffer, rem, AudioTrack.WRITE_BLOCKING)
                                } catch (_: Throwable) {
                                    AudioTrack.ERROR_INVALID_OPERATION
                                }
                                if (w > 0) {
                                    rem -= w
                                    silenceFrames += (w / frameSize)
                                } else {
                                    offset = silence.size
                                    break
                                }
                            }
                            offset += chunkBytes
                        }
                    }
                }
            }

            if (abortCheck() || track.state != AudioTrack.STATE_INITIALIZED) {
                return DrainOutcome(0L, (SystemClock.elapsedRealtime() - startMs).coerceAtLeast(0L), aborted = abortCheck())
            }

            // Capture head position before stop() so wrap tracking anchors cleanly
            val initialRawHead = try {
                track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
            } catch (_: Throwable) {
                0L
            }

            // Resolve actual AudioTrack buffer size in frames & bytes for dynamic DEEP_BUFFER drain sizing
            val actualBufferFrames = try {
                track.bufferSizeInFrames.toLong()
            } catch (_: Throwable) {
                0L
            }.takeIf { it > 0L }
                ?: activeBufferFrames.get().takeIf { it > 0L }
                ?: (activeBufferSizeInBytes.get().toLong() / frameSize.toLong()).coerceAtLeast(0L)
            val bufferSizeInBytes = if (actualBufferFrames > 0L) {
                actualBufferFrames * frameSize.toLong()
            } else {
                activeBufferSizeInBytes.get().toLong().coerceAtLeast(0L)
            }

            // CRITICAL: Call track.stop() — NEVER track.pause(); track.flush() — so AudioTrack
            // plays out its buffered tail + 45ms anti-pop zeros through the DAC hardware!
            try {
                track.stop()
                trackStopped = true
            } catch (_: Throwable) {
                return DrainOutcome(0L, (SystemClock.elapsedRealtime() - startMs).coerceAtLeast(0L), aborted = false)
            }

            val targetTotalFrames = baseFramesWritten + silenceFrames
            val maxValidRemainingFrames = if (actualBufferFrames > 0L) {
                actualBufferFrames + silenceFrames + (sampleRateHz.toLong() / 2L)
            } else {
                sampleRateHz.toLong() * 3L
            }
            val wrappedUnplayedDiff = ((targetTotalFrames and 0xFFFF_FFFFL) - initialRawHead) and 0xFFFF_FFFFL
            val rawUnplayedFrames = when {
                targetTotalFrames in initialRawHead..0xFFFF_FFFFL -> targetTotalFrames - initialRawHead
                targetTotalFrames > 0xFFFF_FFFFL && wrappedUnplayedDiff <= maxValidRemainingFrames -> wrappedUnplayedDiff
                else -> -1L
            }
            val remainingFramesGuess = when {
                rawUnplayedFrames in 1L..maxValidRemainingFrames -> rawUnplayedFrames
                rawUnplayedFrames == 0L -> silenceFrames
                actualBufferFrames > 0L ->
                    minOf(targetTotalFrames.coerceAtLeast(silenceFrames), actualBufferFrames)
                        .coerceAtLeast(silenceFrames)
                else -> silenceFrames + ((sampleRateHz.toLong() * DEFAULT_ESTIMATED_TAIL_MS) / 1000L)
            }

            // Compute actual buffered duration from (framesWritten - playedFrames) / bufferSizeInBytes
            val safeRateHz = sampleRateHz.coerceAtLeast(1).toLong()
            val bytesPerSecond = safeRateHz * frameSize.toLong().coerceAtLeast(1L)
            val bufferDurationMs = if (bufferSizeInBytes > 0L && bytesPerSecond > 0L) {
                (bufferSizeInBytes * 1000L) / bytesPerSecond
            } else {
                0L
            }
            val unplayedMs = (remainingFramesGuess * 1000L) / safeRateHz
            val lastCalibratedLatencyMs = (lastReportedLatencyNs.get() / 1_000_000L)
                .coerceIn(0L, MAX_HARDWARE_DRAIN_TIMEOUT_MS)
            val bufferedMs = when {
                rawUnplayedFrames in 1L..maxValidRemainingFrames ->
                    maxOf(
                        unplayedMs,
                        if (bufferDurationMs > 0L) {
                            minOf(lastCalibratedLatencyMs, bufferDurationMs + ANTI_POP_DRAIN_MS)
                        } else {
                            lastCalibratedLatencyMs
                        },
                    )
                rawUnplayedFrames == 0L ->
                    maxOf(
                        unplayedMs,
                        if (bufferDurationMs > 0L) minOf(lastCalibratedLatencyMs, bufferDurationMs) else 0L,
                    )
                bufferDurationMs > 0L -> {
                    val writtenDurationMs =
                        (targetTotalFrames.coerceAtLeast(silenceFrames) * 1000L) / safeRateHz
                    minOf(bufferDurationMs, writtenDurationMs).coerceAtLeast(unplayedMs)
                }
                else -> unplayedMs
            }

            val drainTimeoutMs = (bufferedMs + HARDWARE_DRAIN_MARGIN_MS).coerceIn(
                MIN_HARDWARE_DRAIN_TIMEOUT_MS,
                MAX_HARDWARE_DRAIN_TIMEOUT_MS,
            )
            // Guarantee ultra-short (< 100ms) sub-DMA-period tracks and HALs that freeze/zero
            // playbackHeadPosition on stop() play out their tail reverb without premature clipping,
            // while remaining deterministically bounded (<= 400ms stall ceiling).
            val shortTailFloorMs = (unplayedMs + HARDWARE_DRAIN_POLL_MS * 2L)
                .coerceIn(0L, MAX_FROZEN_HEAD_TAIL_WAIT_MS)
            val stallTimeoutMs = maxOf(bufferedMs / 3L, shortTailFloorMs).coerceIn(
                HARDWARE_DRAIN_STALL_TIMEOUT_MS,
                MAX_HARDWARE_DRAIN_STALL_TIMEOUT_MS,
            )
            // Maximum plausible forward head advance per poll window (2s of frames) so a HAL
            // reset-to-zero after > 0x8000_0000L frames (~93 min @ 384 kHz) is never treated as a 2.1B-frame wrap!
            val maxPlausibleStepFrames = (safeRateHz * 2L).coerceAtLeast(65_536L)

            var unwrappedDelta = 0L
            var prevRawHead = initialRawHead
            val pollStartMs = SystemClock.elapsedRealtime()
            var lastAdvanceMs = pollStartMs
            val deadlineMs = pollStartMs + drainTimeoutMs

            while (!abortCheck()) {
                if (track.state != AudioTrack.STATE_INITIALIZED) {
                    break
                }
                val nowMs = SystemClock.elapsedRealtime()
                if (nowMs >= deadlineMs) break

                val curRawHead = try {
                    track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                } catch (_: Throwable) {
                    break
                }

                val step = (curRawHead - prevRawHead) and 0xFFFF_FFFFL
                // Handle HAL reset-to-zero once stopped (never treat as a 4B-frame wrap jump!)
                if (curRawHead == 0L && prevRawHead > 0L && step > maxPlausibleStepFrames) {
                    if (unwrappedDelta > 0L || (nowMs - pollStartMs) >= shortTailFloorMs) {
                        break
                    }
                } else if (step in 1L..maxPlausibleStepFrames) {
                    unwrappedDelta += step
                    prevRawHead = curRawHead
                    lastAdvanceMs = nowMs
                }

                if (unwrappedDelta >= remainingFramesGuess) {
                    break
                }

                val playStateNow = try {
                    track.playState
                } catch (_: Throwable) {
                    AudioTrack.PLAYSTATE_STOPPED
                }
                if (playStateNow == AudioTrack.PLAYSTATE_STOPPED &&
                    unwrappedDelta > 0L &&
                    step == 0L &&
                    (nowMs - lastAdvanceMs) >= HARDWARE_DRAIN_POLL_MS * 2L
                ) {
                    break
                }

                if (nowMs - lastAdvanceMs >= stallTimeoutMs) {
                    break
                }

                try {
                    Thread.sleep(HARDWARE_DRAIN_POLL_MS)
                } catch (_: InterruptedException) {
                    return DrainOutcome(unwrappedDelta, (SystemClock.elapsedRealtime() - startMs).coerceAtLeast(0L), aborted = true)
                }
            }

            val elapsedMs = (SystemClock.elapsedRealtime() - startMs).coerceAtLeast(0L)
            val aborted = abortCheck()
            DrainOutcome(unwrappedDelta, elapsedMs, aborted = aborted)
        } finally {
            if (trackStopped) {
                recordPostFlushOrStopBaseline(track, preBaseline = null)
            }
            drainInProgress.set(false)
            updateDrainRouteStateIfCurrent(
                track = track,
                expectedFlushGen = drainFlushGen,
                inProgress = false,
                reasonWire = reason.wireName,
            )
        }
    }

    /**
     * Atomically updates `_routeState` for drain transitions ONLY when [track] is still the live
     * [activeTrack] and [flushGeneration] still matches [expectedFlushGen], preventing delayed
     * main-thread lambdas from clobbering a newly reconfigured stream's `_routeState`.
     */
    private fun updateDrainRouteStateIfCurrent(
        track: AudioTrack,
        expectedFlushGen: Long,
        inProgress: Boolean,
        reasonWire: String,
        markPaused: Boolean = false,
    ) {
        if (activeTrack !== track || flushGeneration.get() != expectedFlushGen) {
            return
        }
        val cur = _routeState.value
        if (!cur.isRunning || cur.isExternalUsbBypassActive) {
            return
        }
        if (activeTrack !== track || flushGeneration.get() != expectedFlushGen) {
            return
        }
        _routeState.value = cur.copy(
            isPaused = if (markPaused) true else cur.isPaused,
            drainInProgress = inProgress,
            lastDrainReason = reasonWire,
        )
    }

    private fun runUrgentAudioLoop(
        track: AudioTrack,
        channels: Int,
        sourceFormat: OutputPcmFormat,
        targetFormat: OutputPcmFormat,
        preambleSilenceBytes: ByteArray?,
    ) {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (t: Throwable) {
            Log.w(TAG, "Unable to set THREAD_PRIORITY_URGENT_AUDIO (-19)", t)
        }

        val sourceFrameSize = (channels * sourceFormat.bytesPerSample).coerceAtLeast(2)
        val targetFrameSize = (channels * targetFormat.bytesPerSample).coerceAtLeast(2)
        val alignedMaxPull = (DIRECT_BUFFER_CAPACITY_BYTES / sourceFrameSize) * sourceFrameSize
        val sampleRateHz = track.sampleRate.coerceAtLeast(1)
        // Screen-on pull slice (~1/60 s) so the native level meter refreshes at display rate.
        // Frame-aligned and rounded down to an even frame count (DoP needs frame pairs);
        // never exceeds the full-size aligned pull. Byte content is untouched.
        val sliceFrames = (maxOf(256, sampleRateHz / 60)) and 1.inv()
        val screenOnMaxPull = minOf(alignedMaxPull, sliceFrames * sourceFrameSize)
            .coerceAtLeast(sourceFrameSize * 2)
            .coerceAtMost(alignedMaxPull)
        var screenInteractiveCached = true
        var screenInteractiveCheckedMs = 0L
        var framesWritten = 0L
        var lastTelemetryMs = 0L
        var lastLatencyPushMs = 0L
        var lastLatencyObserverPostMs = 0L

        try {
            // Write `dacLockDelayMs` silence preamble upon hardware sample-rate clock change
            // before pulling the very first real track payload frame.
            if (preambleSilenceBytes != null && preambleSilenceBytes.isNotEmpty()) {
                val startFlushGen = flushGeneration.get()
                var offset = 0
                val chunkCap = (PROMOTED_BUFFER_CAPACITY_BYTES / targetFrameSize) * targetFrameSize
                while (offset < preambleSilenceBytes.size &&
                    running.get() &&
                    !Thread.currentThread().isInterrupted &&
                    !seekBarrierActive.get() &&
                    flushGeneration.get() == startFlushGen
                ) {
                    if (paused.get()) {
                        break
                    }
                    val chunkLen = minOf(chunkCap, preambleSilenceBytes.size - offset)
                    promotedDirectBuffer.clear()
                    promotedDirectBuffer.put(preambleSilenceBytes, offset, chunkLen)
                    promotedDirectBuffer.flip()

                    var rem = chunkLen
                    writerInCriticalIo.set(true)
                    try {
                        while (rem > 0 &&
                            running.get() &&
                            !paused.get() &&
                            !seekBarrierActive.get() &&
                            flushGeneration.get() == startFlushGen
                        ) {
                            val w = try {
                                track.write(promotedDirectBuffer, rem, AudioTrack.WRITE_BLOCKING)
                            } catch (_: Throwable) {
                                AudioTrack.ERROR_INVALID_OPERATION
                            }
                            if (w > 0) {
                                rem -= w
                                framesWritten += (w / targetFrameSize)
                                lastFramesWritten.set(framesWritten)
                            } else if (w == AudioTrack.ERROR_DEAD_OBJECT) {
                                handleDeadAudioTrack(track)
                                return
                            } else {
                                break
                            }
                        }
                    } finally {
                        writerInCriticalIo.set(false)
                    }
                    offset += chunkLen
                }
            }

            while (running.get() && !Thread.currentThread().isInterrupted) {
                if (resetFrameCounters.compareAndSet(true, false)) {
                    framesWritten = 0L
                    lastFramesWritten.set(0L)
                }

                if (seekBarrierActive.get()) {
                    try {
                        Thread.sleep(2L)
                    } catch (_: InterruptedException) {
                        break
                    }
                    continue
                }

                val drainTicket = pendingDrainTicket.getAndSet(null)
                if (drainTicket != null) {
                    if (paused.get() || !running.get()) {
                        completeDrainTicketAsync(drainTicket, drainedFrames = 0L, elapsedMs = 0L)
                        continue
                    }
                    val drainGen = flushGeneration.get()
                    activeDrainTicket.set(drainTicket)
                    val outcome = try {
                        drainTrackTailAndWait(
                            track = track,
                            sampleRateHz = sampleRateHz,
                            channelCount = channels,
                            targetFormat = targetFormat,
                            isDop = false,
                            baseFramesWritten = framesWritten,
                            reason = drainTicket.reason,
                            abortCheck = {
                                drainTicket.isCompleted() || !running.get() || paused.get() ||
                                    seekBarrierActive.get() || flushGeneration.get() != drainGen ||
                                    activeTrack !== track || Thread.currentThread().isInterrupted
                            },
                        )
                    } finally {
                        activeDrainTicket.compareAndSet(drainTicket, null)
                    }
                    if (!outcome.aborted && activeTrack === track && flushGeneration.get() == drainGen) {
                        paused.set(true)
                        updateDrainRouteStateIfCurrent(
                            track = track,
                            expectedFlushGen = drainGen,
                            inProgress = false,
                            reasonWire = drainTicket.reason.wireName,
                            markPaused = true,
                        )
                    }
                    // Always complete the ticket (even if aborted mid-drain by pause/focus/seek/stop)
                    // so Rust hires-audio-loader never hangs waiting on drain_waiting_reason!
                    completeDrainTicketAsync(drainTicket, outcome.drainedFrames, outcome.elapsedMs)
                    continue
                }

                if (paused.get()) {
                    // 0 Hz CPU wakeup wait while paused (woken immediately by notifyPauseMonitor())
                    synchronized(pauseMonitor) {
                        while (running.get() &&
                            paused.get() &&
                            !seekBarrierActive.get() &&
                            pendingDrainTicket.get() == null
                        ) {
                            try {
                                @Suppress("PLATFORM_CLASS_MAPPED_TO_KOTLIN")
                                (pauseMonitor as java.lang.Object).wait()
                            } catch (_: InterruptedException) {
                                return
                            }
                        }
                    }
                    continue
                }

                val pullGen = flushGeneration.get()
                val pullNowMs = SystemClock.elapsedRealtime()
                if (pullNowMs - screenInteractiveCheckedMs >= SCREEN_STATE_RECHECK_MS) {
                    screenInteractiveCheckedMs = pullNowMs
                    screenInteractiveCached = isScreenInteractive()
                }
                val pullCap = if (screenInteractiveCached) screenOnMaxPull else alignedMaxPull
                directBuffer.clear()
                writerInCriticalIo.set(true)
                val customPuller = pullAudioBytes
                val pulledBytes = try {
                    if (seekBarrierActive.get()) {
                        0
                    } else if (customPuller == null) {
                        // Zero-boxing primitive hot path on the -19 urgent audio thread
                        NativeBridge.pullAudioBytesSafe(directBuffer, pullCap)
                    } else {
                        customPuller.invoke(directBuffer, pullCap)
                    }
                } finally {
                    writerInCriticalIo.set(false)
                }
                if (pulledBytes <= 0) {
                    try {
                        Thread.sleep(4L)
                    } catch (_: InterruptedException) {
                        break
                    }
                    continue
                }

                if (seekBarrierActive.get() || flushGeneration.get() != pullGen) {
                    continue
                }

                val alignedSourceBytes = (pulledBytes / sourceFrameSize) * sourceFrameSize
                if (alignedSourceBytes <= 0) continue

                val writeBuf: ByteBuffer
                var remaining: Int

                if (sourceFormat == targetFormat) {
                    // Fast zero-copy path (PCM_32BIT -> PCM_32BIT or PCM_16BIT -> PCM_16BIT)
                    directBuffer.position(0)
                    directBuffer.limit(alignedSourceBytes)
                    writeBuf = directBuffer
                    remaining = alignedSourceBytes
                } else if (sourceFormat == OutputPcmFormat.PCM_16BIT && targetFormat == OutputPcmFormat.PCM_32BIT) {
                    // Lossless Redbook 16-bit -> 32-bit Direct HAL promotion: s16le [lo, hi] -> s32le [0, 0, lo, hi]
                    directBuffer.position(0)
                    directBuffer.limit(alignedSourceBytes)
                    directBuffer.get(pullScratchBytes, 0, alignedSourceBytes)

                    var srcIdx = 0
                    var dstIdx = 0
                    while (srcIdx < alignedSourceBytes) {
                        promoteScratchBytes[dstIdx] = 0
                        promoteScratchBytes[dstIdx + 1] = 0
                        promoteScratchBytes[dstIdx + 2] = pullScratchBytes[srcIdx]
                        promoteScratchBytes[dstIdx + 3] = pullScratchBytes[srcIdx + 1]
                        srcIdx += 2
                        dstIdx += 4
                    }

                    promotedDirectBuffer.clear()
                    promotedDirectBuffer.put(promoteScratchBytes, 0, dstIdx)
                    promotedDirectBuffer.flip()
                    writeBuf = promotedDirectBuffer
                    remaining = dstIdx
                } else if (sourceFormat == OutputPcmFormat.PCM_24BIT_PACKED && targetFormat == OutputPcmFormat.PCM_32BIT) {
                    // Lossless 3-byte 24-bit / DoP24 -> 4-byte 32-bit MSB promotion: [b0, b1, b2] -> [0, b0, b1, b2]
                    directBuffer.position(0)
                    directBuffer.limit(alignedSourceBytes)
                    directBuffer.get(pullScratchBytes, 0, alignedSourceBytes)

                    var srcIdx = 0
                    var dstIdx = 0
                    while (srcIdx + 2 < alignedSourceBytes) {
                        promoteScratchBytes[dstIdx] = 0
                        promoteScratchBytes[dstIdx + 1] = pullScratchBytes[srcIdx]
                        promoteScratchBytes[dstIdx + 2] = pullScratchBytes[srcIdx + 1]
                        promoteScratchBytes[dstIdx + 3] = pullScratchBytes[srcIdx + 2]
                        srcIdx += 3
                        dstIdx += 4
                    }

                    promotedDirectBuffer.clear()
                    promotedDirectBuffer.put(promoteScratchBytes, 0, dstIdx)
                    promotedDirectBuffer.flip()
                    writeBuf = promotedDirectBuffer
                    remaining = dstIdx
                } else {
                    // Defensive fallback
                    directBuffer.position(0)
                    directBuffer.limit(alignedSourceBytes)
                    writeBuf = directBuffer
                    remaining = alignedSourceBytes
                }

                writerInCriticalIo.set(true)
                try {
                    while (remaining > 0 &&
                        running.get() &&
                        !paused.get() &&
                        !seekBarrierActive.get() &&
                        flushGeneration.get() == pullGen
                    ) {
                        val written = try {
                            track.write(writeBuf, remaining, AudioTrack.WRITE_BLOCKING)
                        } catch (t: Throwable) {
                            Log.e(TAG, "AudioTrack.write exception", t)
                            AudioTrack.ERROR_INVALID_OPERATION
                        }

                        if (written > 0) {
                            remaining -= written
                            framesWritten += (written / targetFrameSize)
                            lastFramesWritten.set(framesWritten)
                        } else if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                            handleDeadAudioTrack(track)
                            return
                        } else {
                            try {
                                Thread.sleep(5L)
                            } catch (_: InterruptedException) {
                                return
                            }
                            break
                        }
                    }
                } finally {
                    writerInCriticalIo.set(false)
                }

                val nowMs = SystemClock.elapsedRealtime()
                val countersFresh = flushGeneration.get() == pullGen && !resetFrameCounters.get()
                if (countersFresh &&
                    nowMs - lastLatencyPushMs >= LATENCY_CALLBACK_INTERVAL_MS &&
                    running.get() &&
                    !paused.get() &&
                    !seekBarrierActive.get() &&
                    !drainInProgress.get() &&
                    screenInteractiveCached
                ) {
                    lastLatencyPushMs = nowMs
                    if (pushHardwareLatencySample(
                            track = track,
                            framesWritten = framesWritten,
                            sampleRateHz = sampleRateHz,
                            nowMs = nowMs,
                            lastObserverPostMs = lastLatencyObserverPostMs,
                        )
                    ) {
                        lastLatencyObserverPostMs = nowMs
                    }
                }
                if (countersFresh && nowMs - lastTelemetryMs >= TELEMETRY_INTERVAL_MS) {
                    lastTelemetryMs = nowMs
                    scheduleTelemetryFromAudioThread(track, framesWritten, sampleRateHz)
                }
            }
        } finally {
            // Guarantee any pending/active drain ticket is completed if the audio thread exits for any reason
            for (orphan in stealPendingAndActiveDrainTickets()) {
                completeDrainTicketAsync(orphan)
            }
        }
    }

    private fun isScreenInteractive(): Boolean {
        val provider = screenOnOverrideProvider ?: isScreenOnProvider
        if (provider != null) {
            return try {
                provider.invoke()
            } catch (_: Throwable) {
                true
            }
        }
        return try {
            powerManager.isInteractive
        } catch (_: Throwable) {
            true
        }
    }

    private fun capturePausedHardwareFramePosition(track: AudioTrack): Long? {
        val ts = AudioTimestamp()
        val valid = runCatching { track.getTimestamp(ts) }.getOrDefault(false)
        return if (valid && ts.framePosition >= 0L) ts.framePosition else null
    }

    private fun recordPostFlushOrStopBaseline(track: AudioTrack, preBaseline: Long?) {
        val postBaseline = capturePausedHardwareFramePosition(track)
        val chosenBaseline = when {
            postBaseline != null -> postBaseline
            preBaseline != null -> preBaseline
            else -> lastProjectedHwFrames.get().coerceAtLeast(0L)
        }
        flushFrameOffset.set(chosenBaseline)
        flushBaselineNanoTime.set(System.nanoTime())
        needsTimestampCalibration.set(true)
        resetFrameCounters.set(true)
        lastFramesWritten.set(0L)
        lastReportedLatencyNs.set(0L)
        NativeBridge.updateHardwareLatencyNsSafe(0L)
    }

    /**
     * Zero-allocation hot-path latency calibration invoked from the `-19` real-time audio thread:
     * Queries `AudioTrack.getTimestamp` into [reusableTimestamp], forward-projects `framePosition`
     * to `System.nanoTime()`, and calibrates `flushFrameOffset` across `track.flush()` / `track.stop()`,
     * writing results into pre-allocated primitive `sampled*` fields with ZERO heap allocations.
     */
    private fun sampleCalibratedHardwareLatency(
        track: AudioTrack,
        framesWritten: Long,
        sampleRateHz: Int,
    ): Boolean {
        if (sampleRateHz <= 0 || framesWritten <= 0L) {
            sampledTimestampNanoTime = 0L
            sampledProjectedRelativePlayedFrames = 0L
            sampledLatencyNs = lastReportedLatencyNs.get()
            sampledLatencyValid = false
            return false
        }
        val tsValid = try {
            track.getTimestamp(reusableTimestamp)
        } catch (_: Throwable) {
            false
        }
        if (!tsValid || reusableTimestamp.framePosition < 0L) {
            sampledTimestampNanoTime = 0L
            sampledProjectedRelativePlayedFrames = 0L
            sampledLatencyNs = lastReportedLatencyNs.get()
            sampledLatencyValid = false
            return false
        }

        val rawPos = reusableTimestamp.framePosition
        val tsNano = reusableTimestamp.nanoTime
        val baselineNano = flushBaselineNanoTime.get()

        // Ignore stale timestamps captured prior to the latest flush()/stop()
        if (baselineNano > 0L && tsNano > 0L && tsNano < baselineNano) {
            sampledTimestampNanoTime = tsNano
            sampledProjectedRelativePlayedFrames = 0L
            sampledLatencyNs = lastReportedLatencyNs.get()
            sampledLatencyValid = false
            return false
        }

        val nowNs = System.nanoTime()
        val deltaNs = if (tsNano > 0L) {
            (nowNs - tsNano).coerceIn(0L, MAX_TIMESTAMP_PROJECTION_NS)
        } else {
            0L
        }
        val projectedHwFrames = rawPos + ((deltaNs * sampleRateHz.toLong()) / 1_000_000_000L)
        lastProjectedHwFrames.set(projectedHwFrames)

        var bufferFrames = activeBufferFrames.get()
        if (bufferFrames <= 0L) {
            bufferFrames = try {
                track.bufferSizeInFrames.toLong()
            } catch (_: Throwable) {
                0L
            }
            if (bufferFrames <= 0L) {
                bufferFrames = sampleRateHz.toLong() * 2L
            }
        }
        val calibrationWindowFrames = bufferFrames + (sampleRateHz.toLong() / 2L)

        var offset = flushFrameOffset.get()
        val calibrating = needsTimestampCalibration.get()

        if (projectedHwFrames < offset) {
            // HAL reset AudioTimestamp.framePosition (e.g., back to 0 on flush/stop)
            offset = if (projectedHwFrames <= framesWritten) {
                0L
            } else {
                val headPos = try {
                    track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                } catch (_: Throwable) {
                    0L
                }.coerceIn(0L, framesWritten)
                (projectedHwFrames - headPos).coerceAtLeast(0L)
            }
            flushFrameOffset.set(offset)
            needsTimestampCalibration.set(false)
        } else {
            val relativePlayed = projectedHwFrames - offset
            val rawUnplayed = framesWritten - relativePlayed
            if (calibrating) {
                if (rawUnplayed < 0L) {
                    // Monotonic HAL advanced past provisional pre-flush baseline (e.g., DSP drained during pause)
                    val headPos = try {
                        track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                    } catch (_: Throwable) {
                        0L
                    }.coerceIn(0L, framesWritten)
                    offset = (projectedHwFrames - headPos).coerceAtLeast(offset)
                    flushFrameOffset.set(offset)
                } else if (offset > 0L && rawUnplayed > calibrationWindowFrames) {
                    // HAL reset to 0 before first post-flush timestamp arrived (now projectedHwFrames >= old offset)
                    val zeroBasedUnplayed = framesWritten - projectedHwFrames
                    if (zeroBasedUnplayed in 0L..calibrationWindowFrames) {
                        offset = 0L
                        flushFrameOffset.set(0L)
                    } else {
                        val headPos = try {
                            track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                        } catch (_: Throwable) {
                            0L
                        }.coerceIn(0L, framesWritten)
                        offset = (projectedHwFrames - headPos).coerceAtLeast(0L)
                        flushFrameOffset.set(offset)
                    }
                }
                needsTimestampCalibration.set(false)
            } else {
                // Steady-state recovery if HAL counter silently reset or jumped outside physical bounds
                if (offset > 0L && rawUnplayed > calibrationWindowFrames) {
                    val zeroBasedUnplayed = framesWritten - projectedHwFrames
                    if (zeroBasedUnplayed in 0L..calibrationWindowFrames) {
                        offset = 0L
                        flushFrameOffset.set(0L)
                    }
                } else if (rawUnplayed < -calibrationWindowFrames) {
                    val headPos = try {
                        track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                    } catch (_: Throwable) {
                        0L
                    }.coerceIn(0L, framesWritten)
                    offset = (projectedHwFrames - headPos).coerceAtLeast(0L)
                    flushFrameOffset.set(offset)
                }
            }
        }

        val projectedRelativePlayedFrames = (projectedHwFrames - offset).coerceAtLeast(0L)
        val boundedUnplayedFrames = (framesWritten - projectedRelativePlayedFrames).coerceIn(0L, bufferFrames)
        val latencyNs = (boundedUnplayedFrames * 1_000_000_000L) / sampleRateHz.toLong()
        lastReportedLatencyNs.set(latencyNs)

        sampledTimestampNanoTime = tsNano
        sampledProjectedRelativePlayedFrames = projectedRelativePlayedFrames
        sampledLatencyNs = latencyNs
        sampledLatencyValid = true
        return true
    }

    private fun pushHardwareLatencySample(
        track: AudioTrack,
        framesWritten: Long,
        sampleRateHz: Int,
        nowMs: Long,
        lastObserverPostMs: Long,
    ): Boolean {
        val valid = sampleCalibratedHardwareLatency(track, framesWritten, sampleRateHz)
        if (!valid || !sampledLatencyValid) return false

        val latencyNs = sampledLatencyNs.coerceAtLeast(0L)
        // Lock-free zero-JSON JNI atomic store directly on the -19 audio thread (~8 Hz)
        NativeBridge.updateHardwareLatencyNsSafe(latencyNs)

        // NEVER invoke UI/Compose Snapshot observers synchronously on the -19 real-time thread:
        // throttle to >= 250ms and dispatch via pre-allocated Runnable on the main Handler.
        val hasListener = hardwareLatencyListener != null || onHardwareLatencyNs != null
        if (!hasListener || nowMs - lastObserverPostMs < LATENCY_OBSERVER_DISPATCH_INTERVAL_MS) {
            return false
        }
        val handler = mainHandler ?: return false
        pendingObserverLatencyNs.set(latencyNs)
        if (latencyObserverDispatchPending.compareAndSet(false, true)) {
            if (!handler.post(dispatchLatencyObserverRunnable)) {
                latencyObserverDispatchPending.set(false)
                return false
            }
        }
        return true
    }

    private fun handleDeadAudioTrack(deadTrack: AudioTrack) {
        Log.e(TAG, "AudioTrack became ERROR_DEAD_OBJECT; halting stream and releasing native cblk")
        val orphans: List<DrainTicket>
        val prevAttrs: AudioAttributes?
        val prevApi34Device: AudioDeviceInfo?
        synchronized(stateLock) {
            if (activeTrack !== deadTrack) {
                return
            }
            prevAttrs = activeAttributes
            prevApi34Device = activeApi34BitPerfectDevice

            running.set(false)
            paused.set(false)
            drainInProgress.set(false)
            seekBarrierActive.set(false)
            wasPlayingBeforeSeekBarrier.set(false)
            flushGeneration.incrementAndGet()
            notifyPauseMonitor()

            activeTrack = null
            activeConfig = null
            activeRequestedSampleRateHz = 0
            activeTargetFormat = null
            activeAttributes = null
            activeVendorFlagApplied = false
            activeDirectFellBackToMixer = false
            activeApi34BitPerfect = false
            activeApi34BitPerfectDevice = null
            activePromotedFrom16Bit = false
            if (audioThread === Thread.currentThread()) {
                audioThread = null
            }

            activeBufferSizeInBytes.set(0)
            activeBufferFrames.set(0L)
            flushFrameOffset.set(0L)
            flushBaselineNanoTime.set(0L)
            lastProjectedHwFrames.set(0L)
            needsTimestampCalibration.set(false)
            lastFramesWritten.set(0L)
            lastReportedLatencyNs.set(0L)
            pendingObserverLatencyNs.set(0L)
            latencyObserverDispatchPending.set(false)
            telemetryDispatchPending.set(false)

            orphans = stealPendingAndActiveDrainTickets()
            _routeState.value = _routeState.value.copy(
                isRunning = false,
                isPaused = false,
                drainInProgress = false,
                seekBarrierActive = false,
                lastError = "AudioTrack dead object (output device disconnected)",
            )
        }
        // Release native AudioTrack cblk & API 34 preferred mixer outside stateLock
        runCatching { deadTrack.release() }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
            prevAttrs != null &&
            prevApi34Device != null
        ) {
            clearApi34BitPerfectMixer(prevAttrs, prevApi34Device)
        }
        NativeBridge.updateHardwareLatencyNsSafe(0L)
        for (orphan in orphans) {
            completeDrainTicketAsync(orphan)
        }
    }

    /**
     * Zero-allocation `-19` thread telemetry staging: records atomic primitives and posts
     * pre-allocated [dispatchTelemetryRunnable] to [mainHandler] so `AudioDeviceInfo` queries,
     * route honesty re-evaluation, and `MutableStateFlow` emissions NEVER run on `-19`.
     */
    private fun scheduleTelemetryFromAudioThread(
        track: AudioTrack,
        framesWritten: Long,
        sampleRateHz: Int,
    ) {
        val valid = sampleCalibratedHardwareLatency(track, framesWritten, sampleRateHz)
        telemetryFramesWritten.set(framesWritten)
        telemetryTimestampValid.set(valid)
        if (valid) {
            telemetryTimestampFramePos.set(sampledProjectedRelativePlayedFrames)
            telemetryTimestampNanoTime.set(sampledTimestampNanoTime)
            telemetryLatencyNs.set(sampledLatencyNs)
        } else {
            telemetryLatencyNs.set(lastReportedLatencyNs.get())
        }

        val handler = mainHandler
        if (handler != null) {
            if (telemetryDispatchPending.compareAndSet(false, true)) {
                if (!handler.post(dispatchTelemetryRunnable)) {
                    telemetryDispatchPending.set(false)
                }
            }
        } else {
            publishTelemetryFromMainOrFallback()
        }
    }

    private fun publishTelemetryFromMainOrFallback() {
        if (!running.get()) return
        val track = activeTrack ?: return
        val cfg = activeConfig
        val targetFmt = activeTargetFormat
        val attrs = activeAttributes ?: buildDirectAudioAttributes()

        val framesWritten = telemetryFramesWritten.get()
        val tsValid = telemetryTimestampValid.get()
        val tsFramePos = telemetryTimestampFramePos.get()
        val tsNano = telemetryTimestampNanoTime.get()
        val computedLatencyNs = telemetryLatencyNs.get()
        val underruns = runCatching { track.underrunCount }.getOrDefault(0)
        val routedDev = runCatching { track.routedDevice }.getOrNull()
        val actualRate = runCatching { track.sampleRate }.getOrDefault(cfg?.sampleRateHz ?: 0)
        val current = _routeState.value

        val (realDirect, realReason) = if (cfg != null && targetFmt != null) {
            evaluateTrackRouteHonesty(
                rawRequestedSampleRateHz = activeRequestedSampleRateHz.takeIf { it > 0 } ?: current.requestedSampleRate,
                configuredSampleRateHz = cfg.sampleRateHz,
                actualTrackSampleRateHz = actualRate,
                targetFormat = targetFmt,
                channelMask = activeChannelMask,
                attributes = attrs,
                routedDevice = routedDev,
                performanceMode = runCatching { track.performanceMode }.getOrDefault(AudioTrack.PERFORMANCE_MODE_NONE),
                bluetoothRouteActive = isBluetoothCurrentlyActive(audioManager),
                directAttemptFellBackToMixer = activeDirectFellBackToMixer,
                vendorFlagApplied = activeVendorFlagApplied,
                api34BitPerfectActive = activeApi34BitPerfect,
                promotedFrom16Bit = activePromotedFrom16Bit,
            )
        } else {
            val isBt = routedDev != null && isBluetoothType(routedDev.type)
            if (isBt) false to "bluetooth_a2dp_fallback" else current.isDirectHardware to current.directRouteReason
        }

        val devType = resolveDeviceCategory(routedDev, isDirectHardware = realDirect)
        val devName = resolveDeviceName(routedDev, isDirectHardware = realDirect)

        _routeState.value = current.copy(
            isDirectHardware = realDirect,
            directRouteReason = realReason,
            routedSampleRate = if (actualRate > 0) actualRate else current.routedSampleRate,
            framesPlayed = framesWritten,
            underrunCount = underruns,
            timestampValid = tsValid,
            timestampFramePosition = if (tsValid) tsFramePos else current.timestampFramePosition,
            timestampNanoTime = if (tsValid) tsNano else current.timestampNanoTime,
            hardwareLatencyNs = computedLatencyNs,
            routedDeviceName = devName.ifBlank { current.routedDeviceName },
            routedDeviceType = devType,
        )
    }

    private data class OpenedTrack(
        val track: AudioTrack,
        val targetFormat: OutputPcmFormat,
        val channelMask: Int,
        val attributes: AudioAttributes,
        val isDirectHardware: Boolean,
        val directReason: String,
        val targetFrameSize: Int,
        val bufferSizeInBytes: Int,
        val bitDepthPromoted: Boolean,
        val promotedFrom16Bit: Boolean,
        val vendorFlagApplied: Boolean,
        val directAttemptFellBackToMixer: Boolean,
        val api34BitPerfectActive: Boolean,
        val api34BitPerfectDevice: AudioDeviceInfo?,
    )

    private fun openDirectAudioTrack(
        config: DirectStreamConfig,
        rawRequestedSampleRateHz: Int = config.sampleRateHz,
    ): OpenedTrack? {
        val channelMask = if (config.channelCount <= 1) {
            AudioFormat.CHANNEL_OUT_MONO
        } else {
            AudioFormat.CHANNEL_OUT_STEREO
        }

        // REDLINE #0 & #1: Pure USAGE_MEDIA + CONTENT_TYPE_MUSIC with zero FastMixer/low-latency flags
        val attributes = buildDirectAudioAttributes()
        val bluetoothRouteActive = isBluetoothCurrentlyActive(audioManager)

        // P0 HARDWARE RULE (FiiO M21 AudioOut_1D 8B frame stride):
        // NEVER open Android AudioTrack with ENCODING_PCM_24BIT_PACKED (21 / 6B frame)!
        // - For 24-bit, 32-bit, or DoP streams: ALWAYS open ENCODING_PCM_32BIT (22 / 8B frame).
        // - For 16-bit PCM streams: if PCM_16BIT is NOT a direct HAL profile while PCM_32BIT IS
        //   supported (or PCM_16BIT fell back to shared AudioFlinger mixer on a DAP where PCM_32BIT
        //   achieves genuine Direct HAL bypass), promote losslessly to ENCODING_PCM_32BIT
        //   (`s16le -> s32le [0, 0, lo, hi]`) so 16-bit / 44.1kHz achieves true hardware clock bypass!
        if (config.isDop || config.format != OutputPcmFormat.PCM_16BIT) {
            return tryOpenSingleCandidate(
                config = config,
                rawRequestedSampleRateHz = rawRequestedSampleRateHz,
                candidate = OutputPcmFormat.PCM_32BIT,
                channelMask = channelMask,
                attributes = attributes,
                bluetoothRouteActive = bluetoothRouteActive,
                promotedFrom16Bit = false,
            )
        }

        // Source is 16-bit linear PCM (`config.format == OutputPcmFormat.PCM_16BIT`)
        val pcm32HalDirect = isHalDirectProfileSupported(
            sampleRateHz = config.sampleRateHz,
            format = OutputPcmFormat.PCM_32BIT,
            channelMask = channelMask,
        )
        val dapGlobalDirect = isVerifiedDapGlobalDirectHal(config.sampleRateHz)

        // Strict Hardware Direct Lock for 16-bit PCM on non-Bluetooth DACs:
        // Whenever the Direct HAL supports 32-bit PCM (e.g. FiiO M21 AudioOut_1D native 32-bit
        // stride) or DAP global SRC-bypass is active, promote 16-bit losslessly to ENCODING_PCM_32BIT
        // (`s16le -> s32le [0, 0, lo, hi]`) FIRST so 16-bit CD and 24-bit Hi-Res lock uniformly onto
        // the exact same 32-bit hardware DAC pipeline with zero format conversion or switch pops.
        var openedPromoted32: OpenedTrack? = null
        if (!bluetoothRouteActive && (pcm32HalDirect || dapGlobalDirect)) {
            openedPromoted32 = tryOpenSingleCandidate(
                config = config,
                rawRequestedSampleRateHz = rawRequestedSampleRateHz,
                candidate = OutputPcmFormat.PCM_32BIT,
                channelMask = channelMask,
                attributes = attributes,
                bluetoothRouteActive = false,
                promotedFrom16Bit = true,
            )
            if (openedPromoted32 != null && openedPromoted32.isDirectHardware) {
                return openedPromoted32
            }
        }

        // Case 2: Try native 16-bit (for Bluetooth, API 34 16-bit-only bit-perfect devices, or
        // devices where 32-bit did not establish a direct route).
        val opened16 = tryOpenSingleCandidate(
            config = config,
            rawRequestedSampleRateHz = rawRequestedSampleRateHz,
            candidate = OutputPcmFormat.PCM_16BIT,
            channelMask = channelMask,
            attributes = attributes,
            bluetoothRouteActive = bluetoothRouteActive,
            promotedFrom16Bit = false,
        )

        if (opened16 != null && (opened16.isDirectHardware || bluetoothRouteActive)) {
            openedPromoted32?.track?.let { runCatching { it.release() } }
            if (openedPromoted32?.api34BitPerfectDevice != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                clearApi34BitPerfectMixer(attributes, openedPromoted32.api34BitPerfectDevice)
            }
            return opened16
        }

        // If 32-bit wasn't tried yet on non-Bluetooth (e.g. HAL didn't advertise direct 32-bit
        // statically, but API 34 bit-perfect mixer accepts 32-bit), try it now.
        if (!bluetoothRouteActive && openedPromoted32 == null) {
            openedPromoted32 = tryOpenSingleCandidate(
                config = config,
                rawRequestedSampleRateHz = rawRequestedSampleRateHz,
                candidate = OutputPcmFormat.PCM_32BIT,
                channelMask = channelMask,
                attributes = attributes,
                bluetoothRouteActive = false,
                promotedFrom16Bit = true,
            )
        }

        if (openedPromoted32 != null && (openedPromoted32.isDirectHardware || opened16 == null)) {
            opened16?.track?.let { runCatching { it.release() } }
            if (opened16?.api34BitPerfectDevice != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                clearApi34BitPerfectMixer(attributes, opened16.api34BitPerfectDevice)
            }
            return openedPromoted32
        }

        openedPromoted32?.track?.let { runCatching { it.release() } }
        if (openedPromoted32?.api34BitPerfectDevice != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            clearApi34BitPerfectMixer(attributes, openedPromoted32.api34BitPerfectDevice)
        }
        return opened16
    }

    private fun tryOpenSingleCandidate(
        config: DirectStreamConfig,
        rawRequestedSampleRateHz: Int,
        candidate: OutputPcmFormat,
        channelMask: Int,
        attributes: AudioAttributes,
        bluetoothRouteActive: Boolean,
        promotedFrom16Bit: Boolean,
    ): OpenedTrack? {
        val audioFormat = try {
            AudioFormat.Builder()
                .setSampleRate(config.sampleRateHz)
                .setChannelMask(channelMask)
                .setEncoding(candidate.encoding)
                .build()
        } catch (t: Throwable) {
            Log.d(TAG, "AudioFormat rejected ${candidate.wireName} @ ${config.sampleRateHz}Hz: ${t.message}")
            return null
        }

        val minBuf = try {
            AudioTrack.getMinBufferSize(config.sampleRateHz, channelMask, candidate.encoding)
        } catch (_: Throwable) {
            AudioTrack.ERROR_BAD_VALUE
        }
        if (minBuf <= 0) return null

        val bytesPerFrame = config.channelCount.coerceIn(1, 2) * candidate.bytesPerSample
        val sampleRateHz = config.sampleRateHz
        val bytesPerSec = sampleRateHz.toLong() * bytesPerFrame.toLong()
        val target160ms = ((bytesPerSec * 160L) / 1000L).toInt()
        val minBufDurationMs = (minBuf.toDouble() / (sampleRateHz.toDouble() * bytesPerFrame.toDouble())) * 1000.0
        // Avoid doubling DEEP_BUFFER HALs whose minBuf is already >= 120ms (e.g. FiiO M21 ~1s / 2.8MB @ 352.8k/32-bit)
        val rawBuf = if (minBufDurationMs < DEEP_BUFFER_MIN_DURATION_MS) {
            maxOf(minBuf * 2, target160ms, 16384)
        } else {
            maxOf(minBuf, target160ms)
        }
        val alignedBuf = ((rawBuf + bytesPerFrame - 1) / bytesPerFrame) * bytesPerFrame

        // On Android 14+ (API 34+), ALWAYS attempt MIXER_BEHAVIOR_BIT_PERFECT for non-Bluetooth
        // outputs (even when halDirectSupported is true) so AudioPolicyManager allocates a real
        // bit-perfect direct hardware mixer thread instead of a shared resampled mixer.
        var api34BitPerfectDevice: AudioDeviceInfo? = null
        if (!bluetoothRouteActive &&
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
        ) {
            api34BitPerfectDevice = tryEngageApi34BitPerfectMixer(
                attributes = attributes,
                sampleRateHz = config.sampleRateHz,
                encoding = candidate.encoding,
                preferredDeviceId = config.preferredDeviceId,
            )
        }

        var vendorFlagApplied = false
        var directAttemptFellBackToMixer = false
        var builtTrack: AudioTrack? = null

        // Attempt 1: Direct / Bit-Perfect construction
        val directAttempt = runCatching {
            val builder = AudioTrack.Builder()
                .setAudioAttributes(attributes)
                .setAudioFormat(audioFormat)
                .setBufferSizeInBytes(alignedBuf)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_NONE)
            vendorFlagApplied = tryApplyVendorDirectFlag(builder)
            val candidateTrack = builder.build()
            if (candidateTrack.state != AudioTrack.STATE_INITIALIZED) {
                candidateTrack.release()
                null
            } else {
                candidateTrack
            }
        }.getOrNull()

        if (directAttempt != null) {
            builtTrack = directAttempt
        } else if (vendorFlagApplied || api34BitPerfectDevice != null) {
            // Attempt 2: Direct track creation failed (e.g. direct hardware stream busy or rejected);
            // fall back cleanly to shared AudioFlinger mixer at 0.0 dB unity gain and report fallback honestly!
            if (api34BitPerfectDevice != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                clearApi34BitPerfectMixer(attributes, api34BitPerfectDevice)
                api34BitPerfectDevice = null
            }
            vendorFlagApplied = false
            directAttemptFellBackToMixer = true
            builtTrack = runCatching {
                val fallbackBuilder = AudioTrack.Builder()
                    .setAudioAttributes(attributes)
                    .setAudioFormat(audioFormat)
                    .setBufferSizeInBytes(alignedBuf)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_NONE)
                val fallbackTrack = fallbackBuilder.build()
                if (fallbackTrack.state != AudioTrack.STATE_INITIALIZED) {
                    fallbackTrack.release()
                    null
                } else {
                    fallbackTrack
                }
            }.getOrElse { err ->
                Log.w(TAG, "AudioTrack fallback open failed for ${candidate.wireName} @ ${config.sampleRateHz}Hz: ${err.message}")
                null
            }
        }

        val built = builtTrack ?: run {
            if (api34BitPerfectDevice != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                clearApi34BitPerfectMixer(attributes, api34BitPerfectDevice)
            }
            return null
        }

        if (config.preferredDeviceId != null) {
            val targetDevice = audioManager
                .getDevices(AudioManager.GET_DEVICES_OUTPUTS)
                .firstOrNull { it.id == config.preferredDeviceId }
            if (targetDevice != null) {
                runCatching { built.setPreferredDevice(targetDevice) }
            }
        }

        // REDLINE #0: Lock digital volume permanently to 1.0f (0.0 dB)
        built.setVolume(LOCKED_DIGITAL_VOLUME_GAIN)

        val routedDev = runCatching { built.routedDevice }.getOrNull()
        val api34BitPerfectVerified = if (api34BitPerfectDevice != null &&
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
        ) {
            verifyApi34BitPerfectMixerActive(attributes, routedDev ?: api34BitPerfectDevice)
        } else {
            false
        }

        val actualRate = built.sampleRate
        val perfMode = runCatching { built.performanceMode }.getOrDefault(AudioTrack.PERFORMANCE_MODE_NONE)
        val (isDirect, reason) = evaluateTrackRouteHonesty(
            rawRequestedSampleRateHz = rawRequestedSampleRateHz,
            configuredSampleRateHz = config.sampleRateHz,
            actualTrackSampleRateHz = actualRate,
            targetFormat = candidate,
            channelMask = channelMask,
            attributes = attributes,
            routedDevice = routedDev,
            performanceMode = perfMode,
            bluetoothRouteActive = bluetoothRouteActive,
            directAttemptFellBackToMixer = directAttemptFellBackToMixer,
            vendorFlagApplied = vendorFlagApplied,
            api34BitPerfectActive = api34BitPerfectVerified,
            promotedFrom16Bit = promotedFrom16Bit,
        )

        val promoted = candidate.bitDepth > config.format.bitDepth
        return OpenedTrack(
            track = built,
            targetFormat = candidate,
            channelMask = channelMask,
            attributes = attributes,
            isDirectHardware = isDirect,
            directReason = reason,
            targetFrameSize = bytesPerFrame,
            bufferSizeInBytes = alignedBuf,
            bitDepthPromoted = promoted,
            promotedFrom16Bit = promotedFrom16Bit,
            vendorFlagApplied = vendorFlagApplied,
            directAttemptFellBackToMixer = directAttemptFellBackToMixer,
            api34BitPerfectActive = api34BitPerfectVerified,
            api34BitPerfectDevice = api34BitPerfectDevice,
        )
    }

    /**
     * Strictly verifies whether an active [AudioTrack] genuinely bypasses Android AudioFlinger's
     * shared mixer & SRC, comparing [rawRequestedSampleRateHz] against [configuredSampleRateHz],
     * [actualTrackSampleRateHz], [routedDevice] hardware capabilities, [performanceMode], and
     * verified HAL Direct / Android 14+ Bit-Perfect Mixer attributes.
     *
     * Never assumes `ENCODING_PCM_32BIT` or `sampleRate > 48000` implies direct bypass on its own,
     * because stock Android AudioFlinger accepts 32-bit Hi-Res client tracks into its 48 kHz
     * shared mixer with software resampling.
     */
    private fun evaluateTrackRouteHonesty(
        rawRequestedSampleRateHz: Int,
        configuredSampleRateHz: Int,
        actualTrackSampleRateHz: Int,
        targetFormat: OutputPcmFormat,
        channelMask: Int,
        attributes: AudioAttributes,
        routedDevice: AudioDeviceInfo?,
        performanceMode: Int,
        bluetoothRouteActive: Boolean,
        directAttemptFellBackToMixer: Boolean,
        vendorFlagApplied: Boolean,
        api34BitPerfectActive: Boolean,
        promotedFrom16Bit: Boolean,
    ): Pair<Boolean, String> {
        val liveAudioFormat = runCatching {
            AudioFormat.Builder()
                .setSampleRate(actualTrackSampleRateHz)
                .setChannelMask(channelMask)
                .setEncoding(targetFormat.encoding)
                .build()
        }.getOrNull()
        val halDirectSupported = liveAudioFormat != null &&
            isDirectPlaybackSupportedCompat(liveAudioFormat, attributes)

        val liveApi34BitPerfect = api34BitPerfectActive && (
            Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE ||
                routedDevice == null ||
                verifyApi34BitPerfectMixerActive(attributes, routedDevice)
            )

        val dapGlobalDirectHal = isVerifiedDapGlobalDirectHal(actualTrackSampleRateHz)

        return evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = rawRequestedSampleRateHz,
            configuredSampleRateHz = configuredSampleRateHz,
            actualTrackSampleRateHz = actualTrackSampleRateHz,
            targetFormat = targetFormat,
            routedDeviceType = routedDevice?.type,
            routedDeviceSampleRates = routedDevice?.sampleRates,
            routedDeviceEncodings = routedDevice?.encodings,
            performanceMode = performanceMode,
            bluetoothRouteActive = bluetoothRouteActive,
            directAttemptFellBackToMixer = directAttemptFellBackToMixer,
            vendorFlagApplied = vendorFlagApplied,
            halDirectSupported = halDirectSupported,
            liveApi34BitPerfect = liveApi34BitPerfect,
            dapGlobalDirectHal = dapGlobalDirectHal,
            promotedFrom16Bit = promotedFrom16Bit,
            nativeMixerSampleRateHz = if (!halDirectSupported && !liveApi34BitPerfect && !dapGlobalDirectHal) {
                queryNativeMixerSampleRate(audioManager)
            } else {
                0
            },
        )
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun tryEngageApi34BitPerfectMixer(
        attributes: AudioAttributes,
        sampleRateHz: Int,
        encoding: Int,
        preferredDeviceId: Int?,
    ): AudioDeviceInfo? {
        return runCatching {
            val outputs = audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            val candidates = if (preferredDeviceId != null) {
                listOfNotNull(outputs.firstOrNull { it.id == preferredDeviceId })
            } else {
                buildList {
                    outputs.filterTo(this) { isUsbAudioType(it.type) }
                    outputs.filterTo(this) { isWiredAnalogType(it.type) }
                    outputs.filterTo(this) { it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER }
                }
            }

            for (candidateDevice in candidates) {
                if (isBluetoothType(candidateDevice.type) || isNonDirectAuxiliaryType(candidateDevice.type)) {
                    continue
                }
                val supportedAttrs = runCatching {
                    audioManager.getSupportedMixerAttributes(candidateDevice)
                }.getOrDefault(emptyList())
                val bitPerfectMatch = supportedAttrs.firstOrNull { attr ->
                    attr.mixerBehavior == AudioMixerAttributes.MIXER_BEHAVIOR_BIT_PERFECT &&
                        attr.format.sampleRate == sampleRateHz &&
                        attr.format.encoding == encoding
                } ?: continue

                if (audioManager.setPreferredMixerAttributes(attributes, candidateDevice, bitPerfectMatch)) {
                    return@runCatching candidateDevice
                }
            }
            null
        }.getOrNull()
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun verifyApi34BitPerfectMixerActive(
        attributes: AudioAttributes,
        device: AudioDeviceInfo,
    ): Boolean {
        return runCatching {
            audioManager.getPreferredMixerAttributes(attributes, device)?.mixerBehavior ==
                AudioMixerAttributes.MIXER_BEHAVIOR_BIT_PERFECT
        }.getOrDefault(false)
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun clearApi34BitPerfectMixer(
        attributes: AudioAttributes,
        device: AudioDeviceInfo,
    ) {
        runCatching {
            audioManager.clearPreferredMixerAttributes(attributes, device)
        }
    }

    /**
     * Safely probes vendor/DAP-ROM reflective `AudioTrack.Builder` direct PCM flag setters
     * (used by Qualcomm/FiiO/Global DAP HALs) without crashing on stock AOSP.
     */
    private fun tryApplyVendorDirectFlag(builder: AudioTrack.Builder): Boolean {
        val clazz = builder.javaClass
        val booleanSetters = arrayOf("setDirectPlayback", "setDirectMode", "setDirect")
        for (methodName in booleanSetters) {
            val applied = runCatching {
                val method = clazz.getMethod(methodName, Boolean::class.javaPrimitiveType)
                method.invoke(builder, true)
                true
            }.getOrDefault(false)
            if (applied) return true
        }

        val intFlagSetters = arrayOf("setOutputFlag", "setOutputFlags")
        for (methodName in intFlagSetters) {
            val applied = runCatching {
                val method = clazz.getMethod(methodName, Int::class.javaPrimitiveType)
                method.invoke(builder, AUDIO_OUTPUT_FLAG_DIRECT)
                true
            }.getOrDefault(false)
            if (applied) return true
        }
        return false
    }

    private fun requestAudioFocus() {
        synchronized(audioFocusLock) {
            val request = activeFocusRequest ?: run {
                val attrs = buildDirectAudioAttributes()
                val builder = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setAcceptsDelayedFocusGain(false)
                    .setWillPauseWhenDucked(false)
                val handler = mainHandler
                if (handler != null) {
                    builder.setOnAudioFocusChangeListener(audioFocusListener, handler)
                } else {
                    builder.setOnAudioFocusChangeListener(audioFocusListener)
                }
                builder.build().also { activeFocusRequest = it }
            }
            runCatching { audioManager.requestAudioFocus(request) }
        }
    }

    private fun abandonAudioFocus() {
        synchronized(audioFocusLock) {
            val request = activeFocusRequest ?: return
            activeFocusRequest = null
            runCatching { audioManager.abandonAudioFocusRequest(request) }
        }
    }

    companion object {
        private const val TAG = "DirectAudioTrackEngine"
        private const val AUDIO_OUTPUT_FLAG_DIRECT = 0x1
        private const val DIRECT_BUFFER_CAPACITY_BYTES = 32768
        private const val PROMOTED_BUFFER_CAPACITY_BYTES = DIRECT_BUFFER_CAPACITY_BYTES * 2
        private const val TELEMETRY_INTERVAL_MS = 250L
        private const val SCREEN_STATE_RECHECK_MS = 250L // writer-loop screen-state cache for 1/60 s pull slicing
        private const val LATENCY_CALLBACK_INTERVAL_MS = 125L // ~8 Hz lock-free Rust JNI latency sync
        private const val LATENCY_OBSERVER_DISPATCH_INTERVAL_MS = 250L // <= 4 Hz main-Handler UI observer dispatch
        private const val DEFAULT_DAC_LOCK_DELAY_MS = 150
        private const val MAX_DAC_LOCK_DELAY_MS = 500
        private const val ANTI_POP_DRAIN_MS = 45
        private const val DEEP_BUFFER_MIN_DURATION_MS = 120.0
        private const val MIN_HARDWARE_DRAIN_TIMEOUT_MS = 650L
        private const val MAX_HARDWARE_DRAIN_TIMEOUT_MS = 2500L
        private const val HARDWARE_DRAIN_MARGIN_MS = 300L
        private const val HARDWARE_DRAIN_STALL_TIMEOUT_MS = 180L
        private const val MAX_HARDWARE_DRAIN_STALL_TIMEOUT_MS = 400L
        private const val MAX_FROZEN_HEAD_TAIL_WAIT_MS = 320L
        private const val HARDWARE_DRAIN_POLL_MS = 12L
        private const val DEFAULT_ESTIMATED_TAIL_MS = 220L
        private const val MAX_TIMESTAMP_PROJECTION_NS = 500_000_000L
        private const val SEEK_BARRIER_EXIT_WAIT_MS = 35L
        private const val DOP_SILENCE_BYTE: Byte = 0x69.toByte()
        private const val DOP_MARKER_EVEN: Byte = 0x05.toByte()
        private const val DOP_MARKER_ODD: Byte = 0xFA.toByte()

        private val drainAckExecutor: ExecutorService = Executors.newSingleThreadExecutor { r ->
            Thread(r, "HiRes-DrainAck").apply { isDaemon = true }
        }

        /** Wave 2 `NativeBridge` command hook name for acknowledging hardware tail drain completion. */
        const val CMD_COMPLETE_HARDWARE_DRAIN: String = "audio_complete_hardware_drain"

        const val LOCKED_DIGITAL_VOLUME_GAIN: Float = 1.0f
        const val LOCKED_DIGITAL_VOLUME_DB: Float = 0.0f
        const val BUILTIN_MAX_PCM_SAMPLE_RATE_HZ: Int = 384_000

        /**
         * Caps built-in non-UAC2 Android AudioTrack PCM sample rates at <= 384 kHz
         * (352_800 for 44.1k-family, 384_000 for 48k-family) to avoid HAL software resampling.
         */
        internal fun capBuiltinSampleRateHz(sampleRateHz: Int): Int {
            if (sampleRateHz <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ) return sampleRateHz
            return if (sampleRateHz % 44100 == 0 || sampleRateHz % 11025 == 0) {
                352_800
            } else {
                384_000
            }
        }

        val STANDARD_HIRES_SAMPLE_RATES: IntArray = intArrayOf(
            44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000,
        )

        fun buildHardwareSilenceBytes(
            sampleRateHz: Int,
            channelCount: Int,
            targetFormat: OutputPcmFormat,
            isDop: Boolean,
            durationMs: Int,
            evenFrameCountForDop: Boolean = true,
        ): ByteArray {
            val clampedMs = durationMs.coerceIn(0, MAX_DAC_LOCK_DELAY_MS)
            if (clampedMs <= 0 || sampleRateHz <= 0) return ByteArray(0)

            var frameCount = ((sampleRateHz.toLong() * clampedMs.toLong()) / 1000L).toInt().coerceAtLeast(2)
            if (isDop && evenFrameCountForDop && (frameCount and 1) != 0) {
                frameCount += 1
            }

            val channels = channelCount.coerceIn(1, 2)
            val bps = targetFormat.bytesPerSample
            val out = ByteArray(frameCount * channels * bps)
            if (!isDop) {
                // Pure 0x00 digital zero PCM silence
                return out
            }

            var offset = 0
            for (frameIdx in 0 until frameCount) {
                val marker = if ((frameIdx and 1) == 0) DOP_MARKER_EVEN else DOP_MARKER_ODD
                for (ch in 0 until channels) {
                    if (bps == 4) {
                        out[offset] = 0x00
                        out[offset + 1] = DOP_SILENCE_BYTE
                        out[offset + 2] = DOP_SILENCE_BYTE
                        out[offset + 3] = marker
                        offset += 4
                    } else if (bps == 3) {
                        out[offset] = DOP_SILENCE_BYTE
                        out[offset + 1] = DOP_SILENCE_BYTE
                        out[offset + 2] = marker
                        offset += 3
                    } else {
                        offset += bps
                    }
                }
            }
            return out
        }

        fun isHalDirectProfileSupported(
            sampleRateHz: Int,
            encoding: Int,
            channelMask: Int = AudioFormat.CHANNEL_OUT_STEREO,
        ): Boolean {
            if (sampleRateHz <= 0) return false
            val attrs = buildDirectAudioAttributes()
            val fmt = runCatching {
                AudioFormat.Builder()
                    .setSampleRate(sampleRateHz)
                    .setChannelMask(channelMask)
                    .setEncoding(encoding)
                    .build()
            }.getOrNull() ?: return false
            return isDirectPlaybackSupportedCompat(fmt, attrs)
        }

        private data class CachedStaticHalProbe(
            val topologySignature: String,
            val unlockUac2Rates: Boolean,
            val capabilities: HardwareAudioCapabilities,
        )

        private val staticHalProbeCacheLock = Any()

        @Volatile
        private var cachedStaticHalProbe: CachedStaticHalProbe? = null

        private data class DapGlobalDirectProfile(
            val active: Boolean,
            val maxSampleRateHz: Int,
        )

        private val dapGlobalDirectProfile: DapGlobalDirectProfile by lazy {
            val fiioCfg = readSystemPropertyCompat("persist.sys.fiio.config")
            if (fiioCfg.contains("FiiODPA", ignoreCase = true)) {
                val maxSr = readSystemPropertyCompat("persist.sys.fiio.config.pcm.sample")
                    .toIntOrNull()
                    ?.coerceAtLeast(48_000)
                    ?: BUILTIN_MAX_PCM_SAMPLE_RATE_HZ
                DapGlobalDirectProfile(active = true, maxSampleRateHz = maxSr)
            } else {
                DapGlobalDirectProfile(active = false, maxSampleRateHz = 0)
            }
        }

        internal fun invalidateStaticHalProbeCache() {
            synchronized(staticHalProbeCacheLock) {
                cachedStaticHalProbe = null
            }
        }

        internal fun isVerifiedDapGlobalDirectHal(sampleRateHz: Int): Boolean {
            if (sampleRateHz <= 0 || sampleRateHz > BUILTIN_MAX_PCM_SAMPLE_RATE_HZ) return false
            val profile = dapGlobalDirectProfile
            return profile.active && sampleRateHz <= profile.maxSampleRateHz
        }

        private fun readSystemPropertyCompat(key: String): String {
            return runCatching {
                val clazz = Class.forName("android.os.SystemProperties")
                val method = clazz.getMethod("get", String::class.java, String::class.java)
                (method.invoke(null, key, "") as? String)?.trim().orEmpty()
            }.getOrDefault("")
        }

        /**
         * Pure route-honesty evaluator shared by live AudioTrack verification and JVM unit tests.
         *
         * Critically evaluates verified direct HAL verdicts (`liveApi34BitPerfect`,
         * `halDirectSupported`, `dapGlobalDirectHal`) BEFORE `routedDevice.sampleRates` and
         * `TYPE_BUILTIN_SPEAKER`, because Android DAP `<devicePort>` XML profiles routinely declare
         * a dummy `48000 Hz` placeholder on `Speaker` / wired ports while `<mixPort name="direct_pcm">`
         * and DAP global SRC-bypass HALs (e.g. `FiiODPA`) switch the physical DAC clock 1:1 across
         * `44.1..384 kHz`. Meanwhile stock phones without Direct HAL still undergo strict
         * `routedDevice.sampleRates`, bit-depth, and speaker mixer honesty checks.
         */
        internal fun evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz: Int,
            configuredSampleRateHz: Int,
            actualTrackSampleRateHz: Int,
            targetFormat: OutputPcmFormat,
            routedDeviceType: Int?,
            routedDeviceSampleRates: IntArray?,
            routedDeviceEncodings: IntArray?,
            performanceMode: Int,
            bluetoothRouteActive: Boolean,
            directAttemptFellBackToMixer: Boolean,
            vendorFlagApplied: Boolean,
            halDirectSupported: Boolean,
            liveApi34BitPerfect: Boolean,
            dapGlobalDirectHal: Boolean,
            promotedFrom16Bit: Boolean,
            nativeMixerSampleRateHz: Int,
        ): Pair<Boolean, String> {
            // Authoritative routedDevice wins over heuristic bluetoothRouteActive so an idle paired
            // Bluetooth device can never mislabel an active built-in DAC / wired direct stream.
            val routedToBt = if (routedDeviceType != null) {
                isBluetoothType(routedDeviceType)
            } else {
                bluetoothRouteActive
            }
            if (routedToBt) {
                return false to "bluetooth_a2dp_fallback"
            }
            if (routedDeviceType != null && isNonDirectAuxiliaryType(routedDeviceType)) {
                return false to "non_direct_sink_fallback"
            }
            if (directAttemptFellBackToMixer) {
                return false to "direct_rejected_mixer_fallback"
            }
            if (performanceMode == AudioTrack.PERFORMANCE_MODE_LOW_LATENCY) {
                return false to "fastmixer_low_latency_fallback"
            }
            if (rawRequestedSampleRateHz > 0 && configuredSampleRateHz != rawRequestedSampleRateHz) {
                return false to "builtin_rate_capped_fallback"
            }
            val expectedRate = if (rawRequestedSampleRateHz > 0) rawRequestedSampleRateHz else configuredSampleRateHz
            if (actualTrackSampleRateHz <= 0 || (expectedRate > 0 && actualTrackSampleRateHz != expectedRate)) {
                return false to "sample_rate_mismatch_src"
            }

            if (liveApi34BitPerfect) {
                return true to if (promotedFrom16Bit) {
                    "android14_bitperfect_promoted_32bit"
                } else {
                    "android14_bitperfect_mixer"
                }
            }
            if (halDirectSupported) {
                return true to if (promotedFrom16Bit) {
                    "hal_direct_pcm_promoted_32bit"
                } else {
                    "hal_direct_pcm"
                }
            }
            if (dapGlobalDirectHal) {
                return true to if (promotedFrom16Bit) {
                    "dap_global_direct_promoted_32bit"
                } else {
                    "dap_global_direct_hal"
                }
            }

            // Strict fallback honesty checks when NO verified Direct / Bit-Perfect HAL is active
            if (routedDeviceSampleRates != null &&
                routedDeviceSampleRates.isNotEmpty() &&
                !routedDeviceSampleRates.contains(actualTrackSampleRateHz)
            ) {
                return false to "device_rate_unsupported_src"
            }

            if (routedDeviceEncodings != null &&
                routedDeviceEncodings.isNotEmpty() &&
                targetFormat == OutputPcmFormat.PCM_32BIT
            ) {
                val supportsHighBitDepth = routedDeviceEncodings.contains(OutputPcmFormat.ENCODING_PCM_32BIT_COMPAT) ||
                    routedDeviceEncodings.contains(OutputPcmFormat.ENCODING_PCM_24BIT_PACKED_COMPAT)
                if (!supportsHighBitDepth) {
                    return false to "device_bitdepth_downsampled_mixer"
                }
            }

            return when {
                vendorFlagApplied && routedDeviceType != AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ->
                    true to if (promotedFrom16Bit) "vendor_direct_promoted_32bit" else "vendor_direct_flag"
                routedDeviceType == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ->
                    false to "speaker_mixer_fallback"
                else -> {
                    if (nativeMixerSampleRateHz > 0 && nativeMixerSampleRateHz != actualTrackSampleRateHz) {
                        false to "audioflinger_mixer_src_${nativeMixerSampleRateHz}hz"
                    } else {
                        false to "audioflinger_unity_0db"
                    }
                }
            }
        }

        private fun buildOutputTopologySignature(rawDevices: Array<out AudioDeviceInfo>): String {
            if (rawDevices.isEmpty()) return "empty"
            return rawDevices.joinToString("|") { dev ->
                "${dev.id}:${dev.type}:${dev.productName}:${dev.sampleRates.contentHashCode()}:${dev.encodings.contentHashCode()}"
            }
        }

        fun probeHardwareCapabilities(
            context: Context,
            forceRefresh: Boolean = false,
        ): HardwareAudioCapabilities =
            probeHardwareCapabilitiesInternal(
                context = context,
                unlockUac2Rates = false,
                forceRefresh = forceRefresh,
            )

        internal fun probeHardwareCapabilitiesInternal(
            context: Context,
            unlockUac2Rates: Boolean,
            forceRefresh: Boolean = false,
        ): HardwareAudioCapabilities {
            val audioManager = context.applicationContext
                .getSystemService(Context.AUDIO_SERVICE) as AudioManager
            val attrs = buildDirectAudioAttributes()
            val rawDevices = runCatching {
                audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            }.getOrDefault(emptyArray())

            val topologySig = buildOutputTopologySignature(rawDevices)
            if (!forceRefresh) {
                val hit = cachedStaticHalProbe
                if (hit != null &&
                    hit.topologySignature == topologySig &&
                    hit.unlockUac2Rates == unlockUac2Rates
                ) {
                    return hit.capabilities
                }
            }

            val deviceInfos = mutableListOf<AudioOutputDeviceInfo>()
            val supportedRates = LinkedHashSet<Int>()
            val directRates = LinkedHashSet<Int>()
            val deviceHardwareRates = LinkedHashSet<Int>()
            val supportedEncodings = LinkedHashSet<String>()

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                probeDirectProfilesApi33(
                    audioManager = audioManager,
                    attrs = attrs,
                    directRates = directRates,
                    supportedRates = supportedRates,
                    supportedEncodings = supportedEncodings,
                )
            }

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                probeBitPerfectMixerAttributesApi34(
                    audioManager = audioManager,
                    rawDevices = rawDevices,
                    directRates = directRates,
                    supportedRates = supportedRates,
                    supportedEncodings = supportedEncodings,
                )
            }

            var wiredConnected = false
            var usbConnected = false

            for (dev in rawDevices) {
                val isWired = isWiredAnalogType(dev.type)
                val isUsb = isUsbAudioType(dev.type)
                val isBt = isBluetoothType(dev.type)
                if (isWired) wiredConnected = true
                if (isUsb) usbConnected = true

                val devRates = dev.sampleRates
                    .filter { it in 44100..768000 }
                    .sorted()
                supportedRates.addAll(devRates)
                if (!isBt) {
                    deviceHardwareRates.addAll(devRates)
                }

                val devEncs = buildList {
                    for (enc in dev.encodings) {
                        encodingToLabel(enc)?.let(::add)
                    }
                }.distinct()
                supportedEncodings.addAll(devEncs)

                val devDirectCapable = !isBt && !isNonDirectAuxiliaryType(dev.type) && directRates.isNotEmpty()
                deviceInfos.add(
                    AudioOutputDeviceInfo(
                        id = dev.id,
                        productName = resolveDeviceName(dev, isDirectHardware = devDirectCapable),
                        type = dev.type,
                        typeLabel = deviceTypeToLabel(dev.type, isDirectHardware = devDirectCapable),
                        isWiredAnalog = isWired,
                        isUsbDac = isUsb,
                        sampleRates = devRates,
                        encodings = devEncs,
                    )
                )
            }

            // Probe 32-bit and 16-bit formats across all Hi-Res clocks including 705_600 & 768_000 Hz
            val probeEncodings = listOf(
                OutputPcmFormat.PCM_32BIT,
                OutputPcmFormat.PCM_24BIT_PACKED,
                OutputPcmFormat.PCM_16BIT,
            )

            for (pcm in probeEncodings) {
                for (rate in STANDARD_HIRES_SAMPLE_RATES) {
                    val fmt = try {
                        AudioFormat.Builder()
                            .setSampleRate(rate)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                            .setEncoding(pcm.encoding)
                            .build()
                    } catch (_: Throwable) {
                        null
                    } ?: continue

                    if (pcm != OutputPcmFormat.PCM_24BIT_PACKED) {
                        val minBuf = try {
                            AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_STEREO, pcm.encoding)
                        } catch (_: Throwable) {
                            AudioTrack.ERROR_BAD_VALUE
                        }
                        if (minBuf > 0) {
                            supportedRates.add(rate)
                            supportedEncodings.add(pcm.wireName)
                        }
                    }

                    if (isDirectPlaybackSupportedCompat(fmt, attrs)) {
                        directRates.add(rate)
                        supportedRates.add(rate)
                        supportedEncodings.add(pcm.wireName)
                    }
                }
            }

            if (dapGlobalDirectProfile.active && directRates.isEmpty()) {
                val maxDapRate = dapGlobalDirectProfile.maxSampleRateHz.coerceAtMost(BUILTIN_MAX_PCM_SAMPLE_RATE_HZ)
                for (rate in STANDARD_HIRES_SAMPLE_RATES) {
                    if (rate <= maxDapRate) {
                        directRates.add(rate)
                        supportedRates.add(rate)
                    }
                }
                supportedEncodings.add(OutputPcmFormat.PCM_32BIT.wireName)
            }

            // Active route precedence: USB DAC -> Wired 3.5mm/4.4mm/Line -> Bluetooth -> Built-in DAP DAC / Speaker
            val preferredActive = deviceInfos.firstOrNull { it.isUsbDac }
                ?: deviceInfos.firstOrNull { it.isWiredAnalog }
                ?: deviceInfos.firstOrNull { isBluetoothType(it.type) }
                ?: deviceInfos.firstOrNull()

            val hasVerifiedDirectProfile = directRates.isNotEmpty()
            val activeType = when {
                preferredActive?.isUsbDac == true -> "usb_dac"
                preferredActive?.isWiredAnalog == true -> "wired_direct"
                preferredActive != null && isBluetoothType(preferredActive.type) -> "bluetooth"
                preferredActive?.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER && !hasVerifiedDirectProfile -> "speaker"
                else -> "builtin_dac"
            }

            val isBluetoothRoute = activeType == "bluetooth"
            val allowUltraHighRates = unlockUac2Rates || activeType == "usb_dac"
            val sortedSupported = if (isBluetoothRoute && preferredActive?.sampleRates?.isNotEmpty() == true) {
                preferredActive.sampleRates.sorted()
            } else {
                val baseRates = supportedRates.sorted().ifEmpty { listOf(44100, 48000) }
                if (allowUltraHighRates) {
                    baseRates
                } else {
                    baseRates.filter { it <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ }.ifEmpty { listOf(44100, 48000) }
                }
            }
            val sortedDirect = if (isBluetoothRoute) {
                emptyList()
            } else {
                val baseDirect = directRates.sorted()
                if (allowUltraHighRates) {
                    baseDirect
                } else {
                    baseDirect.filter { it <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ }
                }
            }
            val encList = supportedEncodings.toList()

            val maxBitDepth = when {
                isBluetoothRoute -> 16
                encList.contains("PCM_32BIT") -> 32
                encList.contains("PCM_24BIT_PACKED") -> 24
                else -> 16
            }

            val cappedDeviceHardwareRates = if (allowUltraHighRates) {
                deviceHardwareRates
            } else {
                deviceHardwareRates.filter { it <= BUILTIN_MAX_PCM_SAMPLE_RATE_HZ }
            }
            val maxHardwareOrDirectRate = sortedDirect.maxOrNull()
                ?: cappedDeviceHardwareRates.maxOrNull()
                ?: sortedSupported.maxOrNull()
                ?: 48000
            val maxSampleRate = if (isBluetoothRoute) {
                preferredActive?.sampleRates?.maxOrNull()?.coerceAtMost(96000) ?: 48000
            } else if (allowUltraHighRates) {
                maxHardwareOrDirectRate
            } else {
                maxHardwareOrDirectRate.coerceAtMost(BUILTIN_MAX_PCM_SAMPLE_RATE_HZ)
            }

            // CRITICAL ROUTE HONESTY & SAFETY INTERLOCK:
            // Only report directPcmSupported = true when Android AudioPolicyManager or Android 14+
            // AudioMixerAttributes genuinely exposes a Direct / Bit-Perfect PCM hardware profile
            // (`sortedDirect.isNotEmpty()`). Shared AudioFlinger mixer routes (stock phone speakers,
            // non-direct 3.5mm jacks, Bluetooth) MUST honestly report directPcmSupported = false
            // (`androidTrackFallback`).
            val directSupported = !isBluetoothRoute && activeType != "speaker" && sortedDirect.isNotEmpty()

            // Built-in Android AudioTrack never decodes raw DoP 0x05/0xFA markers (would play static);
            // DoP capabilities are enabled exclusively when UsbDacHostController attaches via UAC2 usbfs.
            val dop64 = false
            val dop128 = false
            val dop256 = false

            val activeName = when {
                activeType == "speaker" -> "机身内置扬声器"
                preferredActive != null -> {
                    val label = deviceTypeToLabel(preferredActive.type, isDirectHardware = directSupported)
                    if (preferredActive.productName.isNotBlank() && preferredActive.productName != label) {
                        "$label · ${preferredActive.productName}"
                    } else {
                        label
                    }
                }
                directSupported -> "机身内置双 DAC 直通"
                else -> "机身内置音频通道"
            }

            val probedCaps = HardwareAudioCapabilities(
                activeOutputName = activeName,
                activeOutputType = activeType,
                directPcmSupported = directSupported,
                supportedSampleRates = sortedSupported,
                directSampleRates = sortedDirect,
                supportedEncodings = encList,
                maxBitDepth = maxBitDepth,
                maxSampleRateHz = maxSampleRate,
                supportsDop64 = dop64,
                supportsDop128 = dop128,
                supportsDop256 = dop256,
                wiredOutputConnected = wiredConnected,
                usbDacConnected = usbConnected,
                outputDevices = deviceInfos,
                androidApiLevel = Build.VERSION.SDK_INT,
                routedSampleRate = 0,
            )
            synchronized(staticHalProbeCacheLock) {
                cachedStaticHalProbe = CachedStaticHalProbe(
                    topologySignature = topologySig,
                    unlockUac2Rates = unlockUac2Rates,
                    capabilities = probedCaps,
                )
            }
            return probedCaps
        }

        @RequiresApi(Build.VERSION_CODES.TIRAMISU)
        private fun probeDirectProfilesApi33(
            audioManager: AudioManager,
            attrs: AudioAttributes,
            directRates: MutableSet<Int>,
            supportedRates: MutableSet<Int>,
            supportedEncodings: MutableSet<String>,
        ) {
            val profiles = runCatching {
                audioManager.getDirectProfilesForAttributes(attrs)
            }.getOrDefault(emptyList())

            for (profile in profiles) {
                if (profile.encapsulationType != AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE) continue
                val label = encodingToLabel(profile.format) ?: continue
                supportedEncodings.add(label)

                val profileRates = profile.sampleRates
                if (profileRates.isEmpty()) {
                    for (rate in STANDARD_HIRES_SAMPLE_RATES) {
                        val fmt = runCatching {
                            AudioFormat.Builder()
                                .setSampleRate(rate)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                                .setEncoding(profile.format)
                                .build()
                        }.getOrNull() ?: continue
                        if ((AudioManager.getDirectPlaybackSupport(fmt, attrs) and
                                AudioManager.DIRECT_PLAYBACK_BITSTREAM_SUPPORTED) != 0
                        ) {
                            directRates.add(rate)
                            supportedRates.add(rate)
                        }
                    }
                } else {
                    for (rate in profileRates) {
                        if (rate in 44100..768000) {
                            val fmt = runCatching {
                                AudioFormat.Builder()
                                    .setSampleRate(rate)
                                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                                    .setEncoding(profile.format)
                                    .build()
                            }.getOrNull()
                            val bitstreamSupported = fmt == null ||
                                (AudioManager.getDirectPlaybackSupport(fmt, attrs) and
                                    AudioManager.DIRECT_PLAYBACK_BITSTREAM_SUPPORTED) != 0
                            if (bitstreamSupported) {
                                directRates.add(rate)
                            }
                            supportedRates.add(rate)
                        }
                    }
                }
            }
        }

        @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
        private fun probeBitPerfectMixerAttributesApi34(
            audioManager: AudioManager,
            rawDevices: Array<out AudioDeviceInfo>,
            directRates: MutableSet<Int>,
            supportedRates: MutableSet<Int>,
            supportedEncodings: MutableSet<String>,
        ) {
            for (dev in rawDevices) {
                if (isBluetoothType(dev.type) || isNonDirectAuxiliaryType(dev.type)) continue
                val mixerAttrs = runCatching {
                    audioManager.getSupportedMixerAttributes(dev)
                }.getOrDefault(emptyList())
                for (attr in mixerAttrs) {
                    if (attr.mixerBehavior != AudioMixerAttributes.MIXER_BEHAVIOR_BIT_PERFECT) continue
                    val fmt = attr.format
                    encodingToLabel(fmt.encoding)?.let(supportedEncodings::add)
                    val rate = fmt.sampleRate
                    if (rate in 44100..768000) {
                        directRates.add(rate)
                        supportedRates.add(rate)
                    }
                }
            }
        }

        private fun isDirectPlaybackSupportedCompat(
            format: AudioFormat,
            attrs: AudioAttributes,
        ): Boolean {
            return runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    (AudioManager.getDirectPlaybackSupport(format, attrs) and
                        AudioManager.DIRECT_PLAYBACK_BITSTREAM_SUPPORTED) != 0
                } else {
                    @Suppress("DEPRECATION")
                    AudioTrack.isDirectPlaybackSupported(format, attrs)
                }
            }.getOrDefault(false)
        }

        private fun queryNativeMixerSampleRate(audioManager: AudioManager): Int {
            return runCatching {
                audioManager.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE)?.trim()?.toIntOrNull() ?: 0
            }.getOrDefault(0)
        }

        private fun buildDirectAudioAttributes(): AudioAttributes =
            AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build()

        private fun isBluetoothCurrentlyActive(audioManager: AudioManager): Boolean {
            val outputs = runCatching {
                audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            }.getOrDefault(emptyArray())
            val hasUsbOrWired = outputs.any { isUsbAudioType(it.type) || isWiredAnalogType(it.type) }
            if (hasUsbOrWired) return false
            return outputs.any { isBluetoothType(it.type) }
        }

        internal fun isWiredAnalogType(type: Int): Boolean = when (type) {
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            AudioDeviceInfo.TYPE_WIRED_HEADSET,
            AudioDeviceInfo.TYPE_LINE_ANALOG,
            AudioDeviceInfo.TYPE_AUX_LINE,
            AudioDeviceInfo.TYPE_LINE_DIGITAL,
            -> true
            else -> false
        }

        internal fun isUsbAudioType(type: Int): Boolean = when (type) {
            AudioDeviceInfo.TYPE_USB_DEVICE,
            AudioDeviceInfo.TYPE_USB_HEADSET,
            AudioDeviceInfo.TYPE_USB_ACCESSORY,
            -> true
            else -> false
        }

        internal fun isBluetoothType(type: Int): Boolean {
            if (type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP || type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO) {
                return true
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                (type == AudioDeviceInfo.TYPE_BLE_HEADSET || type == AudioDeviceInfo.TYPE_BLE_SPEAKER)
            ) {
                return true
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                type == AudioDeviceInfo.TYPE_BLE_BROADCAST
            ) {
                return true
            }
            return false
        }

        internal fun isNonDirectAuxiliaryType(type: Int): Boolean = when (type) {
            AudioDeviceInfo.TYPE_BUILTIN_EARPIECE,
            AudioDeviceInfo.TYPE_TELEPHONY,
            AudioDeviceInfo.TYPE_REMOTE_SUBMIX,
            AudioDeviceInfo.TYPE_FM,
            AudioDeviceInfo.TYPE_HEARING_AID,
            -> true
            else -> false
        }

        /**
         * Returns `true` ONLY on dedicated portable Hi-Fi DAP hardware (FiiO, HiBy, Shanling,
         * iBasso, Cayin, Astell&Kern, Sony Walkman) so generic phones / emulators never falsely
         * display "机身内置双 DAC".
         */
        fun isDedicatedHifiDapHardware(): Boolean {
            val fingerprint = listOf(Build.MANUFACTURER, Build.BRAND, Build.MODEL, Build.DEVICE)
                .joinToString(" ")
                .lowercase()
            return DEDICATED_DAP_SIGNATURES.any { sig -> fingerprint.contains(sig) }
        }

        private val DEDICATED_DAP_SIGNATURES: List<String> = listOf(
            "fiio", "hiby", "shanling", "ibasso", "cayin", "astell", "iriver",
            "walkman", "nw-a", "nw-zx", "nw-wm", "tempotec", "xduoo", "hidizs",
            "jm21", "m11", "m15", "m17", "m21", "m23", "m27", "r4", "r6", "r8", "rs2", "rs6", "rs8",
            "dx160", "dx170", "dx180", "dx240", "dx260", "dx300", "dx320", "dx340",
            "n3ultra", "n6ii", "n7", "n8ii", "m3x", "m6u", "m8", "m9",
        )

        private fun resolveDeviceName(
            device: AudioDeviceInfo?,
            isDirectHardware: Boolean = true,
        ): String {
            val defaultBuiltin = if (isDirectHardware && isDedicatedHifiDapHardware()) {
                "机身内置双 DAC"
            } else if (isDirectHardware) {
                "机身内置 DAC"
            } else {
                "机身内置音频通道"
            }
            if (device == null) return defaultBuiltin
            if (device.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER && !isDirectHardware) {
                return "机身内置扬声器"
            }
            val name = device.productName?.toString()?.trim().orEmpty()
            return if (name.isNotBlank()) name else deviceTypeToLabel(device.type, isDirectHardware)
        }

        private fun resolveDeviceCategory(
            device: AudioDeviceInfo?,
            isDirectHardware: Boolean = true,
        ): String {
            if (device == null) return "builtin_dac"
            return when {
                isUsbAudioType(device.type) -> "usb_dac"
                isWiredAnalogType(device.type) -> "wired_direct"
                isBluetoothType(device.type) -> "bluetooth"
                device.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ->
                    if (isDirectHardware) "builtin_dac" else "speaker"
                else -> "builtin_dac"
            }
        }

        private fun deviceTypeToLabel(
            type: Int,
            isDirectHardware: Boolean = true,
        ): String = when (type) {
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES -> "3.5mm / 4.4mm 模拟耳机口"
            AudioDeviceInfo.TYPE_WIRED_HEADSET -> "3.5mm 模拟耳机口"
            AudioDeviceInfo.TYPE_LINE_ANALOG -> "Line Out 模拟线性输出"
            AudioDeviceInfo.TYPE_AUX_LINE -> "AUX 模拟输出"
            AudioDeviceInfo.TYPE_LINE_DIGITAL -> "同轴 / 光纤数字输出"
            AudioDeviceInfo.TYPE_USB_DEVICE,
            AudioDeviceInfo.TYPE_USB_HEADSET,
            AudioDeviceInfo.TYPE_USB_ACCESSORY,
            -> "外接 USB-C 解码器"
            AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ->
                if (isDirectHardware && isDedicatedHifiDapHardware()) {
                    "机身内置双 DAC"
                } else {
                    "机身内置扬声器"
                }
            AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
            AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
            -> "蓝牙音频"
            else -> when {
                isBluetoothType(type) -> "蓝牙 LE 音频"
                isDirectHardware && isDedicatedHifiDapHardware() -> "机身内置双 DAC"
                isDirectHardware -> "机身内置 DAC"
                else -> "机身内置音频通道"
            }
        }

        private fun encodingToLabel(encoding: Int): String? {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
                encoding == AudioFormat.ENCODING_DSD
            ) {
                return "DSD_NATIVE"
            }
            return when (encoding) {
                AudioFormat.ENCODING_PCM_16BIT -> "PCM_16BIT"
                OutputPcmFormat.ENCODING_PCM_24BIT_PACKED_COMPAT -> "PCM_24BIT_PACKED"
                OutputPcmFormat.ENCODING_PCM_32BIT_COMPAT -> "PCM_32BIT"
                AudioFormat.ENCODING_PCM_FLOAT -> "PCM_FLOAT"
                else -> null
            }
        }
    }
}
