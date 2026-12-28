package net.cnhifi.hiresdap.audio

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.net.wifi.WifiManager
import android.os.Binder
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import android.util.Log
import android.view.KeyEvent
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.media.VolumeProviderCompat
import androidx.media.app.NotificationCompat.MediaStyle
import androidx.media.session.MediaButtonReceiver
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import net.cnhifi.hiresdap.R
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.stripPrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.ui.components.ThumbDiskCache
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.widget.HiResPlayerAppWidget
import org.json.JSONObject
import java.io.File
import java.lang.ref.WeakReference
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.abs
import kotlin.math.roundToLong

enum class BackgroundTransferKind {
    DOWNLOAD,
    LAN_SYNC,
}

data class PlaybackNotificationMeta(
    val title: String = "",
    val artist: String = "",
    val album: String = "",
    val formatBadge: String = "Bit-Perfect · 0.0 dB",
    val isPlaying: Boolean = false,
    val positionMs: Long = 0L,
    val durationMs: Long = 0L,
    val artwork: Bitmap? = null,
)

interface TransportCommandHandler {
    fun onPlay()
    fun onPause()
    fun onTogglePlay()
    fun onNext()
    fun onPrev()
    fun onStop()
    fun onSeekTo(positionMs: Long)
}

private data class ServiceStreamConfigSnapshot(
    val active: Boolean,
    val sampleRate: Int,
    val channels: Int,
    val bitDepth: Int,
    val wireFormat: String,
    val isDop: Boolean,
    val isDsd: Boolean,
    val trackId: String?,
    val generation: Long,
)

private data class ServicePlaybackStateSnapshot(
    val isPlaying: Boolean,
    val hasActiveTrack: Boolean,
    val trackId: String?,
    val albumId: String?,
    val explicitAlbumTitle: String?,
    val title: String,
    val artist: String,
    val filePath: String?,
    val coverKey: String?,
    val format: String,
    val sourceSampleRate: Int,
    val sourceBitDepth: Int,
    val outputSampleRate: Int,
    val outputFormat: String,
    val outputChannels: Int,
    val positionSecs: Double,
    val durationSecs: Double,
    val bitPerfectMode: Boolean,
    val exclusiveActive: Boolean,
    val directHardwareActive: Boolean,
    val usbUac2Active: Boolean,
    val dopActive: Boolean,
    val activeDeviceName: String,
)

private data class RouteSyncSlice(
    val isRunning: Boolean,
    val isExternalUsbBypassActive: Boolean,
    val isDirectHardware: Boolean,
    val routedSampleRate: Int,
    val isDop: Boolean,
    val routedDeviceName: String,
    val routedDeviceType: String,
)

private data class NotificationRenderFingerprint(
    val title: String,
    val artist: String,
    val album: String,
    val formatBadge: String,
    val isPlaying: Boolean,
    val artworkIdentityHash: Int,
    val artworkGenId: Int,
    val promoteForeground: Boolean,
    val wantsDataSync: Boolean,
)

private data class Uac2RateSnapshot(
    val sampleRate: Int,
    val isDop: Boolean,
    val trackId: String?,
    val generation: Long,
)

private data class ProgressAnchorSample(
    val positionMs: Long,
    val elapsedMs: Long,
    val stateGen: Long,
)

/**
 * Autonomous Foreground MediaPlaybackService for HiResDesk Android DAP v2.0.
 *
 * - 100% self-sufficient when `MainActivity` is in the background or destroyed:
 *   subscribes directly to `"playback:stream-config"` and `"playback:state"`, reconfiguring
 *   `DirectAudioTrackEngine`, resolving album metadata & `ThumbDiskCache` cover art, and
 *   updating `MediaSessionCompat` + Foreground Notification autonomously.
 * - Enforces immediate safety pause on USB-C DAC detach, wired 3.5mm/4.4mm headphone unplug,
 *   or `ACTION_AUDIO_BECOMING_NOISY` so `0.0 dB` full-scale audio NEVER blasts out of built-in output.
 * - Pushes live HAL capabilities (`audio_sync_hal_caps`) to Rust whenever routes change so raw DoP
 *   is strictly blocked over Bluetooth / shared mixer.
 * - Respects `media_keys_enabled` consistently across hardware `MediaSession` callbacks, supports
 *   hold-to-fast-forward/rewind (`repeatCount > 0` stepping ±5s every 4 repeats), and never
 *   intercepts `KEYCODE_VOLUME_UP` / `KEYCODE_VOLUME_DOWN` (REDLINE #0).
 */
class HiResPlaybackService : Service() {

    inner class LocalBinder : Binder() {
        fun getService(): HiResPlaybackService = this@HiResPlaybackService
    }

    private val binder = LocalBinder()
    private val mainHandler = Handler(Looper.getMainLooper())
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val streamControlMutex = Mutex()
    private val halSyncMutex = Mutex()

