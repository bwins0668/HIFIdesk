package net.cnhifi.hiresdap.audio

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbConstants
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import net.cnhifi.hiresdap.core.NativeBridge
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

data class UsbDacState(
    val connected: Boolean = false,
    val exclusiveAttached: Boolean = false,
    val permissionPending: Boolean = false,
    val deviceId: Int = -1,
    val vendorId: Int = 0,
    val productId: Int = 0,
    val productName: String = "",
    val manufacturerName: String = "",
    val nativeAttachStatusJson: String = "",
    val lastError: String? = null,
    val unplugGeneration: Long = 0L,
) {
    fun toJson(): String = JSONObject()
        .put("connected", connected)
        .put("exclusiveAttached", exclusiveAttached)
        .put("permissionPending", permissionPending)
        .put("deviceId", deviceId)
        .put("vendorId", vendorId)
        .put("productId", productId)
        .put("productName", productName)
        .put("manufacturerName", manufacturerName)
        .put("unplugGeneration", unplugGeneration)
        .put("lastError", lastError ?: JSONObject.NULL)
        .toString()
}

/**
 * USB Host controller for external USB-C UAC1/UAC2 DAC kernel-bypass exclusive mode.
 *
 * Detects USB Audio Class (`USB_CLASS_AUDIO = 1`) devices, acquires user permission,
 * opens `UsbDeviceConnection`, passes its live `fileDescriptor` to Rust `uac2_usb.rs`
 * via `NativeBridge.nativeAttachUsbDac`, and cleanly detaches on unplug or release.
 */
