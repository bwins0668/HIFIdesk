package net.cnhifi.hiresdap

import android.Manifest
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.graphics.drawable.ColorDrawable
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.graphics.toArgb
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowCompat
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import net.cnhifi.hiresdap.audio.DirectAudioTrackEngine
import net.cnhifi.hiresdap.audio.HiResPlaybackService
import net.cnhifi.hiresdap.audio.TransportCommandHandler
import net.cnhifi.hiresdap.audio.UsbDacHostController
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.DapJson
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.ui.RootScaffold
import net.cnhifi.hiresdap.ui.components.ThumbDiskCache
import net.cnhifi.hiresdap.ui.theme.PureBlackColors
import net.cnhifi.hiresdap.ui.theme.ReferenceGraphiteColors
import java.io.File
import java.security.MessageDigest

private val GRAPHITE_SYSTEM_BAR_COLOR: Int = ReferenceGraphiteColors.bg.toArgb()
private val PURE_BLACK_SYSTEM_BAR_COLOR: Int = PureBlackColors.bg.toArgb()
private const val FILE_PROVIDER_AUTHORITY = "net.cnhifi.hiresdap.fileprovider"

/**
 * AndroidX ViewModel holder preserving the single process-wide [AppViewModel]
 * instance cleanly across configuration changes and disposing it on permanent finish.
 */
internal class HiResDapViewModelHolder(
    appContext: Context,
) : ViewModel() {

    val appViewModel: AppViewModel = AppViewModel(
        context = appContext,
        hardwareCapsProber = {
            withContext(Dispatchers.IO) {
                val liveService = HiResPlaybackService.getActiveInstance()
                val probed = if (liveService != null) {
                    liveService.directAudioEngine.probeLiveHardwareCapabilities(
                        usbState = liveService.usbDacController.state.value,
                        forceStaticRefresh = true,
                    )
                } else {
                    DirectAudioTrackEngine.probeHardwareCapabilities(appContext, forceRefresh = true)
                }
                DapJson.parseHardwareAudioCapabilities(probed.toJson())
            }
        },
        nativeInvoker = { cmd, args ->
            withContext(Dispatchers.IO) {
                NativeBridge.initIfNeeded(appContext)
                NativeBridge.invokeSafe(cmd, args)
            }
        },
        // HiResDapApp.onTrimMemory is the single process-wide dispatcher for
        // ThumbDiskCache.trimMemory(level) and NativeBridge.onTrimMemorySafe(level).
        trimMemoryBridge = {},
    )

    @Volatile
    private var bootstrapped: Boolean = false

    fun ensureBootstrapped() {
        if (!bootstrapped) {
            bootstrapped = true
            appViewModel.bootstrap()
        }
    }

    override fun onCleared() {
        appViewModel.dispose()
        super.onCleared()
    }
}

/**
 * Single-Activity Compose host for HiResDesk Android DAP (`750x1334` / `375x667dp` @ 2x).
 *
 * Responsibilities:
 * - Holds single [AppViewModel] and bootstraps Rust `libhires_core.so` state.
 * - Starts & binds autonomous [HiResPlaybackService] to share its single [DirectAudioTrackEngine]
 *   and [UsbDacHostController] across foreground UI and screen-off background playback without
 *   duplicate stream reconfigures.
 * - Bridges physical DAP side-button [TransportCommandHandler] events to [AppViewModel].
 * - Handles `USB_DEVICE_ATTACHED` intents cleanly for external USB-C UAC2 DAC hotplug and respects
 *   the immediate pause safety interlock on USB-C DAC detach.
 * - Configures edge-to-edge dark system bars (`#0C0D10` or `#000000` in Pure Black mode).
 * - Provides runtime permissions (`POST_NOTIFICATIONS`, `READ_MEDIA_AUDIO` / `READ_EXTERNAL_STORAGE`,
 *   `ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION`) and `FileProvider` APK hot-update install.
 * - REDLINE #0: NEVER intercepts `KEYCODE_VOLUME_UP` / `KEYCODE_VOLUME_DOWN`; hardware volume
 *   knob / analog step attenuator remains 100% delegated to the DAP OS & hardware DAC.
 */
class MainActivity : ComponentActivity() {

    private lateinit var viewModel: AppViewModel

    @Volatile
    private var boundService: HiResPlaybackService? = null

    @Volatile
    private var serviceBound: Boolean = false