    private val commandExecutor: ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "HiRes-MediaSessionCmd").apply { isDaemon = true }
    }

    private lateinit var notificationManager: NotificationManager
    private lateinit var audioManager: AudioManager
    private lateinit var mediaSession: MediaSessionCompat
    private var uiPrefs: SharedPreferences? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var commandWakeLock: PowerManager.WakeLock? = null
    private var transferWakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    private val transferLockStateLock = Any()
    private val commandWakeLockGuard = Any()
    private var activeCommandWakeCount: Int = 0
    private val playbackStateMutex = Mutex()
    private val playbackStateSeq = AtomicLong(0L)
    private val activeDownloadTaskIds = ConcurrentHashMap.newKeySet<String>()
    private val manualDownloadRefCount = AtomicInteger(0)
    private val manualLanSyncRefCount = AtomicInteger(0)
    private val latestHardwareLatencyNs = AtomicLong(0L)
    private val lastLatencyObserverDispatchMs = AtomicLong(0L)
    private val pendingObserverLatencyNs = AtomicLong(0L)
    private val latencyObserverDispatchScheduled = AtomicBoolean(false)
    private val lastSafetyPauseElapsedMs = AtomicLong(0L)
    private val lastExplicitPlayElapsedMs = AtomicLong(0L)
    private val resumeOnTransientFocusGain = AtomicBoolean(false)
    private val mediaSessionStateGen = AtomicLong(0L)
    private val pendingProgressReanchor = AtomicReference<ProgressAnchorSample?>(null)

    @Volatile
    private var lanSyncEventActive: Boolean = false

    @Volatile
    private var dataSyncForegroundActive: Boolean = false

    @Volatile
    private var lastDownloadSummary: String = ""

    @Volatile
    private var lastLanSyncSummary: String = ""

    @Volatile
    private var lastUac2RateSnapshot: Uac2RateSnapshot? = null

    lateinit var directAudioEngine: DirectAudioTrackEngine
        private set

    lateinit var usbDacController: UsbDacHostController
        private set

    @Volatile
    private var currentMeta: PlaybackNotificationMeta = PlaybackNotificationMeta()

    @Volatile
    private var isInForeground: Boolean = false

    @Volatile
    private var lastPostedNotificationFingerprint: NotificationRenderFingerprint? = null

    @Volatile
    private var mediaKeysEnabled: Boolean = true

    @Volatile
    private var autoSwitchUsbDac: Boolean = true

    @Volatile
    private var latestStreamConfig: ServiceStreamConfigSnapshot? = null

    @Volatile
    private var lastNativeIsPlaying: Boolean = false

    @Volatile
    private var activeTrackId: String? = null

    @Volatile
    private var lastResolvedRealAlbum: String = ""

    @Volatile
    private var lastArtworkKey: String? = null

    @Volatile
    private var lastArtworkBitmap: Bitmap? = null

    @Volatile
    private var lastKnownPositionMs: Long = 0L

    @Volatile
    private var lastPositionAnchorElapsedMs: Long = SystemClock.elapsedRealtime()

    @Volatile
    private var lastMediaSessionAnchorPosMs: Long = 0L

    @Volatile
    private var lastMediaSessionAnchorElapsedMs: Long = SystemClock.elapsedRealtime()

    @Volatile
    private var lastMediaSessionAnchorPlaying: Boolean = false

    @Volatile
    private var lastSeekTargetMs: Long = -1L

    @Volatile
    private var lastSeekElapsedMs: Long = 0L

    @Volatile
    private var lastSyncedHalCapsHash: Int = 0

    // Hardware key hold-to-FF/RW state (`repeatCount > 0` stepping ±5s every 4 repeats)
    @Volatile
    private var pendingSkipKeyCode: Int = KeyEvent.KEYCODE_UNKNOWN

    @Volatile
    private var pendingSkipDownTime: Long = -1L

    @Volatile
    private var holdSeekEngagedForDown: Boolean = false

    private var pendingTapSkipFallback: Runnable? = null

    private val albumTitleCache = BoundedLruMap<String, String>(MAX_ALBUM_TITLE_CACHE_ENTRIES)
    private val negativeAlbumTitleIds = BoundedLruSet<String>(MAX_ALBUM_TITLE_CACHE_ENTRIES)
    private val albumBriefMissingLogged = AtomicBoolean(false)

    private var noisyReceiverRegistered = false
    private var audioDeviceCallbackRegistered = false
    private var streamConfigUnsubscribe: (() -> Unit)? = null
    private var playbackStateUnsubscribe: (() -> Unit)? = null
    private var playbackProgressUnsubscribe: (() -> Unit)? = null
    private var hardwareDrainUnsubscribe: (() -> Unit)? = null
    private var pipelineUpdatedUnsubscribe: (() -> Unit)? = null
    private var lanSyncStatusUnsubscribe: (() -> Unit)? = null
    private var usbHwVolumeUnsubscribe: (() -> Unit)? = null
    private var gracefulStoppedUnsubscribe: (() -> Unit)? = null

    @Volatile
    private var uacRemoteVolumeBound: Boolean = false

    @Volatile
    private var uacVolumeProvider: VolumeProviderCompat? = null

    @Volatile
    private var uacVolMinDb: Float = -64f

    @Volatile
    private var uacVolMaxDb: Float = 0f

    @Volatile
    private var uacVolCurDb: Float = 0f

    private val dispatchHardwareLatencyObserverRunnable = Runnable {
        latencyObserverDispatchScheduled.set(false)
        val latencyNs = pendingObserverLatencyNs.get()
        lastLatencyObserverDispatchMs.set(SystemClock.elapsedRealtime())
        hardwareLatencyObserver?.let { obs ->
            runCatching { obs.invoke(latencyNs) }
        }
    }

    private val applyProgressReanchorRunnable = Runnable {
        val sample = pendingProgressReanchor.getAndSet(null) ?: return@Runnable
        if (!currentMeta.isPlaying) return@Runnable
        if (mediaSessionStateGen.get() != sample.stateGen) return@Runnable
        val posMs = clampPositionToDuration(sample.positionMs)
        lastKnownPositionMs = posMs
        lastPositionAnchorElapsedMs = sample.elapsedMs
        currentMeta = currentMeta.copy(positionMs = posMs)
        updateMediaSessionPlaybackState(
            isPlaying = true,
            positionMs = posMs,
            anchorElapsedMs = sample.elapsedMs,
        )
    }

    private val pauseIdleStandbyRunnable = Runnable {
        performPauseIdleStandby()
    }

    private val coldMediaButtonGuardRunnable = Runnable {
        settleColdMediaButtonForegroundIfIdle()
    }

    private val prefsChangeListener =
        SharedPreferences.OnSharedPreferenceChangeListener { sp, key ->
            if (key == PREF_HW_MEDIA_KEYS_ENABLED) {
                mediaKeysEnabled = sp.getBoolean(PREF_HW_MEDIA_KEYS_ENABLED, true)
            }
        }

    private val becomingNoisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action != AudioManager.ACTION_AUDIO_BECOMING_NOISY) return
            resumeOnTransientFocusGain.set(false)
            val nowMs = SystemClock.elapsedRealtime()
            val recentlyPaused = (nowMs - lastSafetyPauseElapsedMs.get()) < SAFETY_PAUSE_DEDUP_MS
            if (isCurrentlyPlaying()) {
                triggerUnplugSafetyPause("ACTION_AUDIO_BECOMING_NOISY")
            } else if (!recentlyPaused && ::directAudioEngine.isInitialized) {
                // Defensive hardware pause + cblk flush before Android finishes speaker rerouting
                lastSafetyPauseElapsedMs.set(nowMs)
                directAudioEngine.pauseForUnplugSafety()
            }
            syncHalCapabilitiesAsync(force = true)
        }
    }

    private val audioDeviceCallback = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) {
            if (addedDevices.isNullOrEmpty()) return
            val hasRelevantSink = addedDevices.any { it.isSink }
            if (hasRelevantSink) {
                DirectAudioTrackEngine.invalidateStaticHalProbeCache()
                syncHalCapabilitiesAsync(force = true)
            }
        }

        override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
            if (removedDevices.isNullOrEmpty()) return
            val unpluggedHeadsetOrDac = removedDevices.any { dev ->
                dev.isSink && (
                    DirectAudioTrackEngine.isWiredAnalogType(dev.type) ||
                        DirectAudioTrackEngine.isUsbAudioType(dev.type) ||
                        DirectAudioTrackEngine.isBluetoothType(dev.type)
                    )
            }
            if (unpluggedHeadsetOrDac) {
                // Never auto-resume after a call/alarm if headphones or DAC were unplugged during interruption!
                resumeOnTransientFocusGain.set(false)
                if (isCurrentlyPlaying()) {
                    val labels = removedDevices.joinToString { it.productName?.toString().orEmpty() }
                    triggerUnplugSafetyPause("Audio output device removed ($labels)")
                } else if (::directAudioEngine.isInitialized) {
                    directAudioEngine.pauseForUnplugSafety()
                }
            }
            DirectAudioTrackEngine.invalidateStaticHalProbeCache()
            syncHalCapabilitiesAsync(force = true)
        }
    }

    private val mediaSessionCallback = object : MediaSessionCompat.Callback() {
        override fun onPlay() {
            if (!allowSessionTransportCallback()) return
            dispatchPlay()
        }

        override fun onPause() {
            if (!allowSessionTransportCallback()) return
            dispatchPause()
        }

        override fun onSkipToNext() {
            if (!allowSessionTransportCallback()) return
            dispatchNext()
        }

        override fun onSkipToPrevious() {
            if (!allowSessionTransportCallback()) return
            dispatchPrev()
        }

        override fun onStop() {
            if (!allowSessionTransportCallback()) return
            dispatchStop()
        }

        override fun onFastForward() {
            if (!mediaKeysEnabled && !isSystemUiOrSelfController()) return
            stepSeekByMs(HOLD_SEEK_STEP_MS)
        }

        override fun onRewind() {
            if (!mediaKeysEnabled && !isSystemUiOrSelfController()) return
            stepSeekByMs(-HOLD_SEEK_STEP_MS)
        }

        override fun onSeekTo(pos: Long) {
            dispatchSeek(pos)
        }

        override fun onMediaButtonEvent(mediaButtonEvent: Intent?): Boolean {
            if (mediaButtonEvent == null) return super.onMediaButtonEvent(null)
            val keyEvent = extractKeyEvent(mediaButtonEvent)
                ?: return super.onMediaButtonEvent(mediaButtonEvent)

            // REDLINE #0: NEVER intercept hardware volume keys; 100% delegated to OS / analog DAC attenuator!
            when (keyEvent.keyCode) {
                KeyEvent.KEYCODE_VOLUME_UP,
                KeyEvent.KEYCODE_VOLUME_DOWN,
                KeyEvent.KEYCODE_VOLUME_MUTE,
                -> return false
            }

            if (!mediaKeysEnabled) {
                cancelPendingSkipFallback()
                return true
            }

            return handleHardwareMediaKeyEvent(keyEvent)
        }
    }

    override fun onCreate() {
        super.onCreate()
        activeInstance = WeakReference(this)

        NativeBridge.initIfNeeded(applicationContext)
        ThumbDiskCache.init(applicationContext)

        notificationManager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        audioManager = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        ensureNotificationChannel()

        uiPrefs = applicationContext
            .getSharedPreferences(UI_PREFS_NAME, Context.MODE_PRIVATE)
            .also { sp ->
                mediaKeysEnabled = sp.getBoolean(PREF_HW_MEDIA_KEYS_ENABLED, true)
                sp.registerOnSharedPreferenceChangeListener(prefsChangeListener)
            }

        val powerManager = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = powerManager.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "HiResDesk::ExclusiveAudioPlayback",
        ).apply {
            setReferenceCounted(false)
        }
        commandWakeLock = powerManager.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "HiResDesk::MediaKeyCommand",
        ).apply {
            setReferenceCounted(false)
        }
        transferWakeLock = powerManager.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "HiResDesk::BackgroundDataSync",
        ).apply {
            setReferenceCounted(false)
        }
        runCatching {
            val wifiManager = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            val wifiMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wifiManager.createWifiLock(wifiMode, "HiResDesk::BackgroundDataSync").apply {
                setReferenceCounted(false)
            }
        }.onFailure { err ->
            Log.w(TAG, "WifiLock unavailable: ${err.message}")
        }

        directAudioEngine = DirectAudioTrackEngine(
            context = applicationContext,
            onAudioFocusLost = { permanent -> handleAudioFocusLoss(permanent) },
            onHardwareDrainCompleted = { reason ->
                val handler = hardwareDrainAckHandler
                if (handler != null) {
                    runCatching { handler.invoke(reason) }
                } else if (NativeBridge.isInitialized()) {
                    commandExecutor.execute {
                        runCatching {
                            val payload = JSONObject().put("reason", reason.wireName).toString()
                            NativeBridge.invokeSafe(DirectAudioTrackEngine.CMD_COMPLETE_HARDWARE_DRAIN, payload)
                        }
                    }
                }
            },
            onHardwareLatencyNs = { latencyNs ->
                dispatchHardwareLatencyObserver(latencyNs)
            },
            onAudioFocusGained = {
                handleAudioFocusGain()
            },
        )

        usbDacController = UsbDacHostController(
            context = applicationContext,
            autoAttachOnPlug = false,
            onExclusiveAttachChanged = { attached, productName ->
                if (!attached) {
                    lastUac2RateSnapshot = null
                }
                directAudioEngine.setExternalUsbBypassActive(attached, productName)
                syncHalCapabilitiesAsync(force = true)
            },
            onUsbAudioDeviceUnplugged = { productName, _ ->
                resumeOnTransientFocusGain.set(false)
                lastUac2RateSnapshot = null
                val wasPlayingBeforeUnplug = isCurrentlyPlaying()
                directAudioEngine.setExternalUsbBypassActive(false)
                if (wasPlayingBeforeUnplug) {
                    triggerUnplugSafetyPause("USB-C DAC unplugged ($productName)")
                } else {
                    directAudioEngine.pauseForUnplugSafety()
                }
                syncHalCapabilitiesAsync(force = true)
            },
        ).also { it.startMonitoring() }

        initMediaSession()
        registerNoisyReceiver()
        registerAudioRouteCallback()
        updatePlaybackStateOnly(currentMeta)

        subscribeAutonomousNativeTopics()
        observeRouteAndUsbSafety()
        bootstrapServiceSettingsAndCaps()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent != null) {
            if (Intent.ACTION_MEDIA_BUTTON == intent.action) {
                // MediaButtonReceiver starts this service via ContextCompat.startForegroundService on API 26+.
                // Always satisfy Android's 5-second startForeground contract immediately, then demote cleanly
                // if keys are disabled or the button action leaves playback paused/idle.
                if (!isInForeground) {
                    promoteForegroundSafe(
                        notification = buildNotification(currentMeta),
                        includeMedia = true,
                        includeDataSync = hasActiveBackgroundTransfers(),
                    )
                    mainHandler.removeCallbacks(coldMediaButtonGuardRunnable)
                    mainHandler.postDelayed(coldMediaButtonGuardRunnable, COLD_MEDIA_BUTTON_SETTLE_MS)
                }
                if (!mediaKeysEnabled) {
                    cancelPendingSkipFallback()
                    return START_STICKY
                }
                acquireTransientCommandWakeLock()
                MediaButtonReceiver.handleIntent(mediaSession, intent)
                return START_STICKY
            }
            when (intent.action) {
                ACTION_PLAY,
                ACTION_TOGGLE_PLAY,
                ACTION_NEXT,
                ACTION_PREV,
                -> {
                    // Cold AppWidget PendingIntent.getForegroundService starts must call
                    // startForeground within 5s even if no track is loaded yet.
                    if (!isInForeground) {
                        promoteForegroundSafe(
                            notification = buildNotification(currentMeta),
                            includeMedia = true,
                            includeDataSync = hasActiveBackgroundTransfers(),
                        )
                        mainHandler.removeCallbacks(coldMediaButtonGuardRunnable)
                        mainHandler.postDelayed(coldMediaButtonGuardRunnable, COLD_MEDIA_BUTTON_SETTLE_MS)
                    }
                    when (intent.action) {
                        ACTION_PLAY -> dispatchPlay()
                        ACTION_TOGGLE_PLAY -> dispatchTogglePlay()
                        ACTION_NEXT -> dispatchNext()
                        ACTION_PREV -> dispatchPrev()
                    }
                }
                ACTION_PAUSE -> dispatchPause()
                ACTION_STOP -> {
                    dispatchStop()
                    stopForegroundAndSelf()
                    return START_NOT_STICKY
                }
                ACTION_SYNC_STATE -> {
                    val synced = sanitizeIncomingMeta(pendingMeta ?: currentMeta)
                    applyMetaAndNotification(
                        synced,
                        promoteForeground = synced.isPlaying,
                    )
                    return START_STICKY
                }
            }
        }

        val meta = sanitizeIncomingMeta(pendingMeta ?: currentMeta)
        if (meta.isPlaying) {
            applyMetaAndNotification(meta, promoteForeground = true)
        } else if (isInForeground) {
            applyMetaAndNotification(meta, promoteForeground = false)
        }
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // HiResDapApp.onTrimMemory is the single process-wide dispatcher for
        // ThumbDiskCache.trimMemory(level) and NativeBridge.onTrimMemorySafe(level).
        // Keep only service-local cleanup here to prevent duplicate trim cascades.
        if (level >= TRIM_MEMORY_COMPLETE) {
            albumTitleCache.clear()
            negativeAlbumTitleIds.clear()
        } else if (level >= TRIM_MEMORY_RUNNING_LOW) {
            albumTitleCache.trimToSize(MAX_ALBUM_TITLE_CACHE_ENTRIES / 2)
            negativeAlbumTitleIds.trimToSize(MAX_ALBUM_TITLE_CACHE_ENTRIES / 2)
        }
        if (level >= TRIM_MEMORY_MODERATE && !isCurrentlyPlaying()) {
            lastArtworkKey = null
            lastArtworkBitmap = null
        }
        for (hook in trimMemoryHooks) {
            runCatching { hook(level) }
        }
    }

    override fun onLowMemory() {
        super.onLowMemory()
        // HiResDapApp.onLowMemory handles process-wide ThumbDiskCache & NativeBridge trims;
        // keep service-local cleanup idempotent here.
        albumTitleCache.clear()
        negativeAlbumTitleIds.clear()
        if (!isCurrentlyPlaying()) {
            lastArtworkKey = null
            lastArtworkBitmap = null
        }
        for (hook in trimMemoryHooks) {
            runCatching { hook(TRIM_MEMORY_RUNNING_CRITICAL) }
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        super.onTaskRemoved(rootIntent)
        savePlaybackSessionAsync()
        if (!isCurrentlyPlaying() && !hasActiveBackgroundTransfers()) {
            stopForegroundAndSelf()
        }
    }

    override fun onDestroy() {
        savePlaybackSessionAsync()
        cancelPendingSkipFallback()
        resumeOnTransientFocusGain.set(false)

        streamConfigUnsubscribe?.invoke()
        streamConfigUnsubscribe = null
        playbackStateUnsubscribe?.invoke()
        playbackStateUnsubscribe = null
        playbackProgressUnsubscribe?.invoke()
        playbackProgressUnsubscribe = null
        hardwareDrainUnsubscribe?.invoke()
        hardwareDrainUnsubscribe = null
        pipelineUpdatedUnsubscribe?.invoke()
        pipelineUpdatedUnsubscribe = null
        lanSyncStatusUnsubscribe?.invoke()
        lanSyncStatusUnsubscribe = null
        usbHwVolumeUnsubscribe?.invoke()
        usbHwVolumeUnsubscribe = null
        gracefulStoppedUnsubscribe?.invoke()
        gracefulStoppedUnsubscribe = null

        mainHandler.removeCallbacks(dispatchHardwareLatencyObserverRunnable)
        latencyObserverDispatchScheduled.set(false)
        mainHandler.removeCallbacks(applyProgressReanchorRunnable)
        pendingProgressReanchor.set(null)
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        mainHandler.removeCallbacks(coldMediaButtonGuardRunnable)

        runCatching { uiPrefs?.unregisterOnSharedPreferenceChangeListener(prefsChangeListener) }
        unregisterAudioRouteCallback()
        unregisterNoisyReceiver()
        releaseWakeLock()
        forceReleaseCommandWakeLock()
        releaseTransferLocks()
        ThumbDiskCache.setPinnedCoverSource(null)

        serviceScope.cancel()
        runCatching { usbDacController.stopMonitoring() }
        runCatching { directAudioEngine.release() }
        runCatching {
            mediaSession.isActive = false
            mediaSession.release()
        }
        commandExecutor.shutdownNow()
        if (activeInstance?.get() === this) {
            activeInstance = null
        }
        super.onDestroy()
    }

    // ========================================================================
    // Public Control & Configuration Methods for MainActivity / @dap-w20-kt-hub
    // ========================================================================

    fun updatePlaybackMeta(meta: PlaybackNotificationMeta) {
        val sanitized = sanitizeIncomingMeta(meta)
        pendingMeta = sanitized
        runOnMainThread {
            applyMetaAndNotification(sanitized, promoteForeground = sanitized.isPlaying)
        }
    }

    fun setDacLockDelayMs(delayMs: Int) {
        directAudioEngine.setDacLockDelayMs(delayMs)
    }

    fun setAntiPopDrainEnabled(enabled: Boolean) {
        directAudioEngine.setAntiPopDrainEnabled(enabled)
    }

    fun setMediaKeysEnabled(enabled: Boolean) {
        mediaKeysEnabled = enabled
    }

    fun isMediaKeysEnabled(): Boolean = mediaKeysEnabled

    fun setAutoSwitchUsbDac(enabled: Boolean) {
        autoSwitchUsbDac = enabled
        usbDacController.setAutoAttachOnPlug(enabled)
    }

    fun applyAudioSettings(
        dacLockDelayMs: Int,
        antiPopDrainEnabled: Boolean = true,
        mediaKeysEnabled: Boolean = true,
        autoSwitchUsbDac: Boolean = true,
    ) {
        setDacLockDelayMs(dacLockDelayMs)
        setAntiPopDrainEnabled(antiPopDrainEnabled)
        setMediaKeysEnabled(mediaKeysEnabled)
        setAutoSwitchUsbDac(autoSwitchUsbDac)
    }

    fun flushForSeek() {
        directAudioEngine.flushForSeek()
    }

    fun getLatestHardwareLatencyNs(): Long =
        if (::directAudioEngine.isInitialized) {
            directAudioEngine.getLastReportedLatencyNs()
        } else {
            latestHardwareLatencyNs.get()
        }

    /**
     * Dispatches hardware latency updates to UI/Compose observers strictly on [mainHandler]
     * throttled to `>= 250ms` so the `-19` real-time audio thread never contends on Compose's
     * global `SnapshotKt.lock`.
     */
    private fun dispatchHardwareLatencyObserver(latencyNs: Long) {
        val clamped = latencyNs.coerceAtLeast(0L)
        latestHardwareLatencyNs.set(clamped)
        if (hardwareLatencyObserver == null) return

        val nowMs = SystemClock.elapsedRealtime()
        val elapsedMs = nowMs - lastLatencyObserverDispatchMs.get()
        if (Looper.myLooper() == Looper.getMainLooper() &&
            elapsedMs >= HARDWARE_LATENCY_OBSERVER_MIN_INTERVAL_MS - HARDWARE_LATENCY_JITTER_ALLOWANCE_MS
        ) {
            lastLatencyObserverDispatchMs.set(nowMs)
            pendingObserverLatencyNs.set(clamped)
            hardwareLatencyObserver?.let { obs ->
                runCatching { obs.invoke(clamped) }
            }
            return
        }

        pendingObserverLatencyNs.set(clamped)
        if (latencyObserverDispatchScheduled.compareAndSet(false, true)) {
            val delayMs = (HARDWARE_LATENCY_OBSERVER_MIN_INTERVAL_MS - elapsedMs).coerceAtLeast(0L)
            if (delayMs > 0L) {
                mainHandler.postDelayed(dispatchHardwareLatencyObserverRunnable, delayMs)
            } else {
                mainHandler.post(dispatchHardwareLatencyObserverRunnable)
            }
        }
    }

    /**
     * Acquires a ref-counted `WifiLock` + `PARTIAL_WAKE_LOCK` + `dataSync` notification state
     * so Android Doze never kills 4 GB downloads or LAN Wi-Fi uploads when the screen turns off.
     */
    fun acquireTransferLock(kind: BackgroundTransferKind, summary: String = "") {
        synchronized(transferLockStateLock) {
            when (kind) {
                BackgroundTransferKind.DOWNLOAD -> {
                    manualDownloadRefCount.incrementAndGet()
                    if (summary.isNotBlank()) lastDownloadSummary = summary
                }
                BackgroundTransferKind.LAN_SYNC -> {
                    manualLanSyncRefCount.incrementAndGet()
                    if (summary.isNotBlank()) lastLanSyncSummary = summary
                }
            }
        }
        reconcileTransferForegroundAndLocks()
    }

    fun releaseTransferLock(kind: BackgroundTransferKind) {
        synchronized(transferLockStateLock) {
            when (kind) {
                BackgroundTransferKind.DOWNLOAD -> {
                    manualDownloadRefCount.updateAndGet { cur -> (cur - 1).coerceAtLeast(0) }
                }
                BackgroundTransferKind.LAN_SYNC -> {
                    manualLanSyncRefCount.updateAndGet { cur -> (cur - 1).coerceAtLeast(0) }
                }
            }
        }
        reconcileTransferForegroundAndLocks()
    }

    fun hasActiveBackgroundTransfers(): Boolean = synchronized(transferLockStateLock) {
        activeDownloadTaskIds.isNotEmpty() ||
            manualDownloadRefCount.get() > 0 ||
            manualLanSyncRefCount.get() > 0 ||
            lanSyncEventActive
    }

    fun isDataSyncForegroundActive(): Boolean = dataSyncForegroundActive

    /**
     * Immediately updates `MediaSessionCompat` `PlaybackStateCompat` to [positionMs] and records
     * a seek anchor so Android 13+ SystemUI and Bluetooth AVRCP scrub bars never snap back to
     * stale pre-seek timestamps while Rust/AudioTrack settle.
     */
    fun notifySeekPosition(positionMs: Long) {
        val clamped = clampPositionToDuration(positionMs)
        recordImmediateSeekAnchor(clamped)
        val seekGen = mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        runOnMainThread {
            if (mediaSessionStateGen.get() != seekGen) return@runOnMainThread
            val updated = currentMeta.copy(positionMs = clamped)
            currentMeta = updated
            pendingMeta = updated
            updateMediaSessionPlaybackState(
                isPlaying = updated.isPlaying,
                positionMs = clamped,
            )
        }
    }

    fun syncHalCapabilitiesNow() {
        syncHalCapabilitiesAsync(force = true)
    }

    fun savePlaybackSessionNow() {
        savePlaybackSessionAsync()
    }

    // ========================================================================
    // Autonomous Native Event Subscriptions & Background Stream Management
    // ========================================================================

    private fun subscribeAutonomousNativeTopics() {
        streamConfigUnsubscribe?.invoke()
        playbackStateUnsubscribe?.invoke()
        playbackProgressUnsubscribe?.invoke()
        hardwareDrainUnsubscribe?.invoke()
        pipelineUpdatedUnsubscribe?.invoke()
        lanSyncStatusUnsubscribe?.invoke()

        streamConfigUnsubscribe = NativeBridge.subscribeTopic("playback:stream-config") { payloadJson ->
            val parsed = parseStreamConfigSnapshot(payloadJson) ?: return@subscribeTopic
            latestStreamConfig = parsed
            serviceScope.launch {
                applyAutonomousStreamConfig(parsed)
            }
        }

        playbackStateUnsubscribe = NativeBridge.subscribeTopic("playback:state") { payloadJson ->
            val snap = parsePlaybackStateSnapshot(payloadJson) ?: return@subscribeTopic
            val seq = playbackStateSeq.incrementAndGet()
            serviceScope.launch {
                playbackStateMutex.withLock {
                    if (seq != playbackStateSeq.get()) return@withLock
                    handleAutonomousPlaybackState(snap, seq)
                }
            }
        }

        playbackProgressUnsubscribe = NativeBridge.subscribeTopic(TOPIC_PLAYBACK_PROGRESS) { payloadJson ->
            handleAutonomousPlaybackProgress(payloadJson)
        }

        // Wave 2 hook: Rust signals two-phase hardware tail drain on RateSwitch / StreamEos
        hardwareDrainUnsubscribe = NativeBridge.subscribeTopic(TOPIC_HARDWARE_DRAIN) { payloadJson ->
            val reason = runCatching {
                val obj = JSONObject(payloadJson)
                HardwareDrainReason.fromWire(obj.optString("reason", ""))
            }.getOrNull() ?: return@subscribeTopic
            directAudioEngine.requestHardwareDrain(reason)
        }

        // Autonomous download pipeline Doze protection (WifiLock + PARTIAL_WAKE_LOCK + dataSync)
        pipelineUpdatedUnsubscribe = NativeBridge.subscribeTopic(TOPIC_PIPELINE_UPDATED) { payloadJson ->
            handlePipelineUpdatedPayload(payloadJson)
        }

        // Autonomous LAN Wi-Fi sync Doze protection (WifiLock + PARTIAL_WAKE_LOCK + dataSync)
        lanSyncStatusUnsubscribe = NativeBridge.subscribeTopic(TOPIC_LAN_SYNC_STATUS) { payloadJson ->
            handleLanSyncStatusPayload(payloadJson)
        }

        // External USB-C UAC1/UAC2 hardware register volume -> screen-off VolumeProviderCompat sync
        usbHwVolumeUnsubscribe = NativeBridge.subscribeTopic(TOPIC_USB_HW_VOLUME_CHANGED) { payloadJson ->
            handleUsbHardwareVolumeEvent(payloadJson)
        }

        // Immediate sleep-timer / track-end / album-end graceful stop power-down (zero 3-min wait)
        gracefulStoppedUnsubscribe = NativeBridge.subscribeTopic(TOPIC_GRACEFUL_STOPPED) {
            performImmediateGracefulStopPowerDown()
        }
    }

    private fun handleUsbHardwareVolumeEvent(payloadJson: String) {
        runCatching {
            val obj = JSONObject(payloadJson)
            val supported = obj.optBoolean("supported", false)
            val minDb = obj.optDouble("minDb", -64.0).let { if (it.isFinite()) it.toFloat() else -64f }
            val maxDb = obj.optDouble("maxDb", 0.0).let { if (it.isFinite()) it.toFloat() else 0f }
            val curDb = obj.optDouble("currentDb", 0.0).let { if (it.isFinite()) it.toFloat() else 0f }
            updateMediaSessionUacVolumeBinding(
                supported = supported && usbDacController.state.value.exclusiveAttached,
                minDb = minDb,
                maxDb = maxDb,
                curDb = curDb,
            )
        }
    }

    private fun updateMediaSessionUacVolumeBinding(
        supported: Boolean,
        minDb: Float = uacVolMinDb,
        maxDb: Float = uacVolMaxDb,
        curDb: Float = uacVolCurDb,
    ) {
        if (!::mediaSession.isInitialized) return
        uacVolMinDb = minDb
        uacVolMaxDb = maxDb.coerceAtLeast(minDb + 1f)
        uacVolCurDb = curDb.coerceIn(minDb, uacVolMaxDb)
        val normalizedStep = (((uacVolCurDb - uacVolMinDb) / (uacVolMaxDb - uacVolMinDb)) * UAC_VOLUME_PROVIDER_MAX_STEPS)
            .roundToLong()
            .toInt()
            .coerceIn(0, UAC_VOLUME_PROVIDER_MAX_STEPS)

        runOnMainThread {
            if (!::mediaSession.isInitialized) return@runOnMainThread
            if (supported) {
                val existing = uacVolumeProvider
                if (uacRemoteVolumeBound && existing != null) {
                    existing.currentVolume = normalizedStep
                } else {
                    val provider = object : VolumeProviderCompat(
                        VOLUME_CONTROL_ABSOLUTE,
                        UAC_VOLUME_PROVIDER_MAX_STEPS,
                        normalizedStep,
                    ) {
                        override fun onAdjustVolume(direction: Int) {
                            if (direction == 0) return
                            val step = if (direction > 0) 1 else -1
                            executeNativeCommandWithWakeGuard {
                                NativeBridge.invokeSafe(
                                    "uac_step_hw_volume",
                                    JSONObject().put("delta", step).toString(),
                                )
                            }
                        }

                        override fun onSetVolumeTo(volume: Int) {
                            val ratio = volume.coerceIn(0, UAC_VOLUME_PROVIDER_MAX_STEPS).toFloat() /
                                UAC_VOLUME_PROVIDER_MAX_STEPS.toFloat()
                            val targetDb = uacVolMinDb + ratio * (uacVolMaxDb - uacVolMinDb)
                            executeNativeCommandWithWakeGuard {
                                NativeBridge.invokeSafe(
                                    "uac_set_hw_volume",
                                    JSONObject().put("volumeDb", targetDb.toDouble()).toString(),
                                )
                            }
                        }
                    }
                    uacVolumeProvider = provider
                    uacRemoteVolumeBound = true
                    runCatching { mediaSession.setPlaybackToRemote(provider) }
                }
            } else if (uacRemoteVolumeBound) {
                uacRemoteVolumeBound = false
                uacVolumeProvider = null
                runCatching { mediaSession.setPlaybackToLocal(AudioManager.STREAM_MUSIC) }
            }
        }
    }

    private fun performImmediateGracefulStopPowerDown() {
        Log.i(TAG, "Graceful sleep-timer stop completed -> powering down DAC rails & WakeLock immediately")
        resumeOnTransientFocusGain.set(false)
        lastNativeIsPlaying = false
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        releaseWakeLock()
        forceReleaseCommandWakeLock()
        savePlaybackSessionAsync()

        if (::directAudioEngine.isInitialized) {
            directAudioEngine.stopStream()
            directAudioEngine.abandonAudioFocusIfIdle()
        }

        val stoppedMeta = currentMeta.copy(isPlaying = false)
        currentMeta = stoppedMeta
        pendingMeta = stoppedMeta
        runOnMainThread {
            updatePlaybackStateOnly(stoppedMeta)
            HiResPlayerAppWidget.pushUpdate(applicationContext, stoppedMeta)
            if (isInForeground && !hasActiveBackgroundTransfers()) {
                runCatching {
                    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_DETACH)
                }
                isInForeground = false
                dataSyncForegroundActive = false
            }
        }
    }

    private fun handlePipelineUpdatedPayload(payloadJson: String) {
        runCatching {
            val root = JSONObject(payloadJson)
            var changed = false
            val tasksArr = root.optJSONArray("tasks")
            if (tasksArr != null) {
                val nextActive = HashSet<String>()
                var summary = ""
                for (i in 0 until tasksArr.length()) {
                    val t = tasksArr.optJSONObject(i) ?: continue
                    val id = t.optNonBlankString("id") ?: continue
                    val stage = t.optString("stage", "")
                    if (isActiveDownloadStage(stage)) {
                        nextActive.add(id)
                        if (summary.isEmpty()) {
                            summary = t.optNonBlankString("albumTitle") ?: t.optString("message", "")
                        }
                    }
                }
                synchronized(transferLockStateLock) {
                    if (activeDownloadTaskIds != nextActive) {
                        activeDownloadTaskIds.clear()
                        activeDownloadTaskIds.addAll(nextActive)
                        changed = true
                    }
                    if (summary.isNotBlank() && summary != lastDownloadSummary) {
                        lastDownloadSummary = summary
                        changed = true
                    }
                }
            } else {
                val task = root.optJSONObject("task") ?: root
                val id = task.optNonBlankString("id")
                val stage = task.optString("stage", "")
                if (id != null) {
                    val isActive = isActiveDownloadStage(stage)
                    synchronized(transferLockStateLock) {
                        if (isActive) {
                            if (activeDownloadTaskIds.add(id)) changed = true
                            val title = task.optNonBlankString("albumTitle")
                            if (!title.isNullOrBlank() && title != lastDownloadSummary) {
                                lastDownloadSummary = title
                                changed = true
                            }
                        } else {
                            if (activeDownloadTaskIds.remove(id)) changed = true
                        }
                    }
                }
            }
            if (changed) {
                reconcileTransferForegroundAndLocks()
            }
        }
    }

    private fun handleLanSyncStatusPayload(payloadJson: String) {
        runCatching {
            val obj = JSONObject(payloadJson)
            val running = obj.optBoolean("running", false)
            val currentFile = obj.optNonBlankString("currentFile")
            val received = obj.optInt("receivedFiles", 0)
            val summary = when {
                !running -> ""
                !currentFile.isNullOrBlank() -> "正在接收：$currentFile"
                received > 0 -> "局域网 Wi-Fi 同步中 · 已接收 $received 个文件"
                else -> "局域网 Wi-Fi 同步服务运行中"
            }
            val changed = synchronized(transferLockStateLock) {
                val c = (lanSyncEventActive != running) || (summary != lastLanSyncSummary)
                lanSyncEventActive = running
                lastLanSyncSummary = summary
                c
            }
            if (changed) {
                reconcileTransferForegroundAndLocks()
            }
        }
    }

    private fun observeRouteAndUsbSafety() {
        // 1. Live routeState slice -> push real directPcmSupported / routedSampleRate to Rust
        serviceScope.launch {
            directAudioEngine.routeState
                .map { r ->
                    RouteSyncSlice(
                        isRunning = r.isRunning,
                        isExternalUsbBypassActive = r.isExternalUsbBypassActive,
                        isDirectHardware = r.isDirectHardware,
                        routedSampleRate = r.routedSampleRate,
                        isDop = r.isDop,
                        routedDeviceName = r.routedDeviceName,
                        routedDeviceType = r.routedDeviceType,
                    )
                }
                .distinctUntilChanged()
                .collect {
                    syncHalCapabilitiesSuspend(force = false)
                }
        }

        // 2. USB-C DAC attach / detach safety interlock & background auto-connect
        serviceScope.launch {
            var prevExclusive = usbDacController.state.value.exclusiveAttached
            var prevConnected = usbDacController.state.value.connected
            var prevUnplugGen = usbDacController.state.value.unplugGeneration

            usbDacController.state.collect { usbState ->
                val unplugged = usbState.unplugGeneration != prevUnplugGen ||
                    (prevExclusive && !usbState.exclusiveAttached) ||
                    (prevConnected && !usbState.connected)

                prevExclusive = usbState.exclusiveAttached
                prevConnected = usbState.connected
                prevUnplugGen = usbState.unplugGeneration

                if (unplugged) {
                    resumeOnTransientFocusGain.set(false)
                    lastUac2RateSnapshot = null
                    updateMediaSessionUacVolumeBinding(supported = false)
                    if (isCurrentlyPlaying()) {
                        directAudioEngine.setExternalUsbBypassActive(false)
                        triggerUnplugSafetyPause("USB-C DAC state disconnected")
                    } else if (directAudioEngine.routeState.value.isExternalUsbBypassActive) {
                        directAudioEngine.setExternalUsbBypassActive(false)
                    }
                } else if (usbState.exclusiveAttached) {
                    val lastCfg = lastUac2RateSnapshot
                    directAudioEngine.setExternalUsbBypassActive(
                        active = true,
                        usbDeviceName = usbState.productName,
                        activeSampleRateHz = lastCfg?.sampleRate ?: 0,
                        isDop = lastCfg?.isDop ?: false,
                    )
                    // Probe live FEATURE_UNIT hardware volume support for screen-off volume keys
                    runCatching {
                        val rawVol = NativeBridge.invokeSafe("uac_get_hw_volume", "{}")
                        unwrapEnvelopeObject(rawVol)?.let { volObj ->
                            handleUsbHardwareVolumeEvent(volObj.toString())
                        }
                    }
                } else if (!usbState.exclusiveAttached && directAudioEngine.routeState.value.isExternalUsbBypassActive) {
                    lastUac2RateSnapshot = null
                    updateMediaSessionUacVolumeBinding(supported = false)
                    directAudioEngine.setExternalUsbBypassActive(false)
                }

                syncHalCapabilitiesSuspend(force = true)
            }
        }
    }

    private fun bootstrapServiceSettingsAndCaps() {
        serviceScope.launch {
            // 1. Load persisted settings (dacLockDelayMs, antiPopDrainEnabled, mediaKeysEnabled, autoSwitchUsbDac)
            runCatching {
                val raw = NativeBridge.invokeSafe("settings_get", "{}")
                val dataObj = unwrapEnvelopeObject(raw)
                if (dataObj != null) {
                    directAudioEngine.setDacLockDelayMs(dataObj.optInt("dacLockDelayMs", 150))
                    directAudioEngine.setAntiPopDrainEnabled(dataObj.optBoolean("antiPopDrainEnabled", true))
                    if (dataObj.has("mediaKeysEnabled")) {
                        mediaKeysEnabled = dataObj.optBoolean("mediaKeysEnabled", mediaKeysEnabled)
                    }
                    if (dataObj.has("autoSwitchUsbDac")) {
                        setAutoSwitchUsbDac(dataObj.optBoolean("autoSwitchUsbDac", true))
                    }
                }
            }

            // 2. Push initial real HAL capabilities (`routedSampleRate = 0`, Bluetooth DoP interlock) to Rust
            syncHalCapabilitiesSuspend(force = true)

            // 3. Hydrate initial playback state so screen-off / restarted service has exact metadata
            runCatching {
                val raw = NativeBridge.invokeSafe("playback_get_state", "{}")
                val stateObj = unwrapEnvelopeObject(raw)
                if (stateObj != null) {
                    val snap = parsePlaybackStateObject(stateObj)
                    if (snap.hasActiveTrack || snap.isPlaying) {
                        val seq = playbackStateSeq.incrementAndGet()
                        playbackStateMutex.withLock {
                            if (seq == playbackStateSeq.get()) {
                                handleAutonomousPlaybackState(snap, seq)
                            }
                        }
                    }
                }
            }
        }
    }

    private suspend fun applyAutonomousStreamConfig(cfg: ServiceStreamConfigSnapshot) {
        streamControlMutex.withLock {
            val usbState = usbDacController.state.value
            if (!cfg.active) {
                if (!usbState.exclusiveAttached) {
                    directAudioEngine.stopStream()
                }
                return
            }

            if (isWithinUnplugSafetyFreezeWindow()) {
                Log.i(TAG, "Suppressed stale stream-config auto-start during unplug safety freeze window")
                if (!usbState.exclusiveAttached) {
                    directAudioEngine.pauseForUnplugSafety()
                }
                return
            }

            if (usbState.exclusiveAttached) {
                // Rust `StreamConfigHook` drives `Uac2Driver` automatically on cross-track rate
                // switches when USB exclusive mode is attached; keep Kotlin strictly mirroring
                // route state (never open AudioTrack or issue duplicate USB reconfigure calls).
                val carrierRate = resolveCarrierSampleRate(cfg.sampleRate, cfg.isDop)
                val nextSnap = Uac2RateSnapshot(
                    sampleRate = carrierRate,
                    isDop = cfg.isDop,
                    trackId = cfg.trackId,
                    generation = cfg.generation,
                )
                val specChanged = lastUac2RateSnapshot?.sampleRate != nextSnap.sampleRate ||
                    lastUac2RateSnapshot?.isDop != nextSnap.isDop
                lastUac2RateSnapshot = nextSnap
                directAudioEngine.setExternalUsbBypassActive(
                    active = true,
                    usbDeviceName = usbState.productName,
                    activeSampleRateHz = carrierRate,
                    isDop = cfg.isDop,
                    sourceBitDepth = cfg.bitDepth,
                )
                if (specChanged) {
                    syncHalCapabilitiesSuspend(force = false)
                }
                return
            }

            val carrierRate = resolveCarrierSampleRate(cfg.sampleRate, cfg.isDop)
            if (carrierRate <= 0) return

            val targetConfig = DirectStreamConfig(
                sampleRateHz = carrierRate,
                channelCount = cfg.channels.coerceIn(1, 2),
                format = OutputPcmFormat.fromSpec(cfg.bitDepth, cfg.wireFormat),
                isDop = cfg.isDop,
            )

            val route = directAudioEngine.routeState.value
            when {
                !route.isRunning -> directAudioEngine.startStream(targetConfig)
                directAudioEngine.getActiveStreamConfig() != targetConfig ->
                    directAudioEngine.reconfigureStream(targetConfig)
                !directAudioEngine.isStreamActivelyPlaying() && (lastNativeIsPlaying || currentMeta.isPlaying) ->
                    directAudioEngine.reconfigureStream(targetConfig)
            }
        }
    }

    private suspend fun handleAutonomousPlaybackState(
        snap: ServicePlaybackStateSnapshot,
        seq: Long,
    ) {
        if (snap.isPlaying && isWithinUnplugSafetyFreezeWindow()) {
            Log.i(TAG, "Ignoring stale in-flight isPlaying=true state during unplug safety freeze window")
            if (::directAudioEngine.isInitialized) {
                directAudioEngine.pauseForUnplugSafety()
            }
            return
        }

        val wasPlaying = lastNativeIsPlaying
        lastNativeIsPlaying = snap.isPlaying
        if (wasPlaying && !snap.isPlaying) {
            savePlaybackSessionAsync()
        }

        // 1. Reconcile DirectAudioTrackEngine autonomously
        streamControlMutex.withLock {
            val usbState = usbDacController.state.value
            if (snap.usbUac2Active || usbState.exclusiveAttached) {
                if (snap.isPlaying) {
                    directAudioEngine.ensureAudioFocus()
                } else if (!resumeOnTransientFocusGain.get()) {
                    directAudioEngine.abandonAudioFocusIfIdle()
                }
                val usbName = usbState.productName.ifBlank { snap.activeDeviceName }
                val cfg = latestStreamConfig?.takeIf {
                    it.active && (it.trackId == null || snap.trackId == null || it.trackId == snap.trackId)
                }
                val rawRate = cfg?.sampleRate
                    ?: snap.outputSampleRate.takeIf { it > 0 }
                    ?: snap.sourceSampleRate.takeIf { it > 0 }
                    ?: 0
                val isDop = cfg?.isDop ?: snap.dopActive
                val carrierRate = resolveCarrierSampleRate(rawRate, isDop)
                val bitDepth = cfg?.bitDepth ?: snap.sourceBitDepth.takeIf { it > 0 } ?: 0
                val nextSnap = Uac2RateSnapshot(
                    sampleRate = carrierRate,
                    isDop = isDop,
                    trackId = cfg?.trackId ?: snap.trackId,
                    generation = cfg?.generation ?: (lastUac2RateSnapshot?.generation ?: 0L),
                )
                val specChanged = carrierRate > 0 && (
                    lastUac2RateSnapshot?.sampleRate != nextSnap.sampleRate ||
                        lastUac2RateSnapshot?.isDop != nextSnap.isDop
                    )
                if (carrierRate > 0) {
                    lastUac2RateSnapshot = nextSnap
                }
                directAudioEngine.setExternalUsbBypassActive(
                    active = true,
                    usbDeviceName = usbName,
                    activeSampleRateHz = carrierRate,
                    isDop = isDop,
                    sourceBitDepth = bitDepth,
                )
                if (specChanged) {
                    syncHalCapabilitiesAsync(force = false)
                }
            } else {
                if (directAudioEngine.routeState.value.isExternalUsbBypassActive) {
                    lastUac2RateSnapshot = null
                    directAudioEngine.setExternalUsbBypassActive(false)
                }

                if (!snap.hasActiveTrack) {
                    if (directAudioEngine.routeState.value.isRunning) {
                        directAudioEngine.stopStream()
                    }
                } else if (!snap.isPlaying) {
                    val route = directAudioEngine.routeState.value
                    if (route.isRunning && !route.isPaused) {
                        directAudioEngine.pauseStream()
                    }
                } else {
                    val cfg = latestStreamConfig?.takeIf {
                        it.active && (it.trackId == null || snap.trackId == null || it.trackId == snap.trackId)
                    }
                    val rawRate = cfg?.sampleRate
                        ?: snap.outputSampleRate.takeIf { it > 0 }
                        ?: snap.sourceSampleRate.takeIf { it > 0 }
                        ?: 44_100
                    val isDop = cfg?.isDop ?: snap.dopActive
                    val carrierRate = resolveCarrierSampleRate(rawRate, isDop)
                    if (carrierRate > 0) {
                        val channels = (cfg?.channels ?: snap.outputChannels).coerceIn(1, 2)
                        val bitDepth = cfg?.bitDepth
                            ?: if (snap.outputFormat.contains("32")) 32 else snap.sourceBitDepth.takeIf { it > 0 } ?: 32
                        val wireFormat = cfg?.wireFormat?.takeIf { it.isNotBlank() }
                            ?: snap.outputFormat.takeIf { it.isNotBlank() }

                        val targetConfig = DirectStreamConfig(
                            sampleRateHz = carrierRate,
                            channelCount = channels,
                            format = OutputPcmFormat.fromSpec(bitDepth, wireFormat),
                            isDop = isDop,
                        )
                        val route = directAudioEngine.routeState.value
                        when {
                            !route.isRunning -> directAudioEngine.startStream(targetConfig)
                            directAudioEngine.getActiveStreamConfig() != targetConfig ->
                                directAudioEngine.reconfigureStream(targetConfig)
                            route.isPaused || !directAudioEngine.isStreamActivelyPlaying() -> {
                                directAudioEngine.resumeStream()
                                if (!directAudioEngine.isStreamActivelyPlaying()) {
                                    directAudioEngine.reconfigureStream(targetConfig)
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Refresh MediaSessionCompat & Foreground Notification autonomously
        if (!snap.hasActiveTrack && !snap.isPlaying) {
            activeTrackId = null
            lastResolvedRealAlbum = ""
            resumeOnTransientFocusGain.set(false)
            mediaSessionStateGen.incrementAndGet()
            pendingProgressReanchor.set(null)
            runOnMainThread {
                if (seq != playbackStateSeq.get()) return@runOnMainThread
                mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
                updateWakeLock(false)
                if (::directAudioEngine.isInitialized) {
                    directAudioEngine.abandonAudioFocusIfIdle()
                }
                val idleMeta = PlaybackNotificationMeta(isPlaying = false)
                currentMeta = idleMeta
                updatePlaybackStateOnly(idleMeta)
                HiResPlayerAppWidget.pushUpdate(applicationContext, idleMeta)
                if (isInForeground && !hasActiveBackgroundTransfers()) {
                    runCatching {
                        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
                    }
                    isInForeground = false
                }
            }
            return
        }

        val trackChanged = snap.trackId != null && snap.trackId != activeTrackId
        if (trackChanged) {
            activeTrackId = snap.trackId
            lastSeekTargetMs = -1L
        }

        val formatBadge = buildAutonomousFormatBadge(snap)
        val realAlbum = resolveRealAlbumLabel(
            explicitAlbum = snap.explicitAlbumTitle,
            albumId = snap.albumId,
            filePath = snap.filePath,
            artist = snap.artist,
            fallbackFormatSpec = formatBadge,
        )
        lastResolvedRealAlbum = realAlbum

        val artwork = resolveNotificationArtwork(snap.coverKey)
        if (seq != playbackStateSeq.get()) return
        val rawPosMs = (snap.positionSecs * 1000.0).roundToLong().coerceAtLeast(0L)
        val durationMs = (snap.durationSecs * 1000.0).roundToLong().coerceAtLeast(0L)
        val effectivePosMs = reconcilePositionWithRecentSeek(rawPosMs, snap.isPlaying)

        lastKnownPositionMs = effectivePosMs
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()

        val builtMeta = PlaybackNotificationMeta(
            title = snap.title,
            artist = snap.artist,
            album = realAlbum,
            formatBadge = formatBadge,
            isPlaying = snap.isPlaying,
            positionMs = effectivePosMs,
            durationMs = durationMs,
            artwork = artwork?.takeUnless { it.isRecycled },
        )
        pendingMeta = builtMeta
        runOnMainThread {
            if (seq != playbackStateSeq.get()) return@runOnMainThread
            applyMetaAndNotification(builtMeta, promoteForeground = builtMeta.isPlaying)
        }
    }

    /**
     * Re-anchors `MediaSessionCompat` `PlaybackStateCompat` against audible Rust `playback:progress`
     * timestamps whenever drift exceeds `450ms` or `>= 5000ms` has elapsed since the previous
     * anchor, keeping lockscreen & Bluetooth car AVRCP scrub bars exact after the `150ms` DAC lock
     * preamble and hardware buffer latency.
     */
    private fun handleAutonomousPlaybackProgress(payloadJson: String) {
        if (!currentMeta.isPlaying) return
        val obj = runCatching { JSONObject(payloadJson) }.getOrNull() ?: return
        if (!obj.optBoolean("isPlaying", true)) return
        val posSecs = obj.optDouble("positionSecs", Double.NaN)
        if (!posSecs.isFinite() || posSecs < 0.0) return

        val nowElapsedMs = SystemClock.elapsedRealtime()
        val rawIncomingPosMs = (posSecs * 1000.0).roundToLong().coerceAtLeast(0L)
        val eventDurSecs = obj.optDouble("durationSecs", Double.NaN)
        val knownDurMs = currentMeta.durationMs.takeIf { it > 0L }
            ?: if (eventDurSecs.isFinite() && eventDurSecs > 0.0) {
                (eventDurSecs * 1000.0).roundToLong()
            } else {
                0L
            }
        val incomingPosMs = if (knownDurMs > 0L) {
            rawIncomingPosMs.coerceAtMost(knownDurMs)
        } else {
            rawIncomingPosMs
        }

        // Guard against stale pre-seek progress ticks immediately after a seek
        val seekTarget = lastSeekTargetMs
        if (seekTarget >= 0L) {
            val elapsedSinceSeek = (nowElapsedMs - lastSeekElapsedMs).coerceAtLeast(0L)
            if (elapsedSinceSeek <= SEEK_SNAPBACK_GUARD_MS) {
                val expectedSeekPos = if (knownDurMs > 0L) {
                    (seekTarget + elapsedSinceSeek).coerceAtMost(knownDurMs)
                } else {
                    seekTarget + elapsedSinceSeek
                }
                if (abs(incomingPosMs - expectedSeekPos) > SEEK_SNAPBACK_TOLERANCE_MS) {
                    return
                }
                lastSeekTargetMs = -1L
            } else {
                lastSeekTargetMs = -1L
            }
        }

        val elapsedSinceAnchorMs = (nowElapsedMs - lastMediaSessionAnchorElapsedMs).coerceAtLeast(0L)
        val extrapolatedPosMs = if (lastMediaSessionAnchorPlaying) {
            val rawExtra = lastMediaSessionAnchorPosMs + elapsedSinceAnchorMs
            if (knownDurMs > 0L) rawExtra.coerceAtMost(knownDurMs) else rawExtra
        } else {
            lastMediaSessionAnchorPosMs
        }
        val driftMs = abs(incomingPosMs - extrapolatedPosMs)

        if (!lastMediaSessionAnchorPlaying ||
            driftMs > MEDIA_SESSION_DRIFT_THRESHOLD_MS ||
            elapsedSinceAnchorMs >= MEDIA_SESSION_REANCHOR_INTERVAL_MS
        ) {
            val sample = ProgressAnchorSample(
                positionMs = incomingPosMs,
                elapsedMs = nowElapsedMs,
                stateGen = mediaSessionStateGen.get(),
            )
            if (pendingProgressReanchor.getAndSet(sample) == null) {
                mainHandler.post(applyProgressReanchorRunnable)
            }
        }
    }

    private fun syncHalCapabilitiesAsync(force: Boolean) {
        serviceScope.launch {
            syncHalCapabilitiesSuspend(force = force)
        }
    }

    private suspend fun syncHalCapabilitiesSuspend(force: Boolean) {
        halSyncMutex.withLock {
            runCatching {
                val usbState = usbDacController.state.value
                val caps = directAudioEngine.probeLiveHardwareCapabilities(
                    usbState = usbState,
                    forceStaticRefresh = force,
                )
                val sig = listOf(
                    caps.activeOutputType,
                    caps.activeOutputName,
                    caps.directPcmSupported,
                    caps.usbDacConnected,
                    caps.uac2ExclusiveActive,
                    caps.routedSampleRate,
                    caps.maxSampleRateHz,
                    caps.supportsDop64,
                    caps.supportsDop128,
                    caps.supportsDop256,
                ).hashCode()

                if (!force && sig == lastSyncedHalCapsHash) {
                    return@runCatching
                }
                lastSyncedHalCapsHash = sig
                NativeBridge.invokeSafe("audio_sync_hal_caps", caps.toJson())
            }.onFailure { err ->
                Log.w(TAG, "audio_sync_hal_caps push skipped: ${err.message}")
            }
        }
    }

    // ========================================================================
    // Immediate Headphone Unplug / USB-C DAC Detach & AudioFocus Safety Interlock
    // ========================================================================

    private fun isCurrentlyPlaying(): Boolean {
        if (currentMeta.isPlaying || lastNativeIsPlaying) return true
        val route = if (::directAudioEngine.isInitialized) directAudioEngine.routeState.value else null
        return route != null && route.isRunning && !route.isPaused && !route.isExternalUsbBypassActive
    }

    private fun isWithinUnplugSafetyFreezeWindow(): Boolean {
        val pauseStamp = lastSafetyPauseElapsedMs.get()
        if (pauseStamp <= 0L) return false
        if (lastExplicitPlayElapsedMs.get() > pauseStamp) return false
        val elapsed = SystemClock.elapsedRealtime() - pauseStamp
        return elapsed in 0L until SAFETY_PAUSE_GUARD_WINDOW_MS
    }

    /**
     * Emergency 0.0 dB blast guard: pauses AND flushes hardware AudioTrack synchronously (`< 1ms`)
     * BEFORE Android finishes rerouting to built-in speaker, cancels any pending transient AudioFocus
     * auto-resume, then pauses Rust decoder & saves session.
     */
    private fun triggerUnplugSafetyPause(reason: String) {
        Log.i(TAG, "Safety interlock triggered ($reason) -> pausing and flushing output immediately")
        resumeOnTransientFocusGain.set(false)
        lastSafetyPauseElapsedMs.set(SystemClock.elapsedRealtime())
        lastNativeIsPlaying = false
        if (::directAudioEngine.isInitialized) {
            directAudioEngine.pauseForUnplugSafety()
        }
        updateWakeLock(false)

        val frozenPos = estimateCurrentPositionMs()
        lastKnownPositionMs = frozenPos
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()

        val pausedMeta = currentMeta.copy(isPlaying = false, positionMs = frozenPos)
        currentMeta = pausedMeta
        pendingMeta = pausedMeta
        runOnMainThread {
            applyMetaAndNotification(pausedMeta, promoteForeground = false)
        }

        // Notify live foreground handler if active, AND always invoke Rust playback_pause directly
        resolveLiveForegroundHandler()?.let { handler ->
            runCatching { handler.onPause() }
        }
        executeNativeCommandWithWakeGuard {
            NativeBridge.invokeSafe("playback_pause", "{}")
            NativeBridge.invokeSafe("playback_save_session", "{}")
        }
    }

    private fun handleAudioFocusLoss(permanent: Boolean) {
        if (permanent) {
            Log.i(TAG, "Permanent AudioFocus loss -> pausing cleanly and abandoning focus")
            resumeOnTransientFocusGain.set(false)
            if (::directAudioEngine.isInitialized) {
                directAudioEngine.abandonAudioFocusIfIdle()
            }
            pausePlaybackForFocusInterruption()
        } else {
            val wasActivelyPlaying = isCurrentlyPlaying()
            Log.i(TAG, "Transient AudioFocus loss (wasPlaying=$wasActivelyPlaying) -> pausing cleanly")
            if (wasActivelyPlaying) {
                resumeOnTransientFocusGain.set(true)
            }
            pausePlaybackForFocusInterruption()
        }
    }

    private fun handleAudioFocusGain() {
        val shouldResume = resumeOnTransientFocusGain.getAndSet(false)
        if (!shouldResume) return
        if (isWithinUnplugSafetyFreezeWindow()) return
        val hasResumableTrack = activeTrackId != null || currentMeta.title.isNotBlank()
        if (!hasResumableTrack || isCurrentlyPlaying()) return
        Log.i(TAG, "AudioFocus regained after transient interruption -> resuming playback")
        dispatchPlay()
    }

    private fun pausePlaybackForFocusInterruption() {
        lastNativeIsPlaying = false
        if (::directAudioEngine.isInitialized) {
            directAudioEngine.pauseStream()
        }
        updateWakeLock(false)
        mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        val frozenPos = estimateCurrentPositionMs()
        lastKnownPositionMs = frozenPos
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()

        val pausedMeta = currentMeta.copy(isPlaying = false, positionMs = frozenPos)
        currentMeta = pausedMeta
        pendingMeta = pausedMeta
        runOnMainThread {
            applyMetaAndNotification(pausedMeta, promoteForeground = false)
        }

        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onPause()
            savePlaybackSessionAsync()
        } else {
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_pause", "{}")
                NativeBridge.invokeSafe("playback_save_session", "{}")
            }
        }
    }

    // ========================================================================
    // Hardware Media Key & Hold-to-FF/RW State Machine (±5s every 4 repeats)
    // ========================================================================

    private fun handleHardwareMediaKeyEvent(keyEvent: KeyEvent): Boolean {
        val keyCode = keyEvent.keyCode
        val action = keyEvent.action
        val repeatCount = keyEvent.repeatCount

        when (keyCode) {
            KeyEvent.KEYCODE_MEDIA_PLAY -> {
                if (action == KeyEvent.ACTION_DOWN && repeatCount == 0) dispatchPlay()
                return true
            }
            KeyEvent.KEYCODE_MEDIA_PAUSE -> {
                if (action == KeyEvent.ACTION_DOWN && repeatCount == 0) dispatchPause()
                return true
            }
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE,
            KeyEvent.KEYCODE_HEADSETHOOK,
            -> {
                if (action == KeyEvent.ACTION_DOWN && repeatCount == 0) dispatchTogglePlay()
                return true
            }
            KeyEvent.KEYCODE_MEDIA_STOP -> {
                if (action == KeyEvent.ACTION_DOWN && repeatCount == 0) dispatchStop()
                return true
            }
            KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> {
                if (action == KeyEvent.ACTION_DOWN && (repeatCount == 0 || repeatCount % HOLD_REPEAT_STRIDE == 0)) {
                    stepSeekByMs(HOLD_SEEK_STEP_MS)
                }
                return true
            }
            KeyEvent.KEYCODE_MEDIA_REWIND -> {
                if (action == KeyEvent.ACTION_DOWN && (repeatCount == 0 || repeatCount % HOLD_REPEAT_STRIDE == 0)) {
                    stepSeekByMs(-HOLD_SEEK_STEP_MS)
                }
                return true
            }
            KeyEvent.KEYCODE_MEDIA_NEXT,
            KeyEvent.KEYCODE_MEDIA_PREVIOUS,
            -> {
                val isForward = keyCode == KeyEvent.KEYCODE_MEDIA_NEXT
                if (action == KeyEvent.ACTION_DOWN) {
                    acquireTransientCommandWakeLock()
                    if (repeatCount == 0) {
                        cancelPendingSkipFallback()
                        pendingSkipKeyCode = keyCode
                        pendingSkipDownTime = keyEvent.downTime
                        holdSeekEngagedForDown = false

                        // Fallback for synthetic single ACTION_DOWN broadcasts without ACTION_UP
                        val downStamp = keyEvent.downTime
                        val fallback = Runnable {
                            if (pendingSkipKeyCode == keyCode &&
                                pendingSkipDownTime == downStamp &&
                                !holdSeekEngagedForDown
                            ) {
                                pendingSkipKeyCode = KeyEvent.KEYCODE_UNKNOWN
                                if (isForward) dispatchNext() else dispatchPrev()
                            }
                        }
                        pendingTapSkipFallback = fallback
                        mainHandler.postDelayed(fallback, TAP_SKIP_FALLBACK_TIMEOUT_MS)
                    } else if (repeatCount > 0) {
                        // Physical button held: cancel track-skip and step ±5s every 4 repeats!
                        cancelPendingSkipFallback()
                        holdSeekEngagedForDown = true
                        if (repeatCount % HOLD_REPEAT_STRIDE == 0) {
                            stepSeekByMs(if (isForward) HOLD_SEEK_STEP_MS else -HOLD_SEEK_STEP_MS)
                        }
                    }
                    return true
                } else if (action == KeyEvent.ACTION_UP) {
                    cancelPendingSkipFallback()
                    val shouldSkipTrack = pendingSkipKeyCode == keyCode &&
                        !holdSeekEngagedForDown &&
                        !keyEvent.isCanceled
                    pendingSkipKeyCode = KeyEvent.KEYCODE_UNKNOWN
                    holdSeekEngagedForDown = false
                    if (shouldSkipTrack) {
                        if (isForward) dispatchNext() else dispatchPrev()
                    }
                    return true
                }
                return true
            }
            else -> return false
        }
    }

    private fun cancelPendingSkipFallback() {
        pendingTapSkipFallback?.let { mainHandler.removeCallbacks(it) }
        pendingTapSkipFallback = null
    }

    private fun stepSeekByMs(deltaMs: Long) {
        val currentEst = estimateCurrentPositionMs()
        val targetMs = clampPositionToDuration(currentEst + deltaMs)
        dispatchSeek(targetMs)
    }

    private fun allowSessionTransportCallback(): Boolean {
        if (mediaKeysEnabled) return true
        return isSystemUiOrSelfController()
    }

    private fun isSystemUiOrSelfController(): Boolean {
        val pkg = runCatching { mediaSession.currentControllerInfo.packageName }.getOrNull().orEmpty()
        if (pkg.isBlank()) return true
        return pkg == packageName ||
            pkg == "com.android.systemui" ||
            pkg.startsWith("com.android.systemui.")
    }

    // ========================================================================
    // MediaSession, Metadata Sanitization & Android 12+ Safe Foreground
    // ========================================================================

    private fun initMediaSession() {
        val mediaButtonReceiver = ComponentName(this, MediaButtonReceiver::class.java)
        val mediaButtonIntent = Intent(Intent.ACTION_MEDIA_BUTTON).apply {
            component = mediaButtonReceiver
        }
        val mediaButtonPendingIntent = PendingIntent.getBroadcast(
            this,
            REQ_MEDIA_BUTTON,
            mediaButtonIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        mediaSession = MediaSessionCompat(
            this,
            MEDIA_SESSION_TAG,
            mediaButtonReceiver,
            mediaButtonPendingIntent,
        ).apply {
            @Suppress("DEPRECATION")
            setFlags(
                MediaSessionCompat.FLAG_HANDLES_MEDIA_BUTTONS or
                    MediaSessionCompat.FLAG_HANDLES_TRANSPORT_CONTROLS,
            )
            setCallback(mediaSessionCallback, mainHandler)
            isActive = true
        }
    }

    private fun sanitizeIncomingMeta(meta: PlaybackNotificationMeta): PlaybackNotificationMeta {
        val rawAlbum = meta.album.trim()
        val cleanAlbum = when {
            rawAlbum.isNotBlank() && !isBareCodecToken(rawAlbum) -> {
                lastResolvedRealAlbum = rawAlbum
                rawAlbum
            }
            lastResolvedRealAlbum.isNotBlank() -> lastResolvedRealAlbum
            else -> meta.formatBadge
        }

        val preservedArt = meta.artwork?.takeUnless { it.isRecycled }
            ?: lastArtworkBitmap?.takeIf { !it.isRecycled && meta.title.isNotBlank() && meta.title == currentMeta.title }

        val reconciledPos = reconcilePositionWithRecentSeek(meta.positionMs, meta.isPlaying)
        lastKnownPositionMs = reconciledPos
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()

        return meta.copy(
            album = cleanAlbum,
            positionMs = reconciledPos,
            artwork = preservedArt,
        )
    }

    private fun applyMetaAndNotification(meta: PlaybackNotificationMeta, promoteForeground: Boolean) {
        mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        currentMeta = meta
        updateWakeLock(meta.isPlaying)
        updatePlaybackStateOnly(meta)
        HiResPlayerAppWidget.pushUpdate(applicationContext, meta)

        val wantsDataSync = promoteForeground && hasActiveBackgroundTransfers()
        val art = meta.artwork?.takeUnless { runCatching { it.isRecycled }.getOrDefault(false) }
        val fp = NotificationRenderFingerprint(
            title = meta.title,
            artist = meta.artist,
            album = meta.album,
            formatBadge = meta.formatBadge,
            isPlaying = meta.isPlaying,
            artworkIdentityHash = if (art != null) System.identityHashCode(art) else 0,
            artworkGenId = if (art != null) runCatching { art.generationId }.getOrDefault(0) else 0,
            promoteForeground = promoteForeground,
            wantsDataSync = wantsDataSync,
        )
        if (fp == lastPostedNotificationFingerprint && (!promoteForeground || isInForeground)) {
            return
        }

        val notification = buildNotification(meta)
        if (promoteForeground) {
            // Android 12+ / 14+ safe guard against ForegroundServiceStartNotAllowedException
            // or MissingForegroundServiceTypeException when dataSync isn't yet in manifest.
            promoteForegroundSafe(notification, includeMedia = true, includeDataSync = wantsDataSync)
            lastPostedNotificationFingerprint = fp
        } else if (isInForeground) {
            runCatching {
                notificationManager.notify(NOTIFICATION_ID, notification)
            }
            lastPostedNotificationFingerprint = fp
        }
    }

    private fun promoteForegroundSafe(
        notification: Notification,
        notificationId: Int = NOTIFICATION_ID,
        includeMedia: Boolean,
        includeDataSync: Boolean,
    ) {
        val preferredType = when {
            includeMedia && includeDataSync && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK or ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            includeDataSync && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q ->
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            else ->
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        }
        val firstTry = runCatching {
            ServiceCompat.startForeground(this, notificationId, notification, preferredType)
            isInForeground = true
            dataSyncForegroundActive = includeDataSync && !includeMedia
        }
        if (firstTry.isSuccess) return

        // Graceful fallback if Android 14+ manifest doesn't yet declare FOREGROUND_SERVICE_DATA_SYNC
        if (includeDataSync && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val fallbackTry = runCatching {
                ServiceCompat.startForeground(
                    this,
                    notificationId,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK,
                )
                isInForeground = true
            }
            if (fallbackTry.isSuccess) {
                Log.w(TAG, "dataSync FGS type unavailable; fell back to mediaPlayback (add FOREGROUND_SERVICE_DATA_SYNC in manifest)")
                return
            }
        }
        Log.w(TAG, "startForeground disallowed in background: ${firstTry.exceptionOrNull()?.message}")
        isInForeground = false
        runCatching { notificationManager.notify(notificationId, notification) }
    }

    private fun updateMediaSessionPlaybackState(
        isPlaying: Boolean,
        positionMs: Long,
        anchorElapsedMs: Long = SystemClock.elapsedRealtime(),
    ) {
        if (!::mediaSession.isInitialized) return
        val clampedPos = positionMs.coerceAtLeast(0L)
        val stateCode = if (isPlaying) {
            PlaybackStateCompat.STATE_PLAYING
        } else {
            PlaybackStateCompat.STATE_PAUSED
        }
        val playbackSpeed = if (isPlaying) 1.0f else 0.0f

        val playbackState = PlaybackStateCompat.Builder()
            .setActions(SUPPORTED_MEDIA_ACTIONS)
            .setState(
                stateCode,
                clampedPos,
                playbackSpeed,
                anchorElapsedMs,
            )
            .build()
        mediaSession.setPlaybackState(playbackState)
        lastMediaSessionAnchorPosMs = clampedPos
        lastMediaSessionAnchorElapsedMs = anchorElapsedMs
        lastMediaSessionAnchorPlaying = isPlaying
    }

    private fun updatePlaybackStateOnly(meta: PlaybackNotificationMeta) {
        updateMediaSessionPlaybackState(
            isPlaying = meta.isPlaying,
            positionMs = meta.positionMs,
        )

        val title = meta.title.ifBlank { getString(R.string.playback_idle_title) }
        val artist = meta.artist.ifBlank { meta.formatBadge }
        val cleanAlbum = when {
            meta.album.isNotBlank() && !isBareCodecToken(meta.album) -> meta.album
            lastResolvedRealAlbum.isNotBlank() -> lastResolvedRealAlbum
            else -> meta.formatBadge
        }

        val metadataBuilder = MediaMetadataCompat.Builder()
            .putString(MediaMetadataCompat.METADATA_KEY_TITLE, title)
            .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, artist)
            .putString(MediaMetadataCompat.METADATA_KEY_ALBUM, cleanAlbum)
            .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, meta.durationMs.coerceAtLeast(0L))
        if (meta.artwork != null && !meta.artwork.isRecycled) {
            metadataBuilder.putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, meta.artwork)
        }
        mediaSession.setMetadata(metadataBuilder.build())
    }

    private fun buildNotification(meta: PlaybackNotificationMeta): Notification {
        val launchIntent = packageManager.getLaunchIntentForPackage(packageName)?.apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentIntent = launchIntent?.let {
            PendingIntent.getActivity(
                this,
                REQ_CONTENT_INTENT,
                it,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }

        val prevAction = NotificationCompat.Action.Builder(
            R.drawable.ic_media_prev,
            getString(R.string.action_prev),
            buildServiceActionPendingIntent(ACTION_PREV, REQ_ACTION_PREV),
        ).build()

        val playPauseAction = if (meta.isPlaying) {
            NotificationCompat.Action.Builder(
                R.drawable.ic_media_pause,
                getString(R.string.action_pause),
                buildServiceActionPendingIntent(ACTION_PAUSE, REQ_ACTION_PLAY_PAUSE),
            ).build()
        } else {
            NotificationCompat.Action.Builder(
                R.drawable.ic_media_play,
                getString(R.string.action_play),
                buildServiceActionPendingIntent(ACTION_PLAY, REQ_ACTION_PLAY_PAUSE),
            ).build()
        }

        val nextAction = NotificationCompat.Action.Builder(
            R.drawable.ic_media_next,
            getString(R.string.action_next),
            buildServiceActionPendingIntent(ACTION_NEXT, REQ_ACTION_NEXT),
        ).build()

        val stopAction = NotificationCompat.Action.Builder(
            R.drawable.ic_media_stop,
            getString(R.string.action_stop),
            buildServiceActionPendingIntent(ACTION_STOP, REQ_ACTION_STOP),
        ).build()

        val title = meta.title.ifBlank { getString(R.string.playback_idle_title) }
        val subtitle = buildString {
            if (meta.artist.isNotBlank()) {
                append(meta.artist)
                if (meta.formatBadge.isNotBlank()) {
                    append(" · ")
                    append(meta.formatBadge)
                }
            } else {
                append(meta.formatBadge.ifBlank { getString(R.string.playback_idle_subtitle) })
            }
        }
        val subText = meta.album.takeIf {
            it.isNotBlank() && !isBareCodecToken(it) && it != meta.formatBadge
        }

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification_audio)
            .setContentTitle(title)
            .setContentText(subtitle)
            .setSubText(subText)
            .setContentIntent(contentIntent)
            .setColor(GRAPHITE_BG_COLOR)
            .setColorized(true)
            .setOngoing(meta.isPlaying)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setDeleteIntent(buildServiceActionPendingIntent(ACTION_STOP, REQ_ACTION_DELETE))
            .addAction(prevAction)
            .addAction(playPauseAction)
            .addAction(nextAction)
            .addAction(stopAction)
            .setStyle(
                MediaStyle()
                    .setMediaSession(mediaSession.sessionToken)
                    .setShowActionsInCompactView(0, 1, 2)
            )

        if (meta.artwork != null && !meta.artwork.isRecycled) {
            builder.setLargeIcon(meta.artwork)
        }
        return builder.build()
    }

    private fun buildServiceActionPendingIntent(action: String, requestCode: Int): PendingIntent {
        val intent = Intent(this, HiResPlaybackService::class.java).setAction(action)
        return PendingIntent.getService(
            this,
            requestCode,
            intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
    }

    private fun ensureNotificationChannel() {
        val channel = NotificationChannel(
            CHANNEL_ID,
            getString(R.string.playback_channel_name),
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = getString(R.string.playback_channel_desc)
            setShowBadge(false)
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            enableLights(false)
            enableVibration(false)
            setSound(null, null)
        }
        notificationManager.createNotificationChannel(channel)

        val syncChannel = NotificationChannel(
            DATA_SYNC_CHANNEL_ID,
            "后台下载与局域网同步",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "保持大文件下载与局域网 Wi-Fi 上传在熄屏时不被系统休眠中断"
            setShowBadge(false)
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            enableLights(false)
            enableVibration(false)
            setSound(null, null)
        }
        notificationManager.createNotificationChannel(syncChannel)
    }

    private fun buildDataSyncNotification(downloadCount: Int, lanActive: Boolean, detail: String): Notification {
        val launchIntent = packageManager.getLaunchIntentForPackage(packageName)?.apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentIntent = launchIntent?.let {
            PendingIntent.getActivity(
                this,
                REQ_CONTENT_INTENT,
                it,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }
        val title = when {
            downloadCount > 0 && lanActive -> "HiResDesk 后台传输（下载 $downloadCount + Wi-Fi 同步）"
            downloadCount > 0 -> "HiResDesk 正在下载母带专辑 ($downloadCount)"
            else -> "HiResDesk 局域网 Wi-Fi 同步运行中"
        }
        val body = detail.ifBlank { "已锁定 Wi-Fi 与后台唤醒，熄屏可继续传输" }
        return NotificationCompat.Builder(this, DATA_SYNC_CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification_audio)
            .setContentTitle(title)
            .setContentText(body)
            .setContentIntent(contentIntent)
            .setColor(GRAPHITE_BG_COLOR)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .build()
    }

    // ========================================================================
    // Transport Dispatchers (Self-Sufficient in Background + Live Handler Safe)
    // ========================================================================

    /**
     * Returns [transportHandler] ONLY if it is NOT owned by a stopped/destroyed Activity.
     * Matches enclosing [Activity] by field type (`Activity::class.java.isAssignableFrom`)
     * rather than hardcoded `"this$0"` field name so R8 release minification can never defeat
     * background/screen-off Activity detection!
     */
    private fun resolveLiveForegroundHandler(): TransportCommandHandler? {
        val handler = transportHandler ?: return null
        val outerObj = runCatching {
            val fields = handler.javaClass.declaredFields
            val activityField = fields.firstOrNull { Activity::class.java.isAssignableFrom(it.type) }
                ?: fields.firstOrNull { it.name == "this$0" }
            activityField?.apply { isAccessible = true }?.get(handler)
        }.getOrNull()

        if (outerObj is Activity) {
            if (outerObj.isDestroyed || outerObj.isFinishing) {
                if (transportHandler === handler) {
                    transportHandler = null
                }
                return null
            }
            if (outerObj is LifecycleOwner &&
                !outerObj.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
            ) {
                // MainActivity is stopped in background / screen-off: dispatch directly in Service!
                return null
            }
        }
        return handler
    }

    private fun executeNativeCommandWithWakeGuard(block: () -> Unit) {
        acquireCommandExecutorWakeLock()
        commandExecutor.execute {
            try {
                block()
            } finally {
                releaseCommandExecutorWakeLock()
            }
        }
    }

    private fun dispatchPlay() {
        resumeOnTransientFocusGain.set(false)
        lastExplicitPlayElapsedMs.set(SystemClock.elapsedRealtime())
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)

        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            directAudioEngine.resumeStream()
            handler.onPlay()
        } else {
            executeNativeCommandWithWakeGuard {
                directAudioEngine.resumeStream()
                NativeBridge.invokeSafe("playback_play", "{}")
            }
        }
    }

    private fun dispatchPause() {
        resumeOnTransientFocusGain.set(false)
        directAudioEngine.pauseStream()
        updateWakeLock(false)
        mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        val frozenPos = estimateCurrentPositionMs()
        lastKnownPositionMs = frozenPos
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()

        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onPause()
            savePlaybackSessionAsync()
        } else {
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_pause", "{}")
                NativeBridge.invokeSafe("playback_save_session", "{}")
            }
        }
    }

    private fun dispatchTogglePlay() {
        resumeOnTransientFocusGain.set(false)
        val wasPlaying = isCurrentlyPlaying()
        if (!wasPlaying) {
            lastExplicitPlayElapsedMs.set(SystemClock.elapsedRealtime())
            mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        }
        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onTogglePlay()
        } else {
            if (wasPlaying) {
                directAudioEngine.pauseStream()
                updateWakeLock(false)
            }
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_toggle", "{}")
                if (wasPlaying) {
                    NativeBridge.invokeSafe("playback_save_session", "{}")
                }
            }
        }
    }

    private fun dispatchNext() {
        lastExplicitPlayElapsedMs.set(SystemClock.elapsedRealtime())
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onNext()
        } else {
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_next", "{}")
            }
        }
    }

    private fun dispatchPrev() {
        lastExplicitPlayElapsedMs.set(SystemClock.elapsedRealtime())
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onPrev()
        } else {
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_prev", "{}")
            }
        }
    }

    private fun dispatchStop() {
        resumeOnTransientFocusGain.set(false)
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        directAudioEngine.stopStream()
        updateWakeLock(false)
        mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        lastKnownPositionMs = 0L
        lastPositionAnchorElapsedMs = SystemClock.elapsedRealtime()
        runOnMainThread {
            if (isInForeground && !hasActiveBackgroundTransfers()) {
                runCatching {
                    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
                }
                isInForeground = false
                dataSyncForegroundActive = false
            }
        }

        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onStop()
            savePlaybackSessionAsync()
        } else {
            executeNativeCommandWithWakeGuard {
                NativeBridge.invokeSafe("playback_stop", "{}")
                NativeBridge.invokeSafe("playback_save_session", "{}")
            }
        }
    }

    private fun dispatchSeek(positionMs: Long) {
        val clampedMs = clampPositionToDuration(positionMs)
        recordImmediateSeekAnchor(clampedMs)

        // 1. Immediately update PlaybackStateCompat so Android 13 lockscreen / AVRCP scrubber never snaps back
        val seekGen = mediaSessionStateGen.incrementAndGet()
        pendingProgressReanchor.set(null)
        runOnMainThread {
            if (mediaSessionStateGen.get() != seekGen) return@runOnMainThread
            val updated = currentMeta.copy(positionMs = clampedMs)
            currentMeta = updated
            pendingMeta = updated
            updateMediaSessionPlaybackState(
                isPlaying = updated.isPlaying,
                positionMs = clampedMs,
            )
        }

        // 2. Forward seek to foreground ViewModel (if visible) or directly to Rust JNI with atomic seek barrier
        val handler = resolveLiveForegroundHandler()
        if (handler != null) {
            handler.onSeekTo(clampedMs)
        } else {
            executeNativeCommandWithWakeGuard {
                directAudioEngine.beginSeekBarrier()
                try {
                    val args = JSONObject().put("positionSecs", clampedMs / 1000.0).toString()
                    NativeBridge.invokeSafe("playback_seek", args)
                } finally {
                    directAudioEngine.endSeekBarrierAndFlush()
                }
                NativeBridge.invokeSafe("playback_save_session", "{}")
            }
        }
    }

    // ========================================================================
    // Position Interpolation, Album Title Resolution & Artwork Loading
    // ========================================================================

    private fun clampPositionToDuration(positionMs: Long): Long {
        val nonNeg = positionMs.coerceAtLeast(0L)
        val dur = currentMeta.durationMs
        return if (dur > 0L) nonNeg.coerceAtMost(dur) else nonNeg
    }

    private fun recordImmediateSeekAnchor(targetMs: Long) {
        val now = SystemClock.elapsedRealtime()
        lastSeekTargetMs = targetMs
        lastSeekElapsedMs = now
        lastKnownPositionMs = targetMs
        lastPositionAnchorElapsedMs = now
    }

    private fun estimateCurrentPositionMs(): Long {
        val now = SystemClock.elapsedRealtime()
        val base = if (lastSeekTargetMs >= 0L && now - lastSeekElapsedMs <= SEEK_SNAPBACK_GUARD_MS) {
            val delta = if (currentMeta.isPlaying) (now - lastSeekElapsedMs).coerceAtLeast(0L) else 0L
            lastSeekTargetMs + delta
        } else {
            val delta = if (currentMeta.isPlaying) (now - lastPositionAnchorElapsedMs).coerceAtLeast(0L) else 0L
            lastKnownPositionMs + delta
        }
        return clampPositionToDuration(base)
    }

    private fun reconcilePositionWithRecentSeek(incomingPosMs: Long, isPlaying: Boolean): Long {
        val clampedIncoming = incomingPosMs.coerceAtLeast(0L)
        val seekTarget = lastSeekTargetMs
        if (seekTarget < 0L) return clampedIncoming

        val elapsedSinceSeek = SystemClock.elapsedRealtime() - lastSeekElapsedMs
        if (elapsedSinceSeek > SEEK_SNAPBACK_GUARD_MS) {
            lastSeekTargetMs = -1L
            return clampedIncoming
        }

        val expectedPos = seekTarget + if (isPlaying) elapsedSinceSeek.coerceAtLeast(0L) else 0L
        return if (abs(clampedIncoming - expectedPos) > SEEK_SNAPBACK_TOLERANCE_MS) {
            clampPositionToDuration(expectedPos)
        } else {
            clampedIncoming
        }
    }

    private fun resolveRealAlbumLabel(
        explicitAlbum: String?,
        albumId: String?,
        filePath: String?,
        artist: String,
        fallbackFormatSpec: String,
    ): String {
        val explicitClean = explicitAlbum?.trim().orEmpty()
        if (explicitClean.isNotEmpty() && !isBareCodecToken(explicitClean)) {
            return explicitClean
        }

        val cleanAlbumId = albumId?.trim().orEmpty()
        if (cleanAlbumId.isNotEmpty()) {
            albumTitleCache[cleanAlbumId]?.takeIf { it.isNotBlank() }?.let { return it }
            lookupAlbumBriefTitle(cleanAlbumId)?.takeIf { it.isNotBlank() }?.let { return it }
        }

        val folderDerived = deriveAlbumFromFilePath(filePath, artist)
        if (folderDerived.isNotBlank() && !isBareCodecToken(folderDerived)) {
            return folderDerived
        }

        return fallbackFormatSpec
    }

    /**
     * Single-row album brief lookup (`library_get_album_brief`) replacing the old unpaged
     * `library_list_albums` full-library pull. Short-circuits synthetic/remote album IDs,
     * pre-init calls, and negative-cached missing IDs so startup logcat stays completely clean.
     */
    private fun lookupAlbumBriefTitle(albumId: String): String? {
        val clean = albumId.trim()
        if (clean.isEmpty()) return null
        if (clean.startsWith("adhoc-", ignoreCase = true) ||
            clean.startsWith("pc-", ignoreCase = true) ||
            clean.startsWith("cloud-", ignoreCase = true) ||
            clean.startsWith("audition-", ignoreCase = true) ||
            clean.startsWith("stream-", ignoreCase = true) ||
            clean.startsWith("http", ignoreCase = true)
        ) {
            return null
        }
        if (clean in negativeAlbumTitleIds) return null
        if (!NativeBridge.isNativeLoaded() || !NativeBridge.isInitialized()) return null

        return runCatching {
            val args = JSONObject().put("albumId", clean).toString()
            val raw = NativeBridge.invokeSafe(CMD_LIBRARY_GET_ALBUM_BRIEF, args)
            val root = runCatching { JSONObject(raw) }.getOrNull()
            if (root == null) return@runCatching null
            if (!root.optBoolean("ok", false)) {
                if (albumBriefMissingLogged.compareAndSet(false, true)) {
                    Log.d(TAG, "$CMD_LIBRARY_GET_ALBUM_BRIEF error: ${root.optString("error")}")
                }
                return@runCatching null
            }
            if (root.isNull("data")) {
                negativeAlbumTitleIds.add(clean)
                return@runCatching null
            }
            val data = root.optJSONObject("data") ?: return@runCatching null
            val albumObj = data.optJSONObject("album") ?: data
            val title = albumObj.optString("title", "").trim()
            if (title.isNotEmpty() && !isBareCodecToken(title)) {
                albumTitleCache[clean] = title
                title
            } else {
                null
            }
        }.getOrNull()
    }

    private fun deriveAlbumFromFilePath(filePath: String?, artist: String): String {
        val rawPath = filePath?.trim().orEmpty()
        if (rawPath.isEmpty() || rawPath.startsWith("http", ignoreCase = true) || rawPath.startsWith("sacd-iso://")) {
            return ""
        }
        val parent = File(rawPath).parentFile ?: return ""
        val folder = if (DISC_SUBFOLDER_REGEX.matches(parent.name.trim())) {
            parent.parentFile ?: parent
        } else {
            parent
        }
        var name = folder.name.trim()
        if (name.isEmpty() || name.equals("Music", ignoreCase = true) || name.equals("HiResDesk", ignoreCase = true)) {
            return ""
        }
        val cleanArtist = artist.trim()
        if (cleanArtist.isNotEmpty()) {
            name.stripPrefixIgnoreCaseSafe("$cleanArtist - ")?.let { stripped ->
                name = stripped.trim()
            }
        }
        return name
    }

    private suspend fun resolveNotificationArtwork(coverKey: String?): Bitmap? {
        if (coverKey.isNullOrBlank()) {
            ThumbDiskCache.setPinnedCoverSource(null)
            lastArtworkKey = null
            lastArtworkBitmap = null
            return null
        }
        ThumbDiskCache.setPinnedCoverSource(coverKey)
        if (coverKey == lastArtworkKey && lastArtworkBitmap?.isRecycled == false) {
            return lastArtworkBitmap
        }
        val cached = ThumbDiskCache.getMemoryCached(coverKey, isFullStage = false)
        val loaded = cached ?: ThumbDiskCache.loadBitmap(
            context = applicationContext,
            pathOrUrl = coverKey,
            isFullStage = false,
        )
        lastArtworkKey = coverKey
        lastArtworkBitmap = loaded
        return loaded
    }

    private fun buildAutonomousFormatBadge(snap: ServicePlaybackStateSnapshot): String {
        val spec = formatAudioSpecShort(
            sampleRate = snap.sourceSampleRate,
            bitDepth = snap.sourceBitDepth,
            format = snap.format,
        )
        val route = when {
            snap.usbUac2Active && snap.dopActive -> "USB UAC2 · DoP"
            snap.usbUac2Active -> "USB UAC2 独占"
            snap.dopActive && (snap.directHardwareActive || snap.exclusiveActive) -> "DoP v1.1"
            snap.directHardwareActive || snap.exclusiveActive -> "源码直通"
            else -> "系统混音"
        }
        return "$spec · $route · 0.0 dB"
    }

    // ========================================================================
    // System Receivers, WakeLock & JSON Helpers
    // ========================================================================

    private fun updateWakeLock(isPlaying: Boolean) {
        val lock = wakeLock ?: return
        try {
            if (isPlaying) {
                mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
                if (!lock.isHeld) {
                    lock.acquire(MAX_PLAYBACK_WAKELOCK_SAFETY_MS)
                }
            } else {
                if (lock.isHeld) {
                    lock.release()
                }
                schedulePauseIdleStandby()
            }
        } catch (t: Throwable) {
            Log.w(TAG, "WakeLock state transition error (isPlaying=$isPlaying)", t)
        }
    }

    private fun releaseWakeLock() {
        val lock = wakeLock ?: return
        runCatching {
            if (lock.isHeld) {
                lock.release()
            }
        }
    }

    private fun acquireTransientCommandWakeLock() {
        val lock = commandWakeLock ?: return
        synchronized(commandWakeLockGuard) {
            runCatching {
                lock.acquire(COMMAND_WAKELOCK_TIMEOUT_MS)
            }
        }
    }

    private fun acquireCommandExecutorWakeLock() {
        val lock = commandWakeLock ?: return
        synchronized(commandWakeLockGuard) {
            activeCommandWakeCount += 1
            runCatching {
                lock.acquire(COMMAND_WAKELOCK_TIMEOUT_MS)
            }
        }
    }

    private fun releaseCommandExecutorWakeLock() {
        val lock = commandWakeLock ?: return
        synchronized(commandWakeLockGuard) {
            activeCommandWakeCount = (activeCommandWakeCount - 1).coerceAtLeast(0)
            if (activeCommandWakeCount == 0) {
                runCatching {
                    if (lock.isHeld) {
                        lock.release()
                    }
                }
            }
        }
    }

    private fun forceReleaseCommandWakeLock() {
        val lock = commandWakeLock ?: return
        synchronized(commandWakeLockGuard) {
            activeCommandWakeCount = 0
            runCatching {
                if (lock.isHeld) {
                    lock.release()
                }
            }
        }
    }

    private fun schedulePauseIdleStandby() {
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        mainHandler.postDelayed(pauseIdleStandbyRunnable, PAUSE_IDLE_STANDBY_TIMEOUT_MS)
    }

    /**
     * Overnight pocket standby battery & thermal discipline:
     * After [PAUSE_IDLE_STANDBY_TIMEOUT_MS] of continuous paused inactivity with zero background
     * transfers, saves playback session, powers down the idle `DirectAudioTrackEngine` hardware
     * `AudioTrack` / `AudioOut_1D` DAC rails & `AudioFocus`, and detaches Foreground Service state
     * so overnight standby consumes 0% extra battery and 0 mW DAC idle heat.
     */
    private fun performPauseIdleStandby() {
        if (isCurrentlyPlaying()) return
        if (resumeOnTransientFocusGain.get()) {
            // Active incoming call / alarm transient AudioFocus interruption > 3 min:
            // Keep WakeLocks released (0% CPU drain), but preserve AudioFocusRequest registration
            // so Android delivers AUDIOFOCUS_GAIN when the interruption ends, and re-check later.
            releaseWakeLock()
            forceReleaseCommandWakeLock()
            schedulePauseIdleStandby()
            return
        }
        releaseWakeLock()
        forceReleaseCommandWakeLock()
        savePlaybackSessionAsync()

        if (::directAudioEngine.isInitialized) {
            val usbExclusive = ::usbDacController.isInitialized && usbDacController.state.value.exclusiveAttached
            if (!usbExclusive && directAudioEngine.routeState.value.isRunning) {
                Log.i(TAG, "Pause idle timeout reached -> releasing Direct AudioTrack hardware channel for 0% standby drain")
                directAudioEngine.stopStream()
            } else {
                directAudioEngine.abandonAudioFocusIfIdle()
            }
        }

        if (!hasActiveBackgroundTransfers() && isInForeground) {
            val hasLoadedTrack = activeTrackId != null || currentMeta.title.isNotBlank()
            runCatching {
                ServiceCompat.stopForeground(
                    this,
                    if (hasLoadedTrack) {
                        ServiceCompat.STOP_FOREGROUND_DETACH
                    } else {
                        ServiceCompat.STOP_FOREGROUND_REMOVE
                    },
                )
            }
            isInForeground = false
            dataSyncForegroundActive = false
            lastPostedNotificationFingerprint = null
        }
    }

    private fun settleColdMediaButtonForegroundIfIdle() {
        if (isCurrentlyPlaying() || hasActiveBackgroundTransfers()) return
        if (isInForeground) {
            val hasLoadedTrack = activeTrackId != null || currentMeta.title.isNotBlank()
            runCatching {
                ServiceCompat.stopForeground(
                    this,
                    if (hasLoadedTrack) {
                        ServiceCompat.STOP_FOREGROUND_DETACH
                    } else {
                        ServiceCompat.STOP_FOREGROUND_REMOVE
                    },
                )
            }
            isInForeground = false
            dataSyncForegroundActive = false
            lastPostedNotificationFingerprint = null
            if (!hasLoadedTrack) {
                stopSelf()
            }
        }
    }

    private fun reconcileTransferForegroundAndLocks() {
        val downloadCount: Int
        val lanActive: Boolean
        val detail: String
        synchronized(transferLockStateLock) {
            downloadCount = activeDownloadTaskIds.size + manualDownloadRefCount.get().coerceAtLeast(0)
            lanActive = lanSyncEventActive || manualLanSyncRefCount.get() > 0
            detail = when {
                downloadCount > 0 && lastDownloadSummary.isNotBlank() -> lastDownloadSummary
                lanActive && lastLanSyncSummary.isNotBlank() -> lastLanSyncSummary
                else -> ""
            }
        }
        val active = downloadCount > 0 || lanActive
        updateTransferLocks(active)

        runOnMainThread {
            if (active) {
                val syncNotification = buildDataSyncNotification(downloadCount, lanActive, detail)
                val playing = isCurrentlyPlaying()
                if (playing) {
                    runCatching { notificationManager.notify(DATA_SYNC_NOTIFICATION_ID, syncNotification) }
                    promoteForegroundSafe(
                        notification = buildNotification(currentMeta),
                        notificationId = NOTIFICATION_ID,
                        includeMedia = true,
                        includeDataSync = true,
                    )
                } else {
                    promoteForegroundSafe(
                        notification = syncNotification,
                        notificationId = DATA_SYNC_NOTIFICATION_ID,
                        includeMedia = false,
                        includeDataSync = true,
                    )
                }
            } else {
                runCatching { notificationManager.cancel(DATA_SYNC_NOTIFICATION_ID) }
                val playing = isCurrentlyPlaying()
                if (!playing && isInForeground) {
                    val hasLoadedTrack = activeTrackId != null || currentMeta.title.isNotBlank()
                    runCatching {
                        ServiceCompat.stopForeground(
                            this,
                            if (hasLoadedTrack) {
                                ServiceCompat.STOP_FOREGROUND_DETACH
                            } else {
                                ServiceCompat.STOP_FOREGROUND_REMOVE
                            },
                        )
                    }
                    isInForeground = false
                    lastPostedNotificationFingerprint = null
                    if (hasLoadedTrack) {
                        schedulePauseIdleStandby()
                    }
                }
                dataSyncForegroundActive = false
            }
        }
    }

    private fun updateTransferLocks(active: Boolean) {
        try {
            val wLock = transferWakeLock
            val netLock = wifiLock
            if (active) {
                wLock?.acquire(MAX_TRANSFER_WAKELOCK_SAFETY_MS)
                if (netLock != null && !netLock.isHeld) {
                    netLock.acquire()
                }
            } else {
                if (wLock != null && wLock.isHeld) {
                    wLock.release()
                }
                if (netLock != null && netLock.isHeld) {
                    netLock.release()
                }
            }
        } catch (t: Throwable) {
            Log.w(TAG, "Transfer lock state transition error (active=$active)", t)
        }
    }

    private fun releaseTransferLocks() {
        runCatching {
            val wLock = transferWakeLock
            if (wLock != null && wLock.isHeld) {
                wLock.release()
            }
        }
        runCatching {
            val netLock = wifiLock
            if (netLock != null && netLock.isHeld) {
                netLock.release()
            }
        }
    }

    private fun registerNoisyReceiver() {
        if (noisyReceiverRegistered) return
        val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        runCatching {
            ContextCompat.registerReceiver(
                this,
                becomingNoisyReceiver,
                filter,
                ContextCompat.RECEIVER_EXPORTED,
            )
            noisyReceiverRegistered = true
        }.onFailure { err ->
            Log.w(TAG, "Failed to register ACTION_AUDIO_BECOMING_NOISY receiver: ${err.message}")
        }
    }

    private fun unregisterNoisyReceiver() {
        if (!noisyReceiverRegistered) return
        runCatching { unregisterReceiver(becomingNoisyReceiver) }
        noisyReceiverRegistered = false
    }

    private fun registerAudioRouteCallback() {
        if (audioDeviceCallbackRegistered) return
        runCatching {
            audioManager.registerAudioDeviceCallback(audioDeviceCallback, mainHandler)
            audioDeviceCallbackRegistered = true
        }
    }

    private fun unregisterAudioRouteCallback() {
        if (!audioDeviceCallbackRegistered) return
        runCatching { audioManager.unregisterAudioDeviceCallback(audioDeviceCallback) }
        audioDeviceCallbackRegistered = false
    }

    private fun stopForegroundAndSelf() {
        mainHandler.removeCallbacks(pauseIdleStandbyRunnable)
        mainHandler.removeCallbacks(coldMediaButtonGuardRunnable)
        resumeOnTransientFocusGain.set(false)
        releaseWakeLock()
        forceReleaseCommandWakeLock()
        if (::directAudioEngine.isInitialized) {
            directAudioEngine.stopStream()
        }
        if (hasActiveBackgroundTransfers()) {
            // Keep service alive in dataSync mode while large downloads or LAN uploads are active
            reconcileTransferForegroundAndLocks()
            return
        }
        releaseTransferLocks()
        isInForeground = false
        dataSyncForegroundActive = false
        runCatching {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        stopSelf()
    }

    private fun runOnMainThread(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            block()
        } else {
            mainHandler.post(block)
        }
    }

    private fun extractKeyEvent(intent: Intent): KeyEvent? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(Intent.EXTRA_KEY_EVENT, KeyEvent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(Intent.EXTRA_KEY_EVENT)
        }
    }

    private fun parseStreamConfigSnapshot(payloadJson: String): ServiceStreamConfigSnapshot? {
        return runCatching {
            val obj = JSONObject(payloadJson)
            ServiceStreamConfigSnapshot(
                active = obj.optBoolean("active", false),
                sampleRate = obj.optInt("sampleRate", 44_100),
                channels = obj.optInt("channels", 2),
                bitDepth = obj.optInt("bitDepth", 32),
                wireFormat = obj.optString("wireFormat", "PCM_32_LE"),
                isDop = obj.optBoolean("isDop", false),
                isDsd = obj.optBoolean("isDsd", false),
                trackId = obj.optNonBlankString("trackId"),
                generation = obj.optLong("generation", 0L),
            )
        }.getOrNull()
    }

    private fun parsePlaybackStateSnapshot(payloadJson: String): ServicePlaybackStateSnapshot? {
        return runCatching {
            parsePlaybackStateObject(JSONObject(payloadJson))
        }.getOrNull()
    }

    private fun parsePlaybackStateObject(obj: JSONObject): ServicePlaybackStateSnapshot {
        val trackObj = obj.optJSONObject("currentTrack")
        val audObj = obj.optJSONObject("auditionTrack")
        val sigObj = obj.optJSONObject("signalPath")

        val hasTrack = trackObj != null || audObj != null
        val title = trackObj?.optString("title", "")?.takeIf { it.isNotBlank() }
            ?: audObj?.optString("title", "")?.takeIf { it.isNotBlank() }
            ?: ""
        val artist = trackObj?.optString("artist", "")?.takeIf { it.isNotBlank() }
            ?: audObj?.optString("artist", "")?.takeIf { it.isNotBlank() }
            ?: ""
        val explicitAlbum = trackObj?.optNonBlankString("albumTitle")
            ?: audObj?.optNonBlankString("albumTitle")
            ?: obj.optNonBlankString("albumTitle")
        val coverKey = trackObj?.optNonBlankString("coverPath")
            ?: audObj?.optNonBlankString("coverUrl")

        val srcRate = sigObj?.optInt("sourceSampleRate", 0)?.takeIf { it > 0 }
            ?: trackObj?.optInt("sampleRate", 0)?.takeIf { it > 0 }
            ?: obj.optInt("sampleRate", 0)
        val srcBits = sigObj?.optInt("sourceBitDepth", 0)?.takeIf { it > 0 }
            ?: trackObj?.optInt("bitDepth", 0)?.takeIf { it > 0 }
            ?: obj.optInt("bitDepth", 0)
        val format = sigObj?.optNonBlankString("sourceCodec")
            ?: trackObj?.optNonBlankString("format")
            ?: obj.optString("codecInfo", "")

        val outRate = sigObj?.optInt("outputSampleRate", 0)?.takeIf { it > 0 } ?: srcRate
        val outFmt = sigObj?.optString("outputFormat", "").orEmpty()
        val outCh = (sigObj?.optInt("outputChannels", 0)?.takeIf { it > 0 }
            ?: trackObj?.optInt("channels", 0)?.takeIf { it > 0 }
            ?: obj.optInt("channels", 2)).coerceIn(1, 2)

        val usbUac2 = obj.optBoolean("usbUac2Active", false)
        val sigExclusive = sigObj?.optBoolean("exclusiveActive", false) ?: false
        val directHw = obj.optBoolean("directHardwareActive", sigExclusive || usbUac2)
        val exclusive = when {
            obj.has("exclusiveActive") -> obj.optBoolean("exclusiveActive", false)
            sigObj != null && sigObj.has("exclusiveActive") -> sigExclusive
            else -> usbUac2 || directHw
        }

        return ServicePlaybackStateSnapshot(
            isPlaying = obj.optBoolean("isPlaying", false),
            hasActiveTrack = hasTrack,
            trackId = trackObj?.optNonBlankString("id"),
            albumId = trackObj?.optNonBlankString("albumId"),
            explicitAlbumTitle = explicitAlbum,
            title = title,
            artist = artist,
            filePath = trackObj?.optNonBlankString("filePath"),
            coverKey = coverKey,
            format = format,
            sourceSampleRate = srcRate,
            sourceBitDepth = srcBits,
            outputSampleRate = outRate,
            outputFormat = outFmt,
            outputChannels = outCh,
            positionSecs = obj.optDouble("positionSecs", 0.0).let { if (it.isFinite() && it >= 0.0) it else 0.0 },
            durationSecs = obj.optDouble("durationSecs", 0.0).let { if (it.isFinite() && it >= 0.0) it else 0.0 },
            bitPerfectMode = obj.optBoolean("bitPerfectMode", true),
            exclusiveActive = exclusive,
            directHardwareActive = directHw,
            usbUac2Active = usbUac2,
            dopActive = obj.optBoolean("dopActive", false),
            activeDeviceName = obj.optString("activeDeviceName", sigObj?.optString("outputDeviceName", "").orEmpty()),
        )
    }

    private fun resolveCarrierSampleRate(rawSampleRate: Int, isDop: Boolean): Int {
        if (!isDop) return rawSampleRate
        return when {
            rawSampleRate >= 12_000_000 -> 768_000
            rawSampleRate >= 11_000_000 -> 705_600
            rawSampleRate >= 6_000_000 -> 384_000
            rawSampleRate >= 5_600_000 -> 352_800
            rawSampleRate >= 3_000_000 -> 192_000
            rawSampleRate >= 2_800_000 -> 176_400
            else -> rawSampleRate
        }
    }

    companion object {
        private const val TAG = "HiResPlaybackService"
        private const val CHANNEL_ID = "hires_dap_playback"
        private const val DATA_SYNC_CHANNEL_ID = "hires_dap_data_sync"
        private const val MEDIA_SESSION_TAG = "HiResDeskDapSession"
        private const val NOTIFICATION_ID = 2901
        private const val DATA_SYNC_NOTIFICATION_ID = 2902
        private const val GRAPHITE_BG_COLOR = 0xFF0C0D10.toInt()
        private const val MAX_ALBUM_TITLE_CACHE_ENTRIES = 256

        /** Exact Wave 2 single-row album metadata RPC replacing unpaged `library_list_albums`. */
        const val CMD_LIBRARY_GET_ALBUM_BRIEF: String = "library_get_album_brief"

        /** Exact Wave 2 event topic emitted by Rust to trigger two-phase hardware tail drain. */
        const val TOPIC_HARDWARE_DRAIN: String = "playback:hardware-drain"

        const val TOPIC_PLAYBACK_PROGRESS: String = "playback:progress"
        const val TOPIC_PIPELINE_UPDATED: String = "pipeline:updated"
        const val TOPIC_LAN_SYNC_STATUS: String = "lan:sync-status"
        const val TOPIC_USB_HW_VOLUME_CHANGED: String = "usb:hw-volume-changed"
        const val TOPIC_GRACEFUL_STOPPED: String = "playback:graceful-stopped"
        private const val UAC_VOLUME_PROVIDER_MAX_STEPS = 100

        private val ACTIVE_DOWNLOAD_STAGES = setOf(
            "Queued", "Parsing", "Transferring", "FetchingLink",
            "Downloading", "Verifying", "Extracting", "Importing", "Cleaning",
        )

        private const val UI_PREFS_NAME = "hires_dap_ui_prefs"
        private const val PREF_HW_MEDIA_KEYS_ENABLED = "hw_media_keys_enabled"

        private const val HOLD_REPEAT_STRIDE = 4
        private const val HOLD_SEEK_STEP_MS = 5_000L
        private const val TAP_SKIP_FALLBACK_TIMEOUT_MS = 550L
        private const val SEEK_SNAPBACK_GUARD_MS = 850L
        private const val SEEK_SNAPBACK_TOLERANCE_MS = 1_500L
        private const val MEDIA_SESSION_DRIFT_THRESHOLD_MS = 450L
        private const val MEDIA_SESSION_REANCHOR_INTERVAL_MS = 5_000L
        private const val HARDWARE_LATENCY_OBSERVER_MIN_INTERVAL_MS = 250L
        private const val HARDWARE_LATENCY_JITTER_ALLOWANCE_MS = 16L
        private const val SAFETY_PAUSE_DEDUP_MS = 500L
        private const val SAFETY_PAUSE_GUARD_WINDOW_MS = 750L
        private const val PAUSE_IDLE_STANDBY_TIMEOUT_MS = 180_000L
        private const val COLD_MEDIA_BUTTON_SETTLE_MS = 1_200L
        private const val COMMAND_WAKELOCK_TIMEOUT_MS = 3_000L
        private const val MAX_PLAYBACK_WAKELOCK_SAFETY_MS = 12L * 60L * 60L * 1_000L
        private const val MAX_TRANSFER_WAKELOCK_SAFETY_MS = 4L * 60L * 60L * 1_000L

        const val ACTION_PLAY = "net.cnhifi.hiresdap.action.PLAY"
        const val ACTION_PAUSE = "net.cnhifi.hiresdap.action.PAUSE"
        const val ACTION_TOGGLE_PLAY = "net.cnhifi.hiresdap.action.TOGGLE_PLAY"
        const val ACTION_NEXT = "net.cnhifi.hiresdap.action.NEXT"
        const val ACTION_PREV = "net.cnhifi.hiresdap.action.PREV"
        const val ACTION_STOP = "net.cnhifi.hiresdap.action.STOP"
        const val ACTION_SYNC_STATE = "net.cnhifi.hiresdap.action.SYNC_STATE"

        private const val REQ_MEDIA_BUTTON = 100
        private const val REQ_CONTENT_INTENT = 101
        private const val REQ_ACTION_PREV = 102
        private const val REQ_ACTION_PLAY_PAUSE = 103
        private const val REQ_ACTION_NEXT = 104
        private const val REQ_ACTION_STOP = 105
        private const val REQ_ACTION_DELETE = 106

        private const val SUPPORTED_MEDIA_ACTIONS: Long =
            PlaybackStateCompat.ACTION_PLAY or
                PlaybackStateCompat.ACTION_PAUSE or
                PlaybackStateCompat.ACTION_PLAY_PAUSE or
                PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
                PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or
                PlaybackStateCompat.ACTION_FAST_FORWARD or
                PlaybackStateCompat.ACTION_REWIND or
                PlaybackStateCompat.ACTION_STOP or
                PlaybackStateCompat.ACTION_SEEK_TO

        private val BARE_CODEC_TOKENS = setOf(
            "FLAC", "WAV", "DSF", "DFF", "DSD", "DSD64", "DSD128", "DSD256", "DSD512",
            "SACD", "ISO", "MP3", "AAC", "M4A", "ALAC", "AIFF", "AIF", "OGG", "OPUS",
            "APE", "WV", "WAVPACK", "PCM",
        )

        private val DISC_SUBFOLDER_REGEX = Regex(
            pattern = "^[\\[(\\s]*(?:cd|disc|disk|碟|lp|vol\\.?|side)\\s*[0-9a-d]+[\\])\\s]*$",
            option = RegexOption.IGNORE_CASE,
        )

        // Process-lived IO scope so onDestroy/onTaskRemoved session saves are never cancelled mid-write
        private val sessionSaveScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        @Volatile
        private var activeInstance: WeakReference<HiResPlaybackService>? = null

        @Volatile
        private var transportHandler: TransportCommandHandler? = null

        @Volatile
        private var hardwareDrainAckHandler: ((HardwareDrainReason) -> Unit)? = null

        @Volatile
        private var hardwareLatencyObserver: ((Long) -> Unit)? = null

        @Volatile
        private var pendingMeta: PlaybackNotificationMeta? = null

        private val trimMemoryHooks = CopyOnWriteArraySet<(Int) -> Unit>()

        fun getActiveInstance(): HiResPlaybackService? = activeInstance?.get()

        fun setTransportHandler(handler: TransportCommandHandler?) {
            transportHandler = handler
        }

        /** Wave 2 hook: override how hardware drain completion is acknowledged to Rust/JNI. */
        fun setHardwareDrainAckHandler(handler: ((HardwareDrainReason) -> Unit)?) {
            hardwareDrainAckHandler = handler
        }

        /** Observe real unplayed hardware buffer latency (ns) dispatched on the main Handler (>= 250ms interval). */
        fun setHardwareLatencyObserver(observer: ((Long) -> Unit)?) {
            hardwareLatencyObserver = observer
        }

        fun acquireBackgroundTransferLock(kind: BackgroundTransferKind, summary: String = "") {
            activeInstance?.get()?.acquireTransferLock(kind, summary)
        }

        fun releaseBackgroundTransferLock(kind: BackgroundTransferKind) {
            activeInstance?.get()?.releaseTransferLock(kind)
        }

        private fun isActiveDownloadStage(stage: String): Boolean {
            return stage in ACTIVE_DOWNLOAD_STAGES
        }

        fun addTrimMemoryHook(hook: (Int) -> Unit): () -> Unit {
            trimMemoryHooks.add(hook)
            return { trimMemoryHooks.remove(hook) }
        }

        fun ensureStarted(context: Context) {
            if (activeInstance?.get() != null) return
            val appCtx = context.applicationContext
            val intent = Intent(appCtx, HiResPlaybackService::class.java).setAction(ACTION_SYNC_STATE)
            runCatching { appCtx.startService(intent) }
        }

        fun notifySeek(context: Context, positionMs: Long) {
            activeInstance?.get()?.notifySeekPosition(positionMs)
        }

        fun syncSettings(
            context: Context,
            dacLockDelayMs: Int,
            antiPopDrainEnabled: Boolean = true,
            mediaKeysEnabled: Boolean = true,
            autoSwitchUsbDac: Boolean = true,
        ) {
            activeInstance?.get()?.applyAudioSettings(
                dacLockDelayMs = dacLockDelayMs,
                antiPopDrainEnabled = antiPopDrainEnabled,
                mediaKeysEnabled = mediaKeysEnabled,
                autoSwitchUsbDac = autoSwitchUsbDac,
            )
        }

        fun startOrUpdate(context: Context, meta: PlaybackNotificationMeta) {
            pendingMeta = meta
            val live = activeInstance?.get()
            if (live != null) {
                live.updatePlaybackMeta(meta)
                return
            }
            val appCtx = context.applicationContext
            val intent = Intent(appCtx, HiResPlaybackService::class.java).setAction(ACTION_SYNC_STATE)
            if (meta.isPlaying) {
                runCatching {
                    ContextCompat.startForegroundService(appCtx, intent)
                }.onFailure {
                    runCatching { appCtx.startService(intent) }
                }
            } else {
                runCatching { appCtx.startService(intent) }
            }
        }

        fun stopService(context: Context) {
            val appCtx = context.applicationContext
            val live = activeInstance?.get()
            if (live != null) {
                val intent = Intent(appCtx, HiResPlaybackService::class.java).setAction(ACTION_STOP)
                runCatching { appCtx.startService(intent) }
            }
        }

        internal fun savePlaybackSessionAsync() {
            sessionSaveScope.launch {
                runCatching {
                    NativeBridge.invokeSafe("playback_save_session", "{}")
                }
            }
        }

        private fun isBareCodecToken(value: String): Boolean {
            return value.trim().uppercase(Locale.US) in BARE_CODEC_TOKENS
        }

        private fun JSONObject.optNonBlankString(key: String): String? {
            if (!has(key) || isNull(key)) return null
            val raw = optString(key, "").trim()
            return if (raw.isEmpty() || raw.equals("null", ignoreCase = true)) null else raw
        }

        private fun unwrapEnvelopeObject(raw: String): JSONObject? {
            if (raw.isBlank()) return null
            return runCatching {
                val root = JSONObject(raw)
                if (root.has("ok")) {
                    if (!root.optBoolean("ok", false)) null else root.optJSONObject("data")
                } else {
                    root
                }
            }.getOrNull()
        }
    }
}