class UsbDacHostController(
    context: Context,
    autoAttachOnPlug: Boolean = false,
    private val onExclusiveAttachChanged: ((attached: Boolean, productName: String) -> Unit)? = null,
    private val onUsbAudioDeviceUnplugged: ((productName: String, wasExclusive: Boolean) -> Unit)? = null,
) {
    private val appContext: Context = context.applicationContext
    private val usbManager: UsbManager? =
        appContext.getSystemService(Context.USB_SERVICE) as? UsbManager

    private val lock = Any()
    private val autoAttachFlag = AtomicBoolean(autoAttachOnPlug)
    private val unplugGenCounter = AtomicLong(0L)
    private val lastEmergencyPauseElapsedMs = AtomicLong(0L)
    private val reaperWatchGen = AtomicLong(0L)
    private var receiverRegistered = false
    private var nativeDisconnectUnsubscribe: (() -> Unit)? = null
    private var reaperWatchThread: Thread? = null
    private var activeDevice: UsbDevice? = null
    private var activeConnection: UsbDeviceConnection? = null
    private var pendingPermissionDevice: UsbDevice? = null
    private var lastPermissionDeviceId: Int = -1
    private var lastPermissionRequestElapsedMs: Long = 0L

    // Lock-free mirrors for sub-millisecond unplug detection before acquiring [lock]
    @Volatile
    private var fastConnectedAudioDac: Boolean = false

    @Volatile
    private var fastExclusiveAttached: Boolean = false

    @Volatile
    private var fastActiveDeviceId: Int = -1

    @Volatile
    private var fastActiveVendorId: Int = 0

    @Volatile
    private var fastActiveProductId: Int = 0

    @Volatile
    private var fastActiveProductName: String = ""

    private val _state = MutableStateFlow(UsbDacState())
    val state: StateFlow<UsbDacState> = _state.asStateFlow()

    private val usbReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent == null) return
            when (intent.action) {
                ACTION_USB_PERMISSION -> {
                    val device = extractUsbDevice(intent)
                    val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                    handlePermissionResult(device, granted)
                }
                UsbManager.ACTION_USB_DEVICE_ATTACHED -> {
                    val device = extractUsbDevice(intent)
                    if (device != null && isUsbAudioClassDevice(device)) {
                        handleDevicePlugged(device)
                    }
                }
                UsbManager.ACTION_USB_DEVICE_DETACHED -> {
                    val device = extractUsbDevice(intent)
                    handleDeviceUnplugged(device, reason = "ACTION_USB_DEVICE_DETACHED")
                }
            }
        }
    }

    fun setAutoAttachOnPlug(enabled: Boolean) {
        autoAttachFlag.set(enabled)
    }

    fun isAutoAttachOnPlug(): Boolean = autoAttachFlag.get()

    fun startMonitoring() {
        synchronized(lock) {
            if (!receiverRegistered) {
                val filter = IntentFilter().apply {
                    addAction(ACTION_USB_PERMISSION)
                    addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
                    addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
                }
                ContextCompat.registerReceiver(
                    appContext,
                    usbReceiver,
                    filter,
                    ContextCompat.RECEIVER_EXPORTED,
                )
                receiverRegistered = true
            }
            if (nativeDisconnectUnsubscribe == null) {
                nativeDisconnectUnsubscribe = NativeBridge.subscribeTopic(TOPIC_USB_DAC_DISCONNECTED) { payload ->
                    handleNativeReaperDisconnected(payload)
                }
            }
            refreshDetectedDevicesLocked()
        }
    }

    fun stopMonitoring() {
        var notifyDetached = false
        synchronized(lock) {
            stopReaperWatchdogLocked()
            nativeDisconnectUnsubscribe?.invoke()
            nativeDisconnectUnsubscribe = null
            if (fastExclusiveAttached || _state.value.exclusiveAttached) {
                pausePlaybackSynchronouslyForRelease()
            }
            notifyDetached = detachCurrentDacLocked()
            pendingPermissionDevice = null
            lastPermissionDeviceId = -1
            if (receiverRegistered) {
                runCatching { appContext.unregisterReceiver(usbReceiver) }
                receiverRegistered = false
            }
        }
        if (notifyDetached) {
            onExclusiveAttachChanged?.invoke(false, "")
        }
    }

    fun scanConnectedDacs(): List<UsbDevice> {
        val mgr = usbManager ?: return emptyList()
        return runCatching {
            mgr.deviceList.values.filter(::isUsbAudioClassDevice)
        }.getOrDefault(emptyList())
    }

    fun handleDeviceAttachedIntent(intent: Intent?) {
        if (intent?.action != UsbManager.ACTION_USB_DEVICE_ATTACHED) return
        val device = extractUsbDevice(intent) ?: return
        if (isUsbAudioClassDevice(device)) {
            handleDevicePlugged(device)
        }
    }

    fun requestConnectDac(targetDevice: UsbDevice? = null): Boolean {
        val mgr = usbManager ?: run {
            _state.value = _state.value.copy(lastError = "设备不支持 USB Host 模式")
            return false
        }

        val liveDacs = scanConnectedDacs()
        val device = resolveLiveUsbDevice(targetDevice, liveDacs) ?: liveDacs.firstOrNull()
        if (device == null) {
            val gen = unplugGenCounter.get()
            synchronized(lock) {
                syncFastMirrorsLocked(connected = false, exclusive = false, device = null, displayName = "")
                _state.value = UsbDacState(
                    unplugGeneration = gen,
                    lastError = "未检测到外接 USB Audio 解码器",
                )
            }
            return false
        }

        if (!isUsbAudioClassDevice(device)) {
            _state.value = _state.value.copy(lastError = "目标 USB 设备不是 UAC 音频解码器")
            return false
        }

        if (mgr.hasPermission(device)) {
            return openAndAttachDevice(device)
        }

        val displayName = resolveFriendlyName(device)
        val nowMs = SystemClock.elapsedRealtime()
        synchronized(lock) {
            val cur = _state.value
            if (cur.permissionPending &&
                cur.deviceId == device.deviceId &&
                lastPermissionDeviceId == device.deviceId &&
                (nowMs - lastPermissionRequestElapsedMs) < PERMISSION_REQUEST_DEDUP_MS
            ) {
                return true
            }
            pendingPermissionDevice = device
            lastPermissionDeviceId = device.deviceId
            lastPermissionRequestElapsedMs = nowMs
            syncFastMirrorsLocked(
                connected = true,
                exclusive = false,
                device = device,
                displayName = displayName,
            )
            _state.value = UsbDacState(
                connected = true,
                exclusiveAttached = false,
                permissionPending = true,
                deviceId = device.deviceId,
                vendorId = device.vendorId,
                productId = device.productId,
                productName = displayName,
                manufacturerName = device.manufacturerName.orEmpty(),
                lastError = null,
                unplugGeneration = unplugGenCounter.get(),
            )
        }

        // Android 14+ requires an explicit Intent when creating a FLAG_MUTABLE PendingIntent
        val permissionIntent = Intent(ACTION_USB_PERMISSION)
            .setPackage(appContext.packageName)
            .putExtra(EXTRA_REQUESTED_DEVICE_ID, device.deviceId)
        val pendingFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        } else {
            PendingIntent.FLAG_UPDATE_CURRENT
        }
        val pendingIntent = PendingIntent.getBroadcast(
            appContext,
            USB_PERMISSION_REQUEST_CODE,
            permissionIntent,
            pendingFlags,
        )
        runCatching {
            mgr.requestPermission(device, pendingIntent)
        }.onFailure { err ->
            Log.e(TAG, "UsbManager.requestPermission failed", err)
            synchronized(lock) {
                pendingPermissionDevice = null
                lastPermissionDeviceId = -1
                _state.value = _state.value.copy(
                    permissionPending = false,
                    lastError = "请求 USB 独占权限失败: ${err.message ?: err.javaClass.simpleName}",
                )
            }
            return false
        }
        return true
    }

    fun detachCurrentDac() {
        // Pause active playback synchronously BEFORE detaching Rust UAC2 so Rust never reverts
        // `active_audio_device` to `"builtin-dac"` while `is_playing == true` (zero speaker blast),
        // and Rust `uac2.detach()` flushes zero-DC anti-pop silence cleanly before closing `fd`.
        if (fastExclusiveAttached || _state.value.exclusiveAttached) {
            pausePlaybackSynchronouslyForRelease()
        }
        val notifyDetached = synchronized(lock) {
            val detached = detachCurrentDacLocked()
            refreshDetectedDevicesLocked()
            detached
        }
        if (notifyDetached) {
            onExclusiveAttachChanged?.invoke(false, "")
        }
    }

    private fun handleDevicePlugged(device: UsbDevice) {
        var notifyPrevStaleDetached = false
        synchronized(lock) {
            val displayName = resolveFriendlyName(device)
            val currentActive = activeDevice
            val hasStaleSession = currentActive != null && (
                currentActive.deviceId != device.deviceId ||
                    !isActiveSessionHealthyLocked()
                )
            if (hasStaleSession) {
                notifyPrevStaleDetached = detachCurrentDacLocked()
            }
            if (!_state.value.exclusiveAttached) {
                pendingPermissionDevice = null
                lastPermissionDeviceId = -1
                syncFastMirrorsLocked(
                    connected = true,
                    exclusive = false,
                    device = device,
                    displayName = displayName,
                )
                _state.value = UsbDacState(
                    connected = true,
                    exclusiveAttached = false,
                    permissionPending = false,
                    deviceId = device.deviceId,
                    vendorId = device.vendorId,
                    productId = device.productId,
                    productName = displayName,
                    manufacturerName = device.manufacturerName.orEmpty(),
                    lastError = null,
                    unplugGeneration = unplugGenCounter.get(),
                )
            }
        }
        if (notifyPrevStaleDetached) {
            onExclusiveAttachChanged?.invoke(false, "")
        }
        if (autoAttachFlag.get()) {
            requestConnectDac(device)
        }
    }

    private fun handleNativeReaperDisconnected(payloadJson: String) {
        var payloadVid = 0
        var payloadPid = 0
        var payloadName = ""
        if (payloadJson.isNotBlank()) {
            runCatching {
                val obj = JSONObject(payloadJson)
                payloadVid = obj.optInt("vid", 0)
                payloadPid = obj.optInt("pid", 0)
                payloadName = obj.optString("productName", "")
            }
        }

        // Fast verification: only act if an exclusive session or matching USB DAC is currently active
        val curVid = fastActiveVendorId
        val curPid = fastActiveProductId
        val matchesActive = fastExclusiveAttached ||
            _state.value.exclusiveAttached ||
            (payloadVid != 0 && curVid == payloadVid && curPid == payloadPid)
        if (!matchesActive) return

        val nameHint = payloadName.ifBlank { fastActiveProductName }
        // Sub-millisecond emergency pause BEFORE acquiring [lock] or reverting route to built-in speaker!
        dispatchEmergencyUnplugPauseOnce(
            productName = nameHint,
            wasExclusive = true,
            reason = "native_usbfs_reaper_disconnect",
        )
        handleDeviceUnplugged(device = null, reason = "native_usbfs_reaper_disconnect")
    }

    private fun handleDeviceUnplugged(device: UsbDevice?, reason: String) {
        // Phase 0 (Lock-Free Sub-Millisecond Fast Path):
        // Pause active playback synchronously BEFORE touching [lock], BEFORE calling
        // `NativeBridge.detachUsbDacSafe()` (which reverts Rust route to `builtin-dac`), and
        // BEFORE mutating `_state.value.exclusiveAttached = false`, eliminating any window where
        // Android AudioFlinger or DirectAudioTrackEngine could reroute 0.0 dB music to loudspeaker!
        val fastMatch = fastMatchesUnpluggedAudioDevice(device)
        if (fastMatch) {
            val fastName = fastActiveProductName.ifBlank {
                device?.let(::resolveFriendlyName).orEmpty()
            }
            dispatchEmergencyUnplugPauseOnce(
                productName = fastName,
                wasExclusive = fastExclusiveAttached,
                reason = reason,
            )
        }

        var notifyExclusiveDetached = false
        var notifyPhysicalAudioUnplug = false
        var unpluggedName = ""
        var wasExclusive = false

        synchronized(lock) {
            val prevState = _state.value
            val currentActive = activeDevice
            val remainingDacs = scanConnectedDacs()

            val activeMatches = currentActive != null && (
                device == null ||
                    currentActive.deviceId == device.deviceId ||
                    currentActive.deviceName == device.deviceName ||
                    remainingDacs.none { it.deviceId == currentActive.deviceId }
                )

            val wasKnownAudioDevice = fastMatch ||
                activeMatches ||
                (device != null && (
                    isUsbAudioClassDevice(device) ||
                        prevState.deviceId == device.deviceId ||
                        (prevState.connected &&
                            prevState.vendorId == device.vendorId &&
                            prevState.productId == device.productId &&
                            prevState.vendorId != 0)
                    )) ||
                (prevState.connected && remainingDacs.isEmpty())

            if (wasKnownAudioDevice) {
                wasExclusive = prevState.exclusiveAttached || activeMatches || fastExclusiveAttached
                unpluggedName = prevState.productName.ifBlank {
                    fastActiveProductName.ifBlank {
                        device?.let(::resolveFriendlyName).orEmpty()
                    }
                }
                // Ensure Rust playback is paused BEFORE `detachCurrentDacLocked()` reverts route to `builtin-dac`.
                pausePlaybackSynchronouslyForRelease()
                unplugGenCounter.incrementAndGet()
                notifyPhysicalAudioUnplug = true
            }

            if (pendingPermissionDevice != null && (
                device == null ||
                    pendingPermissionDevice?.deviceId == device.deviceId ||
                    remainingDacs.none { it.deviceId == pendingPermissionDevice?.deviceId }
                )
            ) {
                pendingPermissionDevice = null
                lastPermissionDeviceId = -1
            }

            if (activeMatches || (device == null && (activeConnection != null || prevState.exclusiveAttached))) {
                notifyExclusiveDetached = detachCurrentDacLocked()
            }
            refreshDetectedDevicesLocked()
        }

        if (notifyPhysicalAudioUnplug) {
            dispatchEmergencyUnplugPauseOnce(
                productName = unpluggedName,
                wasExclusive = wasExclusive,
                reason = reason,
            )
        }
        if (notifyExclusiveDetached) {
            onExclusiveAttachChanged?.invoke(false, "")
        }
    }

    private fun fastMatchesUnpluggedAudioDevice(device: UsbDevice?): Boolean {
        if (!fastConnectedAudioDac && !fastExclusiveAttached) return false
        if (device == null) return true
        if (fastActiveDeviceId != -1 && device.deviceId == fastActiveDeviceId) return true
        if (fastActiveVendorId != 0 &&
            device.vendorId == fastActiveVendorId &&
            device.productId == fastActiveProductId
        ) {
            return true
        }
        if (fastExclusiveAttached && fastActiveDeviceId != -1) {
            return false
        }
        return isUsbAudioClassDevice(device)
    }

    private fun pausePlaybackSynchronouslyForRelease() {
        if (NativeBridge.isNativeLoaded() && NativeBridge.isInitialized()) {
            runCatching { NativeBridge.invokeSafe(CMD_PLAYBACK_PAUSE, "{}") }
        }
    }

    /**
     * Deduplicated sub-millisecond anti-speaker-blast pause:
     * 1. Synchronously pauses Rust `AudioEngineCoordinator` (`is_playing = false`).
     * 2. Synchronously invokes [onUsbAudioDeviceUnplugged] (`DirectAudioTrackEngine.pauseStream()`).
     */
    private fun dispatchEmergencyUnplugPauseOnce(
        productName: String,
        wasExclusive: Boolean,
        reason: String,
    ) {
        val nowMs = SystemClock.elapsedRealtime()
        val prevMs = lastEmergencyPauseElapsedMs.get()
        if (prevMs > 0L && (nowMs - prevMs) < EMERGENCY_PAUSE_DEDUP_MS) {
            return
        }
        if (!lastEmergencyPauseElapsedMs.compareAndSet(prevMs, nowMs)) {
            return
        }
        Log.i(TAG, "Emergency USB unplug pause ($reason, dac='$productName', exclusive=$wasExclusive)")
        pausePlaybackSynchronouslyForRelease()
        onUsbAudioDeviceUnplugged?.invoke(productName, wasExclusive)
    }

    private fun handlePermissionResult(device: UsbDevice?, granted: Boolean) {
        val mgr = usbManager
        val liveDacs = scanConnectedDacs()
        val fallbackPending = synchronized(lock) { pendingPermissionDevice }
        val resolvedDevice = resolveLiveUsbDevice(device, liveDacs)
            ?: resolveLiveUsbDevice(fallbackPending, liveDacs)
            ?: device
            ?: fallbackPending
            ?: liveDacs.firstOrNull()

        synchronized(lock) {
            pendingPermissionDevice = null
            lastPermissionDeviceId = -1
        }

        if (resolvedDevice == null) {
            _state.value = _state.value.copy(
                permissionPending = false,
                lastError = "USB 权限回调缺少设备信息",
            )
            return
        }

        // Android 14+ explicit PendingIntent quirk guard: verify `mgr.hasPermission(resolvedDevice)`
        // directly because some OEM ROMs omit EXTRA_PERMISSION_GRANTED even when user tapped Allow.
        val effectiveGranted = granted || (mgr?.hasPermission(resolvedDevice) == true)
        if (!effectiveGranted) {
            _state.value = _state.value.copy(
                connected = true,
                exclusiveAttached = false,
                permissionPending = false,
                deviceId = resolvedDevice.deviceId,
                vendorId = resolvedDevice.vendorId,
                productId = resolvedDevice.productId,
                productName = resolveFriendlyName(resolvedDevice),
                manufacturerName = resolvedDevice.manufacturerName.orEmpty(),
                lastError = "用户拒绝了 USB-C DAC 独占访问权限",
            )
            return
        }
        openAndAttachDevice(resolvedDevice)
    }

    private fun openAndAttachDevice(device: UsbDevice): Boolean {
        val mgr = usbManager ?: return false

        // Up to 2 bounded attempts (`60ms` settle backoff on hot-plug re-enumeration) so transient
        // kernel `snd-usb-audio` / `usbfs` probe races on fast USB-C re-plug never leave DAC unattached.
        for (attempt in 1..MAX_ATTACH_ATTEMPTS) {
            val liveTarget = resolveLiveUsbDevice(device, scanConnectedDacs()) ?: device
            val displayName = resolveFriendlyName(liveTarget)
            var notifyPrevDetached = false
            var retryNeeded = false

            synchronized(lock) {
                if (activeDevice?.deviceId == liveTarget.deviceId &&
                    activeConnection != null &&
                    isActiveSessionHealthyLocked()
                ) {
                    return true
                }
                notifyPrevDetached = detachCurrentDacLocked()

                val connection = try {
                    mgr.openDevice(liveTarget)
                } catch (t: Throwable) {
                    Log.e(TAG, "UsbManager.openDevice failed (attempt $attempt)", t)
                    null
                }

                if (connection == null) {
                    if (attempt < MAX_ATTACH_ATTEMPTS && mgr.hasPermission(liveTarget)) {
                        retryNeeded = true
                    } else {
                        syncFastMirrorsLocked(
                            connected = true,
                            exclusive = false,
                            device = liveTarget,
                            displayName = displayName,
                        )
                        _state.value = UsbDacState(
                            connected = true,
                            exclusiveAttached = false,
                            permissionPending = false,
                            deviceId = liveTarget.deviceId,
                            vendorId = liveTarget.vendorId,
                            productId = liveTarget.productId,
                            productName = displayName,
                            manufacturerName = liveTarget.manufacturerName.orEmpty(),
                            lastError = "无法打开 USB 设备描述符 (openDevice 返回 null)",
                            unplugGeneration = unplugGenCounter.get(),
                        )
                    }
                } else {
                    val fd = connection.fileDescriptor
                    if (fd < 0) {
                        runCatching { connection.close() }
                        if (attempt < MAX_ATTACH_ATTEMPTS && mgr.hasPermission(liveTarget)) {
                            retryNeeded = true
                        } else {
                            syncFastMirrorsLocked(
                                connected = true,
                                exclusive = false,
                                device = liveTarget,
                                displayName = displayName,
                            )
                            _state.value = _state.value.copy(
                                exclusiveAttached = false,
                                permissionPending = false,
                                lastError = "无效的 USB 文件描述符 fd=$fd",
                            )
                        }
                    } else {
                        val attachJson = NativeBridge.attachUsbDacSafe(
                            fd = fd,
                            vid = liveTarget.vendorId,
                            pid = liveTarget.productId,
                            productName = displayName,
                        )

                        val attachSucceeded = parseAttachOk(attachJson)
                        if (!attachSucceeded) {
                            runCatching { NativeBridge.detachUsbDacSafe() }
                            runCatching { connection.close() }
                            if (attempt < MAX_ATTACH_ATTEMPTS && mgr.hasPermission(liveTarget)) {
                                retryNeeded = true
                            } else {
                                syncFastMirrorsLocked(
                                    connected = true,
                                    exclusive = false,
                                    device = liveTarget,
                                    displayName = displayName,
                                )
                                _state.value = UsbDacState(
                                    connected = true,
                                    exclusiveAttached = false,
                                    permissionPending = false,
                                    deviceId = liveTarget.deviceId,
                                    vendorId = liveTarget.vendorId,
                                    productId = liveTarget.productId,
                                    productName = displayName,
                                    manufacturerName = liveTarget.manufacturerName.orEmpty(),
                                    nativeAttachStatusJson = attachJson,
                                    lastError = parseAttachError(attachJson) ?: "USB UAC2 驱动挂载失败",
                                    unplugGeneration = unplugGenCounter.get(),
                                )
                            }
                        } else {
                            // Retain connection reference for the entire duration Rust holds dup'd `fd`
                            activeDevice = liveTarget
                            activeConnection = connection
                            pendingPermissionDevice = null
                            lastPermissionDeviceId = -1
                            lastEmergencyPauseElapsedMs.set(0L)
                            syncFastMirrorsLocked(
                                connected = true,
                                exclusive = true,
                                device = liveTarget,
                                displayName = displayName,
                            )

                            _state.value = UsbDacState(
                                connected = true,
                                exclusiveAttached = true,
                                permissionPending = false,
                                deviceId = liveTarget.deviceId,
                                vendorId = liveTarget.vendorId,
                                productId = liveTarget.productId,
                                productName = displayName,
                                manufacturerName = liveTarget.manufacturerName.orEmpty(),
                                nativeAttachStatusJson = attachJson,
                                lastError = null,
                                unplugGeneration = unplugGenCounter.get(),
                            )
                            startReaperWatchdogLocked(liveTarget.deviceId, displayName)
                        }
                    }
                }
            }

            if (notifyPrevDetached && !_state.value.exclusiveAttached) {
                onExclusiveAttachChanged?.invoke(false, "")
            }

            if (_state.value.exclusiveAttached && activeDevice?.deviceId == liveTarget.deviceId) {
                onExclusiveAttachChanged?.invoke(true, displayName)
                return true
            }

            if (retryNeeded) {
                try {
                    Thread.sleep(ATTACH_RETRY_BACKOFF_MS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    return false
                }
                continue
            }
            return false
        }
        return false
    }

    private fun isActiveSessionHealthyLocked(): Boolean {
        val conn = activeConnection ?: return false
        val dev = activeDevice ?: return false
        if (conn.fileDescriptor < 0) return false
        val liveDacs = scanConnectedDacs()
        if (liveDacs.none { it.deviceId == dev.deviceId }) return false
        if (!NativeBridge.isNativeLoaded() || !NativeBridge.isInitialized()) {
            return _state.value.exclusiveAttached
        }
        return !isNativeSessionDisconnected()
    }

    private fun isNativeSessionDisconnected(): Boolean {
        if (!NativeBridge.isNativeLoaded() || !NativeBridge.isInitialized()) return false
        val raw = NativeBridge.invokeSafe(CMD_UAC2_STATUS, "{}")
        if (raw.isBlank()) return false
        return runCatching {
            val root = JSONObject(raw)
            val data = root.optJSONObject("data") ?: root
            val hwDisc = data.optBoolean("hardwareDisconnected", false)
            val connected = data.optBoolean("connected", true)
            val fdValid = data.optBoolean("fdValid", true)
            hwDisc || !connected || !fdValid
        }.getOrDefault(false)
    }

    /**
     * Starts a lightweight daemon watchdog active ONLY while `exclusiveAttached == true`
     * (`0% CPU` / non-existent when no USB DAC is attached) so if Android `BroadcastQueue` delays
     * `ACTION_USB_DEVICE_DETACHED`, native `usbfs` reaper `ENODEV`/`ESHUTDOWN`/`EPROTO` exit or
     * `UsbManager.deviceList` removal still triggers immediate playback pause within milliseconds.
     */
    private fun startReaperWatchdogLocked(watchedDeviceId: Int, watchedProductName: String) {
        stopReaperWatchdogLocked()
        val watchToken = reaperWatchGen.incrementAndGet()
        val worker = Thread(
            {
                while (reaperWatchGen.get() == watchToken && fastExclusiveAttached) {
                    try {
                        Thread.sleep(REAPER_WATCH_INTERVAL_MS)
                    } catch (_: InterruptedException) {
                        break
                    }
                    if (reaperWatchGen.get() != watchToken || !fastExclusiveAttached) {
                        break
                    }
                    val mgr = usbManager
                    val stillListed = mgr?.let { m ->
                        runCatching {
                            m.deviceList.values.any { it.deviceId == watchedDeviceId }
                        }.getOrDefault(true)
                    } ?: true

                    if (!stillListed || isNativeSessionDisconnected()) {
                        dispatchEmergencyUnplugPauseOnce(
                            productName = watchedProductName,
                            wasExclusive = true,
                            reason = if (!stillListed) {
                                "usb_device_vanished_before_broadcast"
                            } else {
                                "uac2_status_reaper_disconnected"
                            },
                        )
                        handleDeviceUnplugged(
                            device = null,
                            reason = "usb_reaper_watchdog",
                        )
                        break
                    }
                }
            },
            "HiRes-UsbReaperWatch",
        ).apply {
            isDaemon = true
        }
        reaperWatchThread = worker
        worker.start()
    }

    private fun stopReaperWatchdogLocked() {
        reaperWatchGen.incrementAndGet()
        val existing = reaperWatchThread
        reaperWatchThread = null
        if (existing != null && existing !== Thread.currentThread()) {
            runCatching { existing.interrupt() }
        }
    }

    private fun syncFastMirrorsLocked(
        connected: Boolean,
        exclusive: Boolean,
        device: UsbDevice?,
        displayName: String,
    ) {
        fastConnectedAudioDac = connected
        fastExclusiveAttached = exclusive
        fastActiveDeviceId = device?.deviceId ?: -1
        fastActiveVendorId = device?.vendorId ?: 0
        fastActiveProductId = device?.productId ?: 0
        fastActiveProductName = displayName
    }

    private fun resolveLiveUsbDevice(candidate: UsbDevice?, liveDacs: List<UsbDevice>): UsbDevice? {
        if (candidate == null) return null
        liveDacs.firstOrNull { it.deviceId == candidate.deviceId }?.let { return it }
        liveDacs.firstOrNull {
            it.vendorId == candidate.vendorId &&
                it.productId == candidate.productId &&
                candidate.vendorId != 0
        }?.let { return it }
        return null
    }

    /**
     * Detaches active UAC2 file descriptor while holding [lock].
     * Returns `true` if an exclusive session was previously active so caller can invoke
     * [onExclusiveAttachChanged] safely outside [lock].
     */
    private fun detachCurrentDacLocked(): Boolean {
        stopReaperWatchdogLocked()
        val hadActive = activeConnection != null ||
            activeDevice != null ||
            _state.value.exclusiveAttached ||
            fastExclusiveAttached
        fastExclusiveAttached = false
        if (hadActive) {
            runCatching { NativeBridge.detachUsbDacSafe() }
        }

        val conn = activeConnection
        activeConnection = null
        activeDevice = null
        if (conn != null) {
            runCatching { conn.close() }
        }

        if (hadActive) {
            _state.value = _state.value.copy(
                exclusiveAttached = false,
                permissionPending = false,
                nativeAttachStatusJson = "",
                unplugGeneration = unplugGenCounter.get(),
            )
        }
        return hadActive
    }

    private fun refreshDetectedDevicesLocked() {
        if (activeDevice != null && activeConnection != null) return
        val detected = scanConnectedDacs().firstOrNull()
        val gen = unplugGenCounter.get()
        if (detected == null) {
            syncFastMirrorsLocked(
                connected = false,
                exclusive = false,
                device = null,
                displayName = "",
            )
            _state.value = UsbDacState(unplugGeneration = gen)
        } else {
            val friendly = resolveFriendlyName(detected)
            syncFastMirrorsLocked(
                connected = true,
                exclusive = false,
                device = detected,
                displayName = friendly,
            )
            _state.value = UsbDacState(
                connected = true,
                exclusiveAttached = false,
                permissionPending = false,
                deviceId = detected.deviceId,
                vendorId = detected.vendorId,
                productId = detected.productId,
                productName = friendly,
                manufacturerName = detected.manufacturerName.orEmpty(),
                lastError = null,
                unplugGeneration = gen,
            )
        }
    }

    private fun extractUsbDevice(intent: Intent): UsbDevice? {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(UsbManager.EXTRA_DEVICE)
        }
    }

    private fun parseAttachOk(json: String): Boolean {
        if (json.isBlank()) return false
        return runCatching {
            val obj = JSONObject(json)
            if (obj.has("ok")) obj.optBoolean("ok", false) else !obj.has("error")
        }.getOrDefault(false)
    }

    private fun parseAttachError(json: String): String? {
        if (json.isBlank()) return null
        return runCatching {
            val obj = JSONObject(json)
            val errObj = obj.optJSONObject("error")
            errObj?.optString("message")?.takeIf { it.isNotBlank() }
                ?: obj.optString("message").takeIf { it.isNotBlank() }
        }.getOrNull()
    }

    companion object {
        private const val TAG = "UsbDacHostController"
        const val ACTION_USB_PERMISSION: String = "net.cnhifi.hiresdap.action.USB_PERMISSION"
        const val TOPIC_USB_DAC_DISCONNECTED: String = "usb:dac-disconnected"
        private const val EXTRA_REQUESTED_DEVICE_ID: String = "requested_usb_device_id"
        private const val CMD_PLAYBACK_PAUSE: String = "playback_pause"
        private const val CMD_UAC2_STATUS: String = "uac2_status"
        private const val USB_PERMISSION_REQUEST_CODE = 4201
        private const val PERMISSION_REQUEST_DEDUP_MS = 1_500L
        private const val EMERGENCY_PAUSE_DEDUP_MS = 250L
        private const val REAPER_WATCH_INTERVAL_MS = 40L
        private const val MAX_ATTACH_ATTEMPTS = 2
        private const val ATTACH_RETRY_BACKOFF_MS = 60L

        fun isUsbAudioClassDevice(device: UsbDevice): Boolean {
            if (device.deviceClass == UsbConstants.USB_CLASS_AUDIO) return true
            for (i in 0 until device.interfaceCount) {
                if (device.getInterface(i).interfaceClass == UsbConstants.USB_CLASS_AUDIO) {
                    return true
                }
            }
            return false
        }

        fun resolveFriendlyName(device: UsbDevice): String {
            val product = device.productName?.trim().orEmpty()
            if (product.isNotBlank()) return product
            val mfg = device.manufacturerName?.trim().orEmpty()
            val vidPid = String.format("%04X:%04X", device.vendorId, device.productId)
            return if (mfg.isNotBlank()) "$mfg USB DAC ($vidPid)" else "USB Audio DAC ($vidPid)"
        }
    }
}