    @Volatile
    private var pendingUsbAttachedIntent: Intent? = null

    @Volatile
    private var pendingInstallApkPath: String? = null

    @Volatile
    private var isActivityStarted: Boolean = false

    @Volatile
    private var firstResumeHandled: Boolean = false

    @Volatile
    private var screenReceiverRegistered: Boolean = false

    private val screenStateReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            when (intent?.action) {
                Intent.ACTION_SCREEN_OFF -> NativeBridge.setUiVisibilitySafe(false)
                Intent.ACTION_SCREEN_ON -> syncUiVisibility()
            }
        }
    }

    private var usbStateCollectJob: Job? = null
    private var lastUsbExclusiveAttached: Boolean = false
    private var lastUsbErrorShown: String? = null
    private var edgeToEdgeInitialized: Boolean = false

    /**
     * Lowest-priority root back keep-alive safety net registered BEFORE `setContent {}`
     * so all inner Compose `BackHandler`s (modals, NowPlayingStage, multi-select, folder step-up,
     * tab navigation) sit above it in LIFO priority, while active music or background downloads /
     * transfers / scans can never be accidentally killed at the root exit boundary.
     */
    private val rootKeepAliveBackCallback = object : OnBackPressedCallback(false) {
        override fun handleOnBackPressed() {
            moveToBackgroundSafely()
        }
    }

    private lateinit var runtimePermissionsLauncher: ActivityResultLauncher<Array<String>>
    private lateinit var allFilesAccessLauncher: ActivityResultLauncher<Intent>
    private lateinit var unknownSourcesLauncher: ActivityResultLauncher<Intent>

    private val playbackServiceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
            val localBinder = service as? HiResPlaybackService.LocalBinder ?: return
            val activeService = localBinder.getService()
            boundService = activeService
            val curSettings = viewModel.settingsState.value.settings
            activeService.applyAudioSettings(
                dacLockDelayMs = curSettings.dacLockDelayMs,
                antiPopDrainEnabled = curSettings.antiPopDrainEnabled,
                mediaKeysEnabled = viewModel.uiPrefs.value.hardwareMediaKeysEnabled,
                autoSwitchUsbDac = curSettings.autoSwitchUsbDac,
            )
            activeService.syncHalCapabilitiesNow()
            observeUsbDacController(activeService)

            pendingUsbAttachedIntent?.let { queued ->
                pendingUsbAttachedIntent = null
                handleUsbAttachedIntent(queued)
            }
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            usbStateCollectJob?.cancel()
            usbStateCollectJob = null
            boundService = null
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Lightweight disk-cache directory readiness only — NEVER call AndroidKeystoreCrypto or
        // NativeBridge.initIfNeeded() synchronously on the Main UI thread before setContent().
        // HiResDapApp.onCreate() already kicked off "hires-native-init" off-Main so Frame 1 renders
        // immediately while AppViewModel.bootstrap() and nativeInvoker await init off-Main.
        ThumbDiskCache.init(applicationContext)

        val holder = ViewModelProvider(
            this,
            object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T {
                    return HiResDapViewModelHolder(applicationContext) as T
                }
            },
        )[HiResDapViewModelHolder::class.java]

        viewModel = holder.appViewModel
        applySystemBarsTheme(viewModel.uiPrefs.value.pureBlackMode)

        // Register lowest-priority keep-alive callback BEFORE setContent {} so every Compose
        // BackHandler takes LIFO precedence while active audio/downloads never terminate.
        onBackPressedDispatcher.addCallback(this, rootKeepAliveBackCallback)
        observeRootKeepAliveBackState()

        registerActivityResultLaunchers()
        registerScreenStateReceiver()
        wireTransportCommandHandler()
        // Thread-safe observer: AppViewModel.onHardwareLatencyNs updates JNI lock-free and
        // marshals Compose SnapshotMutableLongState writes onto Dispatchers.Main.immediate (>= 0.5ms).
        HiResPlaybackService.setHardwareLatencyObserver { latencyNs ->
            viewModel.onHardwareLatencyNs(latencyNs)
        }
        HiResPlaybackService.setHardwareDrainAckHandler { reason ->
            lifecycleScope.launch(Dispatchers.IO) {
                NativeBridge.initIfNeeded(applicationContext)
                NativeBridge.completeHardwareDrainSafe(reason.wireName)
            }
        }
        holder.ensureBootstrapped()

        // Start & bind HiResPlaybackService and sync visibility strictly after native init finishes
        // off-Main so HiResPlaybackService.onCreate() hits the lock-free fast path without stalling Frame 1.
        lifecycleScope.launch {
            val nativeReady = withContext(Dispatchers.IO) {
                NativeBridge.initIfNeeded(applicationContext)
            }
            if (nativeReady) {
                syncUiVisibility()
            }
            HiResPlaybackService.ensureStarted(applicationContext)
            bindPlaybackService()
        }
        observePlaybackServiceLifecycle()

        requestRequiredRuntimePermissions()
        handleUsbAttachedIntent(intent)
        handleWidgetLaunchIntent(intent)

        setContent {
            val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()

            LaunchedEffect(uiPrefs.pureBlackMode) {
                applySystemBarsTheme(uiPrefs.pureBlackMode)
            }

            RootScaffold(
                viewModel = viewModel,
                onRequestUsbDacConnect = { requestUsbDacConnect() },
                onRequestAllFilesAccess = { requestAllFilesAccessPermission() },
                onInstallApk = { apkPath -> installApkUpdate(apkPath) },
                onMoveToBackground = { moveToBackgroundSafely() },
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleUsbAttachedIntent(intent)
        handleWidgetLaunchIntent(intent)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (::viewModel.isInitialized && viewModel.isUsbHardwareVolumeControlActive()) {
            when (event.keyCode) {
                KeyEvent.KEYCODE_VOLUME_UP -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        viewModel.stepUsbHardwareVolume(+1)
                    }
                    return true
                }
                KeyEvent.KEYCODE_VOLUME_DOWN -> {
                    if (event.action == KeyEvent.ACTION_DOWN) {
                        viewModel.stepUsbHardwareVolume(-1)
                    }
                    return true
                }
                KeyEvent.KEYCODE_VOLUME_MUTE -> {
                    if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                        viewModel.toggleUsbHardwareMute()
                    }
                    return true
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    private fun handleWidgetLaunchIntent(intent: Intent?) {
        if (intent?.getBooleanExtra(EXTRA_OPEN_NOW_PLAYING, false) == true) {
            if (::viewModel.isInitialized) {
                viewModel.setNowPlayingExpanded(true)
            }
            intent.removeExtra(EXTRA_OPEN_NOW_PLAYING)
        }
    }

    override fun onStart() {
        super.onStart()
        isActivityStarted = true
        syncUiVisibility()
    }

    override fun onResume() {
        super.onResume()
        syncUiVisibility()
        if (!firstResumeHandled) {
            // Stage 2 of AppViewModel.bootstrap() handles initial post-first-frame storage hydration;
            // skip duplicate probe on initial onResume() to eliminate cold-start FUSE/MediaProvider contention.
            firstResumeHandled = true
        } else {
            viewModel.refreshStorageSnapshot(hasAllFilesAccess = hasAllFilesAccess(), scanJunk = false)
        }
    }

    override fun onStop() {
        isActivityStarted = false
        NativeBridge.setUiVisibilitySafe(false)
        HiResPlaybackService.getActiveInstance()?.savePlaybackSessionNow()
        super.onStop()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // HiResDapApp.onTrimMemory already dispatches ThumbDiskCache.trimMemory(level) +
        // NativeBridge.onTrimMemorySafe(level) once per process; only trim ViewModel-local caches here.
        if (::viewModel.isInitialized) {
            viewModel.onTrimMemory(level)
        }
    }

    override fun onDestroy() {
        usbStateCollectJob?.cancel()
        usbStateCollectJob = null
        unregisterScreenStateReceiver()

        // When permanently finishing, clear handler so HiResPlaybackService falls back to direct Rust JNI
        if (isFinishing) {
            HiResPlaybackService.setTransportHandler(null)
            HiResPlaybackService.setHardwareLatencyObserver(null)
            HiResPlaybackService.setHardwareDrainAckHandler(null)
        }

        if (serviceBound) {
            runCatching { unbindService(playbackServiceConnection) }
            serviceBound = false
        }
        boundService = null
        super.onDestroy()
    }

    private fun registerScreenStateReceiver() {
        if (screenReceiverRegistered) return
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_SCREEN_ON)
        }
        runCatching {
            ContextCompat.registerReceiver(
                this,
                screenStateReceiver,
                filter,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            screenReceiverRegistered = true
        }
    }

    private fun unregisterScreenStateReceiver() {
        if (!screenReceiverRegistered) return
        runCatching { unregisterReceiver(screenStateReceiver) }
        screenReceiverRegistered = false
    }

    private fun syncUiVisibility() {
        val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
        val isInteractive = pm?.isInteractive ?: true
        NativeBridge.setUiVisibilitySafe(isActivityStarted && isInteractive)
    }

    private fun moveToBackgroundSafely() {
        HiResPlaybackService.getActiveInstance()?.savePlaybackSessionNow()
        moveTaskToBack(true)
    }

    private fun observeRootKeepAliveBackState() {
        lifecycleScope.launch {
            val audioActiveFlow = viewModel.playbackMeta
                .map { it.isPlaying || it.buffering }
                .distinctUntilChanged()
            val scanBusyFlow = viewModel.scanProgressState
                .map { it.running }
                .distinctUntilChanged()
            val storageCleanupBusyFlow = viewModel.storageState
                .map { it.junkProgress.running || it.junkScanLoading }
                .distinctUntilChanged()
            val dedupBusyFlow = viewModel.dedupState
                .map { it.loading || it.cleaning }
                .distinctUntilChanged()
            val settingsKeepAliveFlow = viewModel.settingsState
                .map { st ->
                    val stage = st.updateProgress.stage
                    st.settings.closeToBackground ||
                        stage.equals("downloading", ignoreCase = true) ||
                        stage.equals("verifying", ignoreCase = true)
                }
                .distinctUntilChanged()

            val backgroundOpsFlow = combine(
                viewModel.hasActiveBackgroundTransfers,
                scanBusyFlow,
                storageCleanupBusyFlow,
                dedupBusyFlow,
            ) { transfers, scan, cleanup, dedup ->
                transfers || scan || cleanup || dedup
            }.distinctUntilChanged()

            combine(
                audioActiveFlow,
                backgroundOpsFlow,
                settingsKeepAliveFlow,
            ) { audioActive, backgroundOps, settingsKeepAlive ->
                audioActive || backgroundOps || settingsKeepAlive
            }
                .distinctUntilChanged()
                .collect { shouldKeepAlive ->
                    rootKeepAliveBackCallback.isEnabled = shouldKeepAlive
                }
        }
    }

    // ========================================================================
    // Edge-to-Edge Dark System Bars (#0C0D10 / #000000, Zero White Flash)
    // ========================================================================

    private fun applySystemBarsTheme(pureBlackMode: Boolean) {
        val barColor = if (pureBlackMode) PURE_BLACK_SYSTEM_BAR_COLOR else GRAPHITE_SYSTEM_BAR_COLOR
        if (!edgeToEdgeInitialized) {
            edgeToEdgeInitialized = true
            enableEdgeToEdge(
                statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
                navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            )
            window.isNavigationBarContrastEnforced = false
        }
        window.setBackgroundDrawable(ColorDrawable(barColor))
        window.decorView.setBackgroundColor(barColor)
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }
    }

    // ========================================================================
    // Playback Service Binding, Hardware Side Keys & DirectAudioTrackEngine
    // ========================================================================

    private fun bindPlaybackService() {
        if (serviceBound) return
        val serviceIntent = Intent(this, HiResPlaybackService::class.java)
        serviceBound = runCatching {
            bindService(serviceIntent, playbackServiceConnection, Context.BIND_AUTO_CREATE)
        }.getOrDefault(false)
    }

    private fun activePlaybackService(): HiResPlaybackService? =
        boundService ?: HiResPlaybackService.getActiveInstance()

    private fun wireTransportCommandHandler() {
        HiResPlaybackService.setTransportHandler(object : TransportCommandHandler {
            override fun onPlay() {
                lifecycleScope.launch { viewModel.play() }
            }

            override fun onPause() {
                activePlaybackService()?.directAudioEngine?.pauseStream()
                lifecycleScope.launch { viewModel.pause() }
            }

            override fun onTogglePlay() {
                lifecycleScope.launch {
                    if (!viewModel.uiPrefs.value.hardwareMediaKeysEnabled && !viewModel.playbackMeta.value.hasActiveTrack) {
                        return@launch
                    }
                    viewModel.togglePlay()
                }
            }

            override fun onNext() {
                lifecycleScope.launch { viewModel.nextTrack() }
            }

            override fun onPrev() {
                lifecycleScope.launch { viewModel.prevTrack() }
            }

            override fun onStop() {
                activePlaybackService()?.directAudioEngine?.stopStream()
                lifecycleScope.launch { viewModel.stop() }
            }

            override fun onSeekTo(positionMs: Long) {
                activePlaybackService()?.flushForSeek()
                lifecycleScope.launch { viewModel.seekTo(positionMs.coerceAtLeast(0L) / 1000.0) }
            }
        })
    }

    private fun observePlaybackServiceLifecycle() {
        lifecycleScope.launch {
            viewModel.playbackMeta.collectLatest { meta ->
                if (meta.hasActiveTrack || meta.isPlaying) {
                    if (!NativeBridge.isInitialized()) {
                        withContext(Dispatchers.IO) {
                            NativeBridge.initIfNeeded(applicationContext)
                        }
                    }
                    HiResPlaybackService.ensureStarted(applicationContext)
                    if (!serviceBound) {
                        bindPlaybackService()
                    }
                }
            }
        }
    }

    // ========================================================================
    // USB-C UAC2 External DAC Hotplug & Exclusive Bypass Controller
    // ========================================================================

    private fun observeUsbDacController(service: HiResPlaybackService) {
        usbStateCollectJob?.cancel()
        lastUsbExclusiveAttached = service.usbDacController.state.value.exclusiveAttached
        usbStateCollectJob = lifecycleScope.launch {
            service.usbDacController.state.collect { usbState ->
                if (usbState.exclusiveAttached != lastUsbExclusiveAttached) {
                    lastUsbExclusiveAttached = usbState.exclusiveAttached
                    service.directAudioEngine.setExternalUsbBypassActive(
                        active = usbState.exclusiveAttached,
                        usbDeviceName = usbState.productName,
                    )
                    if (usbState.exclusiveAttached) {
                        val name = usbState.productName.ifBlank { "外接 USB-C 解码器" }
                        viewModel.pushToast("已接管外接 USB-C 独占解码器: $name", ToastTone.SUCCESS)
                    } else {
                        // Respect HiResPlaybackService's 3-layer unplug safety interlock:
                        // NEVER auto-resume built-in speaker/headphone output on USB-C DAC detach!
                        service.directAudioEngine.pauseStream()
                        viewModel.pushToast("外接 USB-C 解码器已断开，已安全暂停输出", ToastTone.WARNING)
                    }
                    viewModel.refreshHardwareCaps()
                    viewModel.refreshUsbHardwareVolume(showHud = false)
                    viewModel.refreshPlaybackState()
                } else if (usbState.connected && !usbState.exclusiveAttached && !usbState.permissionPending) {
                    if (viewModel.settingsState.value.settings.autoSwitchUsbDac && usbState.lastError == null) {
                        service.usbDacController.requestConnectDac()
                    }
                }

                val err = usbState.lastError
                if (!err.isNullOrBlank() && err != lastUsbErrorShown) {
                    lastUsbErrorShown = err
                    viewModel.pushToast(err, ToastTone.WARNING)
                } else if (err.isNullOrBlank()) {
                    lastUsbErrorShown = null
                }
            }
        }
    }

    private fun handleUsbAttachedIntent(intent: Intent?) {
        if (intent?.action != UsbManager.ACTION_USB_DEVICE_ATTACHED) return
        val service = activePlaybackService()
        if (service == null) {
            pendingUsbAttachedIntent = intent
            if (NativeBridge.isInitialized()) {
                bindPlaybackService()
            }
            return
        }

        service.usbDacController.handleDeviceAttachedIntent(intent)
        val device = extractUsbDevice(intent) ?: return
        if (!UsbDacHostController.isUsbAudioClassDevice(device)) return

        if (viewModel.settingsState.value.settings.autoSwitchUsbDac) {
            service.usbDacController.requestConnectDac(device)
        } else {
            val friendly = UsbDacHostController.resolveFriendlyName(device)
            viewModel.pushToast("检测到 USB-C 解码器 $friendly，可在设置中一键接管", ToastTone.INFO)
            viewModel.refreshHardwareCaps()
        }
    }

    fun requestUsbDacConnect() {
        val service = activePlaybackService()
        if (service == null) {
            bindPlaybackService()
            viewModel.pushToast("正在启动音频服务，请稍候重试连接 USB DAC", ToastTone.INFO)
            return
        }
        val triggered = service.usbDacController.requestConnectDac()
        if (!triggered) {
            viewModel.pushToast("未检测到外接 USB-C Audio 解码器", ToastTone.INFO)
        }
        viewModel.refreshHardwareCaps()
    }

    private fun extractUsbDevice(intent: Intent): UsbDevice? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(UsbManager.EXTRA_DEVICE)
        }
    }

    // ========================================================================
    // Runtime Permissions & 1TB MicroSD All-Files Access
    // ========================================================================

    private fun registerActivityResultLaunchers() {
        runtimePermissionsLauncher = registerForActivityResult(
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { _ ->
            viewModel.refreshStorageSnapshot(hasAllFilesAccess = hasAllFilesAccess(), scanJunk = false)
        }

        allFilesAccessLauncher = registerForActivityResult(
            ActivityResultContracts.StartActivityForResult(),
        ) {
            val granted = hasAllFilesAccess()
            viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
            if (granted) {
                viewModel.pushToast("已获得全盘存储直访权限，可高速扫描 MicroSD 曲库", ToastTone.SUCCESS)
                viewModel.scanLibrary(incremental = true)
            }
        }

        unknownSourcesLauncher = registerForActivityResult(
            ActivityResultContracts.StartActivityForResult(),
        ) {
            val pendingPath = pendingInstallApkPath
            if (!pendingPath.isNullOrBlank() &&
                (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || packageManager.canRequestPackageInstalls())
            ) {
                pendingInstallApkPath = null
                installApkUpdate(pendingPath)
            }
        }
    }

    private fun requestRequiredRuntimePermissions() {
        val needed = buildList {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                if (ContextCompat.checkSelfPermission(
                        this@MainActivity,
                        Manifest.permission.POST_NOTIFICATIONS,
                    ) != PackageManager.PERMISSION_GRANTED
                ) {
                    add(Manifest.permission.POST_NOTIFICATIONS)
                }
                if (ContextCompat.checkSelfPermission(
                        this@MainActivity,
                        Manifest.permission.READ_MEDIA_AUDIO,
                    ) != PackageManager.PERMISSION_GRANTED
                ) {
                    add(Manifest.permission.READ_MEDIA_AUDIO)
                }
            } else {
                if (ContextCompat.checkSelfPermission(
                        this@MainActivity,
                        Manifest.permission.READ_EXTERNAL_STORAGE,
                    ) != PackageManager.PERMISSION_GRANTED
                ) {
                    add(Manifest.permission.READ_EXTERNAL_STORAGE)
                }
                if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.Q &&
                    ContextCompat.checkSelfPermission(
                        this@MainActivity,
                        Manifest.permission.WRITE_EXTERNAL_STORAGE,
                    ) != PackageManager.PERMISSION_GRANTED
                ) {
                    add(Manifest.permission.WRITE_EXTERNAL_STORAGE)
                }
            }
        }
        if (needed.isNotEmpty()) {
            runCatching {
                runtimePermissionsLauncher.launch(needed.toTypedArray())
            }
        }
    }

    fun hasAllFilesAccess(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.READ_EXTERNAL_STORAGE,
            ) == PackageManager.PERMISSION_GRANTED
        }
    }

    fun requestAllFilesAccessPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            requestRequiredRuntimePermissions()
            return
        }
        val appSpecific = Intent(
            Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
            Uri.parse("package:$packageName"),
        )
        runCatching {
            allFilesAccessLauncher.launch(appSpecific)
        }.onFailure {
            val general = Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)
            runCatching { allFilesAccessLauncher.launch(general) }
        }
    }

    // ========================================================================
    // FileProvider APK Self-Update Installer (Preserves DB & Keystore TEE)
    // ========================================================================

    fun installApkUpdate(apkPath: String) {
        val sourceFile = File(apkPath)
        if (!sourceFile.exists() || !sourceFile.isFile) {
            viewModel.pushToast("未找到已校验的安装包文件", ToastTone.ERROR)
            return
        }

        lifecycleScope.launch {
            val sigError = withContext(Dispatchers.IO) {
                verifyApkSigningCertificate(sourceFile)
            }
            if (sigError != null) {
                Log.w(TAG, "Blocked APK install due to signature check failure: $sigError")
                viewModel.pushToast(sigError, ToastTone.ERROR)
                return@launch
            }
            launchVerifiedApkInstaller(sourceFile)
        }
    }

    private fun verifyApkSigningCertificate(apkFile: File): String? {
        val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            PackageManager.GET_SIGNING_CERTIFICATES
        } else {
            @Suppress("DEPRECATION")
            PackageManager.GET_SIGNATURES
        }

        val installedInfo = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(flags.toLong()))
            } else {
                @Suppress("DEPRECATION")
                packageManager.getPackageInfo(packageName, flags)
            }
        }.getOrNull() ?: return "无法读取当前应用签名信息，已取消安装"

        val archiveInfo = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                packageManager.getPackageArchiveInfo(
                    apkFile.absolutePath,
                    PackageManager.PackageInfoFlags.of(flags.toLong()),
                )
            } else {
                @Suppress("DEPRECATION")
                packageManager.getPackageArchiveInfo(apkFile.absolutePath, flags)
            }
        }.getOrNull() ?: return "安装包解析失败，文件可能已损坏或非有效 APK"

        if (!archiveInfo.packageName.isNullOrBlank() && archiveInfo.packageName != packageName) {
            return "安装包应用包名不匹配 (${archiveInfo.packageName})，已阻止覆盖安装"
        }

        val installedDigests = extractCertSha256Set(installedInfo)
        val archiveDigests = extractCertSha256Set(archiveInfo)
        if (installedDigests.isEmpty() || archiveDigests.isEmpty()) {
            return "安装包缺少有效签名证书，已阻止安装"
        }
        val matched = archiveDigests.any { it in installedDigests }
        if (!matched) {
            return "安装包签名与当前应用不一致，已阻止安装（请使用官方同签名版本）"
        }
        return null
    }

    private fun extractCertSha256Set(info: android.content.pm.PackageInfo): Set<String> {
        val rawSigs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            val signingInfo = info.signingInfo
            when {
                signingInfo == null -> emptyArray()
                signingInfo.hasMultipleSigners() -> signingInfo.apkContentsSigners.orEmpty()
                else -> signingInfo.signingCertificateHistory.orEmpty()
            }
        } else {
            @Suppress("DEPRECATION")
            info.signatures.orEmpty()
        }
        if (rawSigs.isEmpty()) return emptySet()
        val digest = MessageDigest.getInstance("SHA-256")
        return rawSigs.mapTo(HashSet()) { sig ->
            digest.reset()
            digest.digest(sig.toByteArray()).joinToString("") { "%02x".format(it) }
        }
    }

    private fun launchVerifiedApkInstaller(sourceFile: File) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !packageManager.canRequestPackageInstalls()) {
            pendingInstallApkPath = sourceFile.absolutePath
            viewModel.pushToast("请先开启本应用安装未知来源权限，返回后自动继续安装", ToastTone.WARNING)
            val permIntent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:$packageName"),
            )
            runCatching {
                unknownSourcesLauncher.launch(permIntent)
            }.onFailure { err ->
                viewModel.pushToast("无法打开安装权限设置: ${err.message ?: "未知错误"}", ToastTone.ERROR)
            }
            return
        }

        val apkUri = runCatching {
            FileProvider.getUriForFile(this, FILE_PROVIDER_AUTHORITY, sourceFile)
        }.getOrElse {
            val stagedDir = File(cacheDir, "updates").apply { mkdirs() }
            val stagedFile = File(stagedDir, sourceFile.name.ifBlank { "hiresdap_update.apk" })
            runCatching {
                sourceFile.copyTo(stagedFile, overwrite = true)
                FileProvider.getUriForFile(this, FILE_PROVIDER_AUTHORITY, stagedFile)
            }.getOrNull()
        }

        if (apkUri == null) {
            viewModel.pushToast("无法为安装包生成安全 FileProvider URI", ToastTone.ERROR)
            return
        }

        val installIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(apkUri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }

        runCatching {
            startActivity(installIntent)
        }.onFailure { err ->
            Log.e(TAG, "Failed to launch APK installer", err)
            viewModel.pushToast("拉起系统安装器失败: ${err.message ?: "未知错误"}", ToastTone.ERROR)
        }
    }

    companion object {
        private const val TAG = "MainActivity"
        const val EXTRA_OPEN_NOW_PLAYING = "net.cnhifi.hiresdap.extra.OPEN_NOW_PLAYING"
    }
}