/**
 * Thread-safe O(1) bounded access-order LRU map eliminating `.clear()` cache cliffs
 * during sustained multi-thousand-track DAP sessions and `TRIM_MEMORY_RUNNING_LOW`.
 */
internal class BoundedLruMap<K, V>(private val maxEntries: Int) {
    private val lock = Any()
    private val limit = maxEntries.coerceAtLeast(1)
    private val backing = object : LinkedHashMap<K, V>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<K, V>?): Boolean =
            size > limit
    }

    operator fun get(key: K): V? = synchronized(lock) { backing[key] }

    operator fun set(key: K, value: V) {
        synchronized(lock) { backing[key] = value }
    }

    val size: Int
        get() = synchronized(lock) { backing.size }

    fun trimToSize(targetSize: Int) {
        val target = targetSize.coerceAtLeast(0)
        synchronized(lock) {
            if (backing.size <= target) return
            val it = backing.entries.iterator()
            while (backing.size > target && it.hasNext()) {
                it.next()
                it.remove()
            }
        }
    }

    fun clear() {
        synchronized(lock) { backing.clear() }
    }
}

/**
 * Thread-safe O(1) bounded access-order LRU set eliminating `.clear()` cache cliffs.
 */
internal class BoundedLruSet<E>(private val maxEntries: Int) {
    private val lock = Any()
    private val limit = maxEntries.coerceAtLeast(1)
    private val backing = object : LinkedHashMap<E, Boolean>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<E, Boolean>?): Boolean =
            size > limit
    }

    operator fun contains(element: E): Boolean = synchronized(lock) { backing[element] != null }

    fun add(element: E) {
        synchronized(lock) { backing[element] = true }
    }

    val size: Int
        get() = synchronized(lock) { backing.size }

    fun trimToSize(targetSize: Int) {
        val target = targetSize.coerceAtLeast(0)
        synchronized(lock) {
            if (backing.size <= target) return
            val it = backing.entries.iterator()
            while (backing.size > target && it.hasNext()) {
                it.next()
                it.remove()
            }
        }
    }

    fun clear() {
        synchronized(lock) { backing.clear() }
    }
}
