package net.cnhifi.hiresdap.ui.settings

import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.Backup
import androidx.compose.material.icons.rounded.BarChart
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Cloud
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.DarkMode
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Language
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.LinkOff
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Person
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material.icons.rounded.Restore
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SystemUpdate
import androidx.compose.material.icons.rounded.TouchApp
import androidx.compose.material.icons.rounded.Upload
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.ViewAgenda
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.VpnKey
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import net.cnhifi.hiresdap.audio.DirectAudioTrackEngine
import net.cnhifi.hiresdap.audio.HiResPlaybackService
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.AppSettings
import net.cnhifi.hiresdap.state.AppUpdateCheckResult
import net.cnhifi.hiresdap.state.AppUpdateProgressEvent
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.BaiduAuthStatus
import net.cnhifi.hiresdap.state.BaiduConfig
import net.cnhifi.hiresdap.state.DapJson
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.HardwareAudioCapabilities
import net.cnhifi.hiresdap.state.NativeCommands
import net.cnhifi.hiresdap.state.SiteAuthStatus
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.state.UiPrefs
import net.cnhifi.hiresdap.state.UsbHardwareVolumeState
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.components.formatSampleRateLabel
import net.cnhifi.hiresdap.ui.components.formatTransferSpeed
import net.cnhifi.hiresdap.ui.components.sanitizeDeviceName
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import org.json.JSONObject
import java.io.File
import java.net.URLEncoder
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

enum class ExclusiveSettingsTab(val label: String) {
    AUDIO("音频硬件"),
    APPEARANCE("显示交互"),
    ACCOUNTS("账号凭证"),
    BACKUP_UPDATE("备份更新"),
}

@Immutable
private data class SettingsPlaybackSlice(
    val hasActiveTrack: Boolean = false,
    val outputSampleRate: Int = 0,
    val sourceSampleRate: Int = 0,
    val usbUac2Active: Boolean = false,
    val directHardwareActive: Boolean = false,
    val dopActive: Boolean = false,
)

private data class ClockMatrixCell(
    val label: String,
    val sampleRateHz: Int? = null,
    val dsdKind: String? = null,
)

private val CLOCK_MATRIX_ROWS: List<List<ClockMatrixCell>> = listOf(
    listOf(
        ClockMatrixCell("44.1k", sampleRateHz = 44_100),
        ClockMatrixCell("48k", sampleRateHz = 48_000),
        ClockMatrixCell("88.2k", sampleRateHz = 88_200),
        ClockMatrixCell("96k", sampleRateHz = 96_000),
    ),
    listOf(
        ClockMatrixCell("176.4k", sampleRateHz = 176_400),
        ClockMatrixCell("192k", sampleRateHz = 192_000),
        ClockMatrixCell("352.8k", sampleRateHz = 352_800),
        ClockMatrixCell("384k", sampleRateHz = 384_000),
    ),
    listOf(
        ClockMatrixCell("768k", sampleRateHz = 768_000),
        ClockMatrixCell("DSD64", dsdKind = "DSD64"),
        ClockMatrixCell("DSD128", dsdKind = "DSD128"),
        ClockMatrixCell("DSD256", dsdKind = "DSD256"),
    ),
)

private val DAC_LOCK_DELAY_TIERS: List<Pair<Int, String>> = listOf(
    0 to "0ms",
    100 to "100ms",
    150 to "150ms",
    300 to "300ms",
)

private val DSD_FIR_RATE_TIERS: List<Pair<Int, String>> = listOf(
    0 to "自适应",
    88_200 to "88.2k",
    176_400 to "176.4k",
    352_800 to "352.8k",
)

private val RAM_PRELOAD_TIERS: List<Pair<Int, String>> = listOf(
    16 to "16 MB",
    32 to "32 MB",
    64 to "64 MB",
    128 to "128 MB",
)

private val USB_HW_VOLUME_CEILING_TIERS: List<Pair<Float, String>> = listOf(
    -36f to "-36 dB",
    -24f to "-24 dB",
    -18f to "-18 dB",
    -12f to "-12 dB",
)

private val CONCURRENT_DOWNLOAD_TIERS: List<Pair<Int, String>> = listOf(
    1 to "1 任务 (稳速)",
    2 to "2 任务 (并发)",
)

private val FOLDER_TEMPLATE_PRESETS: List<Pair<String, String>> = listOf(
    "{artist} - {album} [{format}]" to "单层归档：艺人 - 专辑 [规格]",
    "{artist}/{album}" to "双层目录：艺人 / 专辑",
)

private const val GITHUB_REPO_SLUG = "bwins0668/HIFIdesk"
private val COOKIE_HEADER_PREFIX_RE = Regex("^(?i)(?:set-)?cookie\\s*:\\s*")
private val INVISIBLE_PASTE_CHARS_RE = Regex("[\\u200B\\uFEFF]")
private val WHITESPACE_COLLAPSE_RE = Regex("\\s+")

/**
 * Settings Screen (`375x667 dp` @ 2x, Adreno 610 Zero-Blur 60 FPS).
 *
 * Strictly enforces Redline #0 (Zero EQ, Zero ReplayGain, Zero software volume scaling,
 * permanent 0.0 dB bit-exact hardware output) with 4 clean segmented sub-tabs:
 * - `音频硬件`: Built-in DAC & USB-C UAC2 output channels, Hardware Clock Matrix, DSD protocol,
 *   45ms anti-pop drain, channel guard, `dacLockDelayMs`, and 16..128 MB ring cap.
 * - `显示交互`: Pure Black mode, bottom-thumb search, split-deck, quick NowPlaying delete,
 *   peak meter hairline, hardware side keys, zero-image track list + Download Archive & Cover Strategy.
 * - `账号凭证`: Site account login & Baidu SVIP BDUSS sync with Base64 `=`/`==` padding-preserving paste normalizer.
 * - `备份更新`: Cross-platform `.hiresbackup` SAF (`CreateDocument`) + Direct TF export/import + GitHub APK updater.
 */
@Composable
fun ExclusiveSettingsScreen(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
    initialTab: ExclusiveSettingsTab = ExclusiveSettingsTab.AUDIO,
    bottomContentPadding: Dp = 112.dp,
    onRequestUsbDacConnect: (() -> Unit)? = null,
    onInstallApk: ((apkPath: String) -> Unit)? = null,
) {
    val context = LocalContext.current
    val coroutineScope = rememberCoroutineScope()

    val settingsState by viewModel.settingsState.collectAsStateWithLifecycle()
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val usbHwVol by viewModel.usbHwVolumeState.collectAsStateWithLifecycle()
    val isDedicatedDap = remember { DirectAudioTrackEngine.isDedicatedHifiDapHardware() }
    val playbackSlice by remember(viewModel) {
        viewModel.playbackMeta
            .map { meta ->
                SettingsPlaybackSlice(
                    hasActiveTrack = meta.hasActiveTrack,
                    outputSampleRate = meta.signalPath.outputSampleRate,
                    sourceSampleRate = meta.signalPath.sourceSampleRate.takeIf { it > 0 } ?: meta.sampleRate,
                    usbUac2Active = meta.usbUac2Active,
                    directHardwareActive = meta.directHardwareActive,
                    dopActive = meta.dopActive,
                )
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.playbackMeta.value.let { meta ->
            SettingsPlaybackSlice(
                hasActiveTrack = meta.hasActiveTrack,
                outputSampleRate = meta.signalPath.outputSampleRate,
                sourceSampleRate = meta.signalPath.sourceSampleRate.takeIf { it > 0 } ?: meta.sampleRate,
                usbUac2Active = meta.usbUac2Active,
                directHardwareActive = meta.directHardwareActive,
                dopActive = meta.dopActive,
            )
        },
    )
    val storageState by viewModel.storageState.collectAsStateWithLifecycle()

    var activeTabName by rememberSaveable { mutableStateOf(initialTab.name) }
    val activeTab = remember(activeTabName) {
        ExclusiveSettingsTab.entries.firstOrNull { it.name == activeTabName }
            ?: ExclusiveSettingsTab.AUDIO
    }

    val installedVersionName = remember(context) { resolveInstalledVersionName(context) }
    var lastExportedBackupPath by rememberSaveable { mutableStateOf<String?>(null) }
    var safExporting by remember { mutableStateOf(false) }

    val safExportBackupLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.CreateDocument("application/json"),
    ) { uri ->
        if (uri != null) {
            safExporting = true
            coroutineScope.launch {
                val staged = File(
                    context.cacheDir,
                    "saf_export_${System.currentTimeMillis()}.hiresbackup",
                )
                val exportResult = runCatching {
                    withContext(Dispatchers.IO) {
                        if (NativeBridge.isNativeLoaded()) {
                            val raw = NativeBridge.invokeSafe(
                                NativeCommands.BACKUP_EXPORT,
                                JSONObject().put("destPath", staged.absolutePath).toString(),
                            )
                            DapJson.unwrapEnvelope(raw)
                        } else {
                            withContext(Dispatchers.Main) {
                                viewModel.exportBackup(staged.absolutePath)
                            }
                            var waitedMs = 0L
                            while ((!staged.exists() || staged.length() <= 0L) && waitedMs < 2_500L) {
                                delay(50L)
                                waitedMs += 50L
                            }
                        }
                        if (!staged.exists() || staged.length() <= 0L) {
                            error("生成临时备份包失败")
                        }
                        context.contentResolver.openOutputStream(uri)?.use { output ->
                            staged.inputStream().use { input ->
                                input.copyTo(output, bufferSize = 32 * 1024)
                            }
                            output.flush()
                        } ?: error("无法写入所选保存位置")
                    }
                }
                runCatching { staged.delete() }
                safExporting = false
                exportResult
                    .onSuccess {
                        val displayUri = uri.lastPathSegment?.takeIf { it.isNotBlank() } ?: uri.toString()
                        lastExportedBackupPath = "SAF: $displayUri"
                        viewModel.pushToast("已导出无密钥曲库备份 (.hiresbackup)", ToastTone.SUCCESS)
                    }
                    .onFailure { err ->
                        viewModel.pushToast(err.message ?: "系统文件选择器导出失败", ToastTone.ERROR)
                    }
            }
        }
    }

    val importBackupLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri ->
        if (uri != null) {
            val copied = copyUriToCacheFile(context, uri, "import_restore.hiresbackup")
            if (copied != null) {
                viewModel.importBackup(copied.absolutePath)
            } else {
                viewModel.pushToast("无法读取所选 .hiresbackup 文件", ToastTone.ERROR)
            }
        }
    }

    val importJournalLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument(),
    ) { uri ->
        if (uri != null) {
            val copied = copyUriToCacheFile(context, uri, "import_journal.hiressnap.json")
            if (copied != null) {
                viewModel.importJournalSnapshot(copied.absolutePath)
            } else {
                viewModel.pushToast("无法读取所选 .hiressnap.json 快照文件", ToastTone.ERROR)
            }
        }
    }

    LaunchedEffect(activeTab) {
        when (activeTab) {
            ExclusiveSettingsTab.AUDIO -> viewModel.refreshHardwareCaps()
            ExclusiveSettingsTab.APPEARANCE, ExclusiveSettingsTab.BACKUP_UPDATE -> {
                if (storageState.snapshot.volumes.isEmpty()) {
                    viewModel.refreshStorageSnapshot(scanJunk = false)
                }
            }
            ExclusiveSettingsTab.ACCOUNTS -> Unit
        }
    }

    val effectiveDefaultDir = storageState.snapshot.defaultMusicDir
        .ifBlank { settingsState.settings.defaultDownloadDir }
        .ifBlank { "/storage/emulated/0/Music" }

    val usbUac2Connected = settingsState.hardwareCaps.usbUac2Connected || playbackSlice.usbUac2Active
    val rawActiveHalRateHz = if (playbackSlice.hasActiveTrack) {
        playbackSlice.outputSampleRate.takeIf { it > 0 } ?: settingsState.hardwareCaps.routedSampleRate
    } else {
        0
    }
    // Never surface raw PDM 11.3 MHz on Built-in PCM route; always show actual HAL routed PCM clock.
    val activeHalRateHz = if (!usbUac2Connected && rawActiveHalRateHz >= 2_800_000) {
        settingsState.hardwareCaps.routedSampleRate.takeIf { it in 1 until 2_800_000 } ?: 0
    } else {
        rawActiveHalRateHz
    }

    val headerBitPerfectReady = usbUac2Connected ||
        settingsState.hardwareCaps.directPcmSupported ||
        playbackSlice.directHardwareActive

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(DapColors.bg)
            .imePadding(),
    ) {
        // Header + 4-way segmented tabs (opaque graphite / pure black, zero blur)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.surface)
                .padding(horizontal = 12.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "设置",
                    color = DapColors.textPrimary,
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                )

                when {
                    settingsState.saving -> {
                        SpecBadgePill(text = "保存中", tone = BadgeTone.GOLD, compact = true)
                    }
                    headerBitPerfectReady -> {
                        SpecBadgePill(text = "Bit-Perfect", tone = BadgeTone.EMERALD, compact = true)
                    }
                    else -> {
                        SpecBadgePill(text = "0.0 dB 通道", tone = BadgeTone.AMBER, compact = true)
                    }
                }
            }

            SettingsSegmentedTabBar(
                activeTab = activeTab,
                onSelect = { activeTabName = it.name },
            )
        }

        HorizontalDivider(thickness = 1.dp, color = DapColors.border)

        LazyColumn(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentPadding = PaddingValues(
                start = 12.dp,
                end = 12.dp,
                top = 8.dp,
                bottom = maxOf(bottomContentPadding, 72.dp),
            ),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            when (activeTab) {
                ExclusiveSettingsTab.AUDIO -> {
                    val directPcmReady = settingsState.hardwareCaps.directPcmSupported ||
                        playbackSlice.directHardwareActive
                    val builtinFallbackLabel = if (isDedicatedDap) "机身内置双 DAC" else "机身内置音频通道"
                    val builtinDisplayName = sanitizeDeviceName(
                        settingsState.hardwareCaps.deviceName,
                        builtinFallbackLabel,
                    )

                    item(key = "audio_channels", contentType = "settings_audio_channels") {
                        ActiveAudioChannelsSection(
                            hardwareCaps = settingsState.hardwareCaps,
                            playbackSlice = playbackSlice,
                            activeHalRateHz = activeHalRateHz,
                            settings = settingsState.settings,
                            isDedicatedDap = isDedicatedDap,
                            usbHwVol = usbHwVol,
                            onRefreshCaps = { viewModel.refreshHardwareCaps() },
                            onAutoSwitchUsbChange = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(autoSwitchUsbDac = enabled))
                            },
                            onSetUsbHwVolumeDb = { db -> viewModel.setUsbHardwareVolumeDb(db) },
                            onStepUsbHwVolume = { delta -> viewModel.stepUsbHardwareVolume(delta, 1.5f) },
                            onToggleUsbHwMute = { viewModel.toggleUsbHardwareMute() },
                            onRequestUsbConnect = {
                                if (onRequestUsbDacConnect != null) {
                                    onRequestUsbDacConnect()
                                } else {
                                    val service = HiResPlaybackService.getActiveInstance()
                                    val triggered = service?.usbDacController?.requestConnectDac() ?: false
                                    if (!triggered) {
                                        viewModel.pushToast("未检测到待授权的外置 USB-C 解码器", ToastTone.INFO)
                                    }
                                    viewModel.refreshHardwareCaps()
                                }
                            },
                        )
                    }

                    item(key = "dac_clock_matrix", contentType = "settings_clock_matrix") {
                        DacHardwareClockMatrixCard(
                            hardwareCaps = settingsState.hardwareCaps,
                            activeSampleRateHz = activeHalRateHz,
                            usbUac2Active = usbUac2Connected,
                            dopActive = playbackSlice.dopActive,
                        )
                    }

                    item(key = "dsd_output_selector", contentType = "settings_dsd_selector") {
                        DsdOutputSelectorCard(
                            settings = settingsState.settings,
                            usbUac2Connected = usbUac2Connected,
                            nativeDsdSupported = settingsState.hardwareCaps.nativeDsdSupported,
                            directPcmReady = directPcmReady,
                            isDedicatedDap = isDedicatedDap,
                            builtinDeviceName = builtinDisplayName,
                            onModeSelect = { mode ->
                                viewModel.saveSettings(settingsState.settings.copy(dsdOutputMode = mode))
                            },
                            onFallbackRateSelect = { rate ->
                                viewModel.saveSettings(settingsState.settings.copy(dsdTargetSampleRate = rate))
                            },
                        )
                    }

                    item(key = "immutable_bit_perfect_rows", contentType = "settings_pure_audio") {
                        PureAudioOutputCard(
                            antiPopEnabled = settingsState.settings.antiPopDrainEnabled,
                            channelGuardEnabled = settingsState.settings.channelGuardEnabled,
                            dacLockDelayMs = settingsState.settings.dacLockDelayMs,
                            usbHwVolumeGuardEnabled = settingsState.settings.usbHwVolumeGuardEnabled,
                            usbHwVolumeSafeCeilingDb = settingsState.settings.usbHwVolumeSafeCeilingDb,
                            onAntiPopToggle = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(antiPopDrainEnabled = enabled))
                            },
                            onChannelGuardToggle = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(channelGuardEnabled = enabled))
                            },
                            onDacLockDelaySelect = { delayMs ->
                                viewModel.saveSettings(settingsState.settings.copy(dacLockDelayMs = delayMs))
                            },
                            onUsbHwVolumeGuardToggle = { enabled ->
                                viewModel.saveSettings(
                                    settingsState.settings.copy(usbHwVolumeGuardEnabled = enabled),
                                )
                            },
                            onUsbHwVolumeSafeCeilingSelect = { ceilingDb ->
                                viewModel.saveSettings(
                                    settingsState.settings.copy(usbHwVolumeSafeCeilingDb = ceilingDb),
                                )
                            },
                        )
                    }

                    item(key = "ram_preload_cap", contentType = "settings_ram_preload") {
                        RamPreloadCapCard(
                            currentMb = settingsState.settings.ramPreloadMaxMb,
                            onSelectTier = { mb ->
                                viewModel.saveSettings(settingsState.settings.copy(ramPreloadMaxMb = mb))
                            },
                        )
                    }
                }

                ExclusiveSettingsTab.APPEARANCE -> {
                    item(key = "appearance_toggles", contentType = "settings_appearance_toggles") {
                        AppearanceInteractionSection(
                            uiPrefs = uiPrefs,
                            closeToBackground = settingsState.settings.closeToBackground,
                            onPureBlackToggle = { viewModel.setPureBlackMode(it) },
                            onBottomThumbToggle = { viewModel.setBottomThumbMode(it) },
                            onSplitDeckToggle = { viewModel.setSplitDeckMode(it) },
                            onQuickNowPlayingDeleteToggle = { viewModel.setQuickNowPlayingDelete(it) },
                            onPeakMeterToggle = { viewModel.setPeakMeterEnabled(it) },
                            onHardwareKeysToggle = { viewModel.setHardwareMediaKeysEnabled(it) },
                            onZeroImageToggle = { viewModel.setZeroImageTrackMode(it) },
                            onCloseToBackgroundToggle = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(closeToBackground = enabled))
                            },
                        )
                    }

                    item(key = "download_archive_cover_strategy", contentType = "settings_download_strategy") {
                        DownloadArchiveCoverStrategyCard(
                            settings = settingsState.settings,
                            effectiveDefaultDir = effectiveDefaultDir,
                            onOpenStorageManager = {
                                viewModel.selectTab(DapTab.STORAGE)
                            },
                            onSelectFolderTemplate = { template ->
                                viewModel.saveSettings(settingsState.settings.copy(folderTemplate = template))
                            },
                            onMaxConcurrentDownloadsChange = { count ->
                                viewModel.saveSettings(
                                    settingsState.settings.copy(maxConcurrentDownloads = count.coerceIn(1, 2)),
                                )
                            },
                            onAutoDeleteArchivesChange = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(autoDeleteArchives = enabled))
                            },
                            onAutoCleanCloudTempChange = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(autoCleanCloudTemp = enabled))
                            },
                            onAutoFetchOnlineCoversChange = { enabled ->
                                viewModel.saveSettings(settingsState.settings.copy(autoFetchOnlineCovers = enabled))
                            },
                            onFetchMissingCoversNow = {
                                viewModel.autoFetchMissingCovers()
                            },
                        )
                    }
                }

                ExclusiveSettingsTab.ACCOUNTS -> {
                    item(key = "site_account", contentType = "settings_site_account") {
                        SiteAccountCard(
                            siteAuth = settingsState.siteAuth,
                            onDirectLogin = { phone, password -> viewModel.siteLogin(phone, password) },
                            onWebViewLogin = { viewModel.openAuthWebView(AuthWebViewMode.SITE) },
                            onLogout = { viewModel.siteLogout() },
                        )
                    }

                    item(key = "baidu_svip_account", contentType = "settings_baidu_account") {
                        BaiduSvipAccountCard(
                            config = settingsState.baiduConfig,
                            auth = settingsState.baiduAuth,
                            onSaveConfig = { key, secret, dir ->
                                viewModel.saveBaiduConfig(key, secret, dir)
                            },
                            onStartOauth = { appKey ->
                                if (appKey.isBlank()) {
                                    viewModel.pushToast("请先填写百度网盘开放平台 AppKey", ToastTone.WARNING)
                                } else {
                                    launchBaiduOauthBrowser(context, appKey)
                                }
                            },
                            onCompleteOauthCode = { code ->
                                viewModel.completeBaiduOauthCode(code)
                            },
                            onOpenWebViewBduss = { viewModel.openAuthWebView(AuthWebViewMode.BAIDU) },
                            onImportCookies = { cookieOrBduss ->
                                viewModel.importBaiduCookies(cookieOrBduss)
                            },
                            onEmptyClipboard = {
                                viewModel.pushToast("剪贴板为空，请先复制 BDUSS 或 Cookie 字符串", ToastTone.WARNING)
                            },
                            onDisconnect = { viewModel.baiduDisconnect() },
                        )
                    }
                }

                ExclusiveSettingsTab.BACKUP_UPDATE -> {
                    item(key = "backup_bundle_card", contentType = "settings_backup_bundle") {
                        BackupBundleCard(
                            lastExportedPath = lastExportedBackupPath,
                            safExporting = safExporting,
                            onSafExportClick = {
                                val timestamp = SimpleDateFormat("yyyyMMdd_HHmm", Locale.US).format(Date())
                                runCatching {
                                    safExportBackupLauncher.launch("HiResDesk_$timestamp.hiresbackup")
                                }.onFailure {
                                    viewModel.pushToast("无法打开系统保存位置选择器", ToastTone.ERROR)
                                }
                            },
                            onDirectExportClick = {
                                val baseDir = storageState.snapshot.defaultMusicDir
                                    .ifBlank { settingsState.settings.defaultDownloadDir }
                                    .ifBlank {
                                        Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS).absolutePath
                                    }
                                val timestamp = SimpleDateFormat("yyyyMMdd_HHmm", Locale.US).format(Date())
                                val destPath = "${baseDir.trimEnd('/')}/HiResDesk_$timestamp.hiresbackup"
                                lastExportedBackupPath = destPath
                                viewModel.exportBackup(destPath)
                            },
                            onImportClick = {
                                runCatching {
                                    importBackupLauncher.launch(arrayOf("*/*"))
                                }.onFailure {
                                    viewModel.pushToast("无法打开系统文件选择器", ToastTone.ERROR)
                                }
                            },
                            onExportJournalClick = {
                                val baseDir = storageState.snapshot.defaultMusicDir
                                    .ifBlank { settingsState.settings.defaultDownloadDir }
                                    .ifBlank {
                                        Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS).absolutePath
                                    }
                                val timestamp = SimpleDateFormat("yyyyMMdd_HHmm", Locale.US).format(Date())
                                val destPath = "${baseDir.trimEnd('/')}/HiResDesk_$timestamp.hiressnap.json"
                                lastExportedBackupPath = destPath
                                viewModel.exportJournalSnapshot(destPath)
                            },
                            onImportJournalClick = {
                                runCatching {
                                    importJournalLauncher.launch(arrayOf("*/*"))
                                }.onFailure {
                                    viewModel.pushToast("无法打开系统文件选择器", ToastTone.ERROR)
                                }
                            },
                        )
                    }

                    item(key = "github_apk_updater_card", contentType = "settings_ota_updater") {
                        GitHubApkUpdaterCard(
                            installedVersion = installedVersionName,
                            checking = settingsState.checkingUpdate,
                            updateCheck = settingsState.updateCheck,
                            progress = settingsState.updateProgress,
                            onCheckOnly = {
                                viewModel.checkAndInstallUpdate(autoDownload = false)
                            },
                            onDownloadAndInstall = {
                                viewModel.checkAndInstallUpdate(autoDownload = true) { apkPath ->
                                    if (onInstallApk != null) {
                                        onInstallApk(apkPath)
                                    } else {
                                        launchApkPackageInstaller(
                                            context = context,
                                            apkPath = apkPath,
                                            onToast = { msg, tone -> viewModel.pushToast(msg, tone) },
                                        )
                                    }
                                }
                            },
                            onInstallDownloadedApk = { apkPath ->
                                if (onInstallApk != null) {
                                    onInstallApk(apkPath)
                                } else {
                                    launchApkPackageInstaller(
                                        context = context,
                                        apkPath = apkPath,
                                        onToast = { msg, tone -> viewModel.pushToast(msg, tone) },
                                    )
                                }
                            },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SettingsSegmentedTabBar(
    activeTab: ExclusiveSettingsTab,
    onSelect: (ExclusiveSettingsTab) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(DapColors.bg)
            .padding(3.dp),
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        ExclusiveSettingsTab.entries.forEach { tab ->
            val selected = tab == activeTab
            Box(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .background(if (selected) DapColors.gold else Color.Transparent)
                    .clickable { onSelect(tab) }
                    .padding(horizontal = 4.dp, vertical = 6.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = tab.label,
                    color = if (selected) DapColors.bg else DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

// ============================================================================
// Tab 1: 音频与硬件
// ============================================================================

@Composable
private fun ActiveAudioChannelsSection(
    hardwareCaps: HardwareAudioCapabilities,
    playbackSlice: SettingsPlaybackSlice,
    activeHalRateHz: Int,
    settings: AppSettings,
    isDedicatedDap: Boolean,
    usbHwVol: UsbHardwareVolumeState,
    onRefreshCaps: () -> Unit,
    onAutoSwitchUsbChange: (Boolean) -> Unit,
    onSetUsbHwVolumeDb: (Float) -> Unit,
    onStepUsbHwVolume: (Int) -> Unit,
    onToggleUsbHwMute: () -> Unit,
    onRequestUsbConnect: () -> Unit,
) {
    val usbActive = hardwareCaps.usbUac2Connected || playbackSlice.usbUac2Active
    val directPcmReady = hardwareCaps.directPcmSupported || playbackSlice.directHardwareActive
    val builtinName = sanitizeDeviceName(
        hardwareCaps.deviceName,
        if (isDedicatedDap) "机身内置双 DAC" else "机身内置音频通道",
    )
    val usbName = sanitizeDeviceName(hardwareCaps.usbDacName, "未接入外置 USB-C 解码器")
    var usbManualExpand by rememberSaveable { mutableStateOf(false) }

    val builtinTitle = when {
        directPcmReady && isDedicatedDap -> "机身内置双 DAC（硬件直通）"
        directPcmReady -> "机身音频通道（硬件直通）"
        else -> "机身内置音频通道（系统混音器）"
    }
    val builtinDetail = when {
        directPcmReady && playbackSlice.directHardwareActive ->
            "硬件直通运行中 · 绕过系统重采样"
        directPcmReady ->
            "支持硬件直通 · 播放时自动绕过系统重采样"
        else ->
            "当前经 Android 系统混音器输出 · 数字增益 0.0 dB"
    }
    val headerRouteStatus = when {
        usbActive -> "UAC2 独占" to BadgeTone.EMERALD
        directPcmReady -> "直通就绪" to BadgeTone.EMERALD
        else -> "系统混音" to BadgeTone.AMBER
    }
    val activeRateLabel = if (activeHalRateHz > 0) formatSampleRateLabel(activeHalRateHz) else "待机自适应"

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "音频与硬件",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    SpecBadgePill(
                        text = headerRouteStatus.first,
                        tone = headerRouteStatus.second,
                        compact = true,
                    )
                    Row(
                        modifier = Modifier
                            .defaultMinSize(minWidth = 64.dp, minHeight = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onRefreshCaps)
                            .padding(horizontal = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = "重新检测",
                            tint = DapColors.gold,
                            modifier = Modifier.size(14.dp),
                        )
                        Text("重新检测", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Built-in DAC Route Row (flat row + micro status dot + clean tnum clock text, zero nested border)
            ChannelRouteRow(
                title = builtinTitle,
                detectedDevice = builtinName,
                detailLine = builtinDetail,
                isActive = !usbActive,
                isFallback = !usbActive && !directPcmReady,
                routedRateText = if (!usbActive) activeRateLabel else null,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // External USB-C UAC2 DAC: clean flat row when disconnected, expands full controls when connected
            if (!usbActive) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clickable { usbManualExpand = !usbManualExpand },
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(DapColors.textMuted.copy(alpha = 0.45f)),
                            )
                            Text(
                                text = "外置 USB-C UAC2 解码器 · 未连接",
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }

                        Box(
                            modifier = Modifier
                                .defaultMinSize(minWidth = 52.dp, minHeight = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = onRequestUsbConnect)
                                .padding(horizontal = 8.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "检测",
                                color = DapColors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }

                    if (usbManualExpand) {
                        HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 48.dp)
                                .clickable { onAutoSwitchUsbChange(!settings.autoSwitchUsbDac) },
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "接入 USB-C 解码器自动独占接管",
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                modifier = Modifier.weight(1f),
                            )
                            Switch(
                                checked = settings.autoSwitchUsbDac,
                                onCheckedChange = onAutoSwitchUsbChange,
                                colors = settingsSwitchColors(DapColors.emerald),
                            )
                        }
                    }
                }
            } else {
                ChannelRouteRow(
                    title = "外置 USB-C UAC2 硬件独占",
                    detectedDevice = usbName,
                    detailLine = run {
                        val vidPid = if (hardwareCaps.usbDacVid > 0) {
                            String.format(
                                Locale.US,
                                "VID:PID %04X:%04X · ",
                                hardwareCaps.usbDacVid,
                                hardwareCaps.usbDacPid,
                            )
                        } else {
                            ""
                        }
                        "${vidPid}UAC2 等时传输独占运行中"
                    },
                    isActive = true,
                    isFallback = false,
                    routedRateText = activeRateLabel,
                )

                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                UsbHardwareVolumeInlineRow(
                    vol = usbHwVol,
                    onSetDb = onSetUsbHwVolumeDb,
                    onStep = onStepUsbHwVolume,
                    onToggleMute = onToggleUsbHwMute,
                )

                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .clickable { onAutoSwitchUsbChange(!settings.autoSwitchUsbDac) },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "接入 USB-C 解码器自动独占接管",
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = "检测到 UAC2 设备时自动旁路系统混音器",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                        )
                    }
                    Switch(
                        checked = settings.autoSwitchUsbDac,
                        onCheckedChange = onAutoSwitchUsbChange,
                        colors = settingsSwitchColors(DapColors.emerald),
                    )
                }

                OutlinedButton(
                    onClick = onRequestUsbConnect,
                    border = BorderStroke(1.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Usb,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "重新检测并请求 USB-C 解码器授权",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                    )
                }
            }
        }
    }
}

@Composable
private fun UsbHardwareVolumeInlineRow(
    vol: UsbHardwareVolumeState,
    onSetDb: (Float) -> Unit,
    onStep: (Int) -> Unit,
    onToggleMute: () -> Unit,
) {
    if (!vol.supported) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "固定 0.0 dB 源码输出（当前设备无硬件音量寄存器）",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 15.sp,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        return
    }

    var sliderDb by remember(vol.currentDb, vol.minDb, vol.maxDb) {
        mutableStateOf(vol.currentDb.coerceIn(vol.minDb, vol.maxDb))
    }
    val rangeLabel = String.format(Locale.US, "%.1f .. %.1f dB", vol.minDb, vol.maxDb)
    val dbLabel = if (vol.muted) "已静音" else String.format(Locale.US, "%.1f dB", sliderDb)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 2.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "外置解码硬件寄存器音量",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                )
                Text(
                    text = "范围 $rangeLabel · PCM/DSD 位流 1.0 零篡改",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
            Spacer(modifier = Modifier.width(8.dp))
            Text(
                text = dbLabel,
                color = if (vol.muted) DapColors.amber else DapColors.gold,
                fontSize = 13.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            IconButton(
                onClick = { onStep(-1) },
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Remove,
                    contentDescription = "硬件音量减小",
                    tint = DapColors.textPrimary,
                    modifier = Modifier.size(18.dp),
                )
            }

            val valueRange = if (vol.maxDb > vol.minDb + 0.01f) vol.minDb..vol.maxDb else -64f..0f
            Slider(
                value = sliderDb.coerceIn(valueRange.start, valueRange.endInclusive),
                onValueChange = { sliderDb = it },
                onValueChangeFinished = { onSetDb(sliderDb) },
                valueRange = valueRange,
                colors = SliderDefaults.colors(
                    thumbColor = DapColors.gold,
                    activeTrackColor = DapColors.gold,
                    inactiveTrackColor = DapColors.border,
                ),
                modifier = Modifier.weight(1f),
            )

            IconButton(
                onClick = { onStep(1) },
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Add,
                    contentDescription = "硬件音量增大",
                    tint = DapColors.textPrimary,
                    modifier = Modifier.size(18.dp),
                )
            }

            if (vol.muteSupported) {
                IconButton(
                    onClick = onToggleMute,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = if (vol.muted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                        contentDescription = if (vol.muted) "取消硬件静音" else "硬件静音",
                        tint = if (vol.muted) DapColors.amber else DapColors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun ChannelRouteRow(
    title: String,
    detectedDevice: String,
    detailLine: String,
    isActive: Boolean,
    isFallback: Boolean,
    routedRateText: String?,
) {
    val activeAccent = when {
        isActive && isFallback -> DapColors.amber
        isActive -> DapColors.emerald
        else -> DapColors.textMuted
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
                modifier = Modifier.weight(1f),
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(activeAccent),
                )
                Text(
                    text = title,
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (routedRateText != null) {
                Spacer(modifier = Modifier.width(8.dp))
                Text(
                    text = routedRateText,
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    maxLines = 1,
                )
            }
        }

        Text(
            text = detectedDevice,
            color = if (isActive) activeAccent else DapColors.textSecondary,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )

        Text(
            text = detailLine,
            color = if (isFallback) DapColors.amber.copy(alpha = 0.90f) else DapColors.textMuted,
            fontSize = 11.sp,
            lineHeight = 15.sp,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        )
    }
}

@Composable
private fun DacHardwareClockMatrixCard(
    hardwareCaps: HardwareAudioCapabilities,
    activeSampleRateHz: Int,
    usbUac2Active: Boolean,
    dopActive: Boolean,
) {
    var expanded by rememberSaveable { mutableStateOf(false) }

    val supportedSet = remember(hardwareCaps.supportedSampleRates) {
        hardwareCaps.supportedSampleRates.toSet()
    }
    val rateRangeSummary = remember(hardwareCaps.supportedSampleRates) {
        val sortedRates = hardwareCaps.supportedSampleRates.filter { it > 0 }.sorted()
        when {
            sortedRates.size >= 2 ->
                "${formatCompactRateShort(sortedRates.first())} – ${formatSampleRateLabel(sortedRates.last())}"
            sortedRates.size == 1 -> formatSampleRateLabel(sortedRates.first())
            else -> "44.1k – 384kHz"
        }
    }
    val bitDepthSummary = remember(hardwareCaps.supportedBitDepths) {
        hardwareCaps.supportedBitDepths
            .sorted()
            .joinToString(" / ") { "${it}bit" }
            .ifBlank { "16bit / 24bit / 32bit" }
    }
    val activeClockLabel = if (activeSampleRateHz > 0) {
        formatSampleRateLabel(activeSampleRateHz)
    } else {
        "待机自适应"
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // Default collapsed expandable summary row (>= 48.dp touch target)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 46.dp)
                    .clickable { expanded = !expanded }
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = "硬件支持采样率 ($rateRangeSummary)",
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    Text(
                        text = "当前输出时钟：$activeClockLabel",
                        color = if (activeSampleRateHz > 0) DapColors.gold else DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                Spacer(modifier = Modifier.width(6.dp))
                Icon(
                    imageVector = if (expanded) {
                        Icons.Rounded.KeyboardArrowUp
                    } else {
                        Icons.Rounded.KeyboardArrowDown
                    },
                    contentDescription = if (expanded) "收起采样率列表" else "展开采样率列表",
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(18.dp),
                )
            }

            if (expanded) {
                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                Column(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "支持位深：$bitDepthSummary",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )

                    // 4-column unbordered tnum clock readout with single micro status dot (zero colored bordered capsules)
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        CLOCK_MATRIX_ROWS.forEachIndexed { rowIdx, rowCells ->
                            if (rowIdx > 0) {
                                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                            }
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 4.dp),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                rowCells.forEach { cell ->
                                    val isSupported = when {
                                        cell.sampleRateHz != null -> supportedSet.contains(cell.sampleRateHz)
                                        cell.dsdKind == "DSD64" -> hardwareCaps.dop64Supported || hardwareCaps.nativeDsdSupported ||
                                            (!hardwareCaps.usbUac2Connected && hardwareCaps.directPcmSupported && supportedSet.contains(176_400))
                                        cell.dsdKind == "DSD128" -> hardwareCaps.dop128Supported || hardwareCaps.nativeDsdSupported ||
                                            (!hardwareCaps.usbUac2Connected && hardwareCaps.directPcmSupported && (supportedSet.contains(176_400) || supportedSet.contains(352_800)))
                                        cell.dsdKind == "DSD256" -> hardwareCaps.dop256Supported || hardwareCaps.nativeDsdSupported ||
                                            (!hardwareCaps.usbUac2Connected && hardwareCaps.directPcmSupported && (supportedSet.contains(176_400) || supportedSet.contains(352_800)))
                                        else -> false
                                    }
                                    val isCurrentlyRouted = activeSampleRateHz > 0 && when {
                                        cell.sampleRateHz != null -> activeSampleRateHz == cell.sampleRateHz
                                        !usbUac2Active -> false
                                        cell.dsdKind == "DSD64" -> (dopActive && activeSampleRateHz in 170_000..195_000) ||
                                            activeSampleRateHz in 2_800_000..3_100_000
                                        cell.dsdKind == "DSD128" -> (dopActive && activeSampleRateHz in 340_000..390_000) ||
                                            activeSampleRateHz in 5_600_000..6_200_000
                                        cell.dsdKind == "DSD256" -> (dopActive && activeSampleRateHz in 700_000..770_000) ||
                                            activeSampleRateHz in 11_200_000..12_350_000
                                        else -> false
                                    }

                                    Row(
                                        modifier = Modifier
                                            .weight(1f)
                                            .padding(vertical = 4.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.Center,
                                    ) {
                                        Box(
                                            modifier = Modifier
                                                .size(5.dp)
                                                .clip(CircleShape)
                                                .background(
                                                    when {
                                                        isCurrentlyRouted -> DapColors.gold
                                                        isSupported -> DapColors.emerald
                                                        else -> DapColors.textMuted.copy(alpha = 0.30f)
                                                    },
                                                ),
                                        )
                                        Spacer(modifier = Modifier.width(5.dp))
                                        Text(
                                            text = cell.label,
                                            color = when {
                                                isCurrentlyRouted -> DapColors.gold
                                                isSupported -> DapColors.textSecondary
                                                else -> DapColors.textMuted
                                            },
                                            fontSize = 11.sp,
                                            fontWeight = if (isCurrentlyRouted) FontWeight.Bold else FontWeight.Medium,
                                            fontFamily = FontFamily.Monospace,
                                            maxLines = 1,
                                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun DsdOutputSelectorCard(
    settings: AppSettings,
    usbUac2Connected: Boolean,
    nativeDsdSupported: Boolean,
    directPcmReady: Boolean,
    isDedicatedDap: Boolean,
    builtinDeviceName: String,
    onModeSelect: (String) -> Unit,
    onFallbackRateSelect: (Int) -> Unit,
) {
    val activeMode = settings.dsdOutputMode.lowercase(Locale.US)
    val isDopPreset = activeMode == "dop" || (activeMode != "native" && activeMode != "pcm")
    val isPcmPreset = activeMode == "pcm"
    val isNativePreset = activeMode == "native"

    val builtinBadgeText = when {
        directPcmReady && isDedicatedDap -> "内置 DAC 直解"
        directPcmReady -> "32-bit FIR 直通"
        else -> "32-bit FIR"
    }
    val builtinDescLine = when {
        directPcmReady && isDedicatedDap ->
            "机身内置双 DAC 当前使用 32-bit 线性相位 FIR 整倍直解"
        directPcmReady ->
            "$builtinDeviceName 当前使用 32-bit 线性相位 FIR 硬件直通"
        else ->
            "当前输出（$builtinDeviceName）经 32-bit 线性相位 FIR 解码输出"
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "DSD 输出协议",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                SpecBadgePill(
                    text = when {
                        !usbUac2Connected -> builtinBadgeText
                        isNativePreset -> "Native DSD"
                        isPcmPreset -> "线性相位 PCM"
                        else -> "DoP v1.1"
                    },
                    tone = if (!usbUac2Connected || isPcmPreset) BadgeTone.CYAN else BadgeTone.GOLD,
                    compact = true,
                )
            }

            if (!usbUac2Connected) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(DapColors.cyan),
                    )
                    Text(
                        text = builtinDescLine,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        lineHeight = 15.sp,
                    )
                }

                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                // Primary active control on Built-in DAC: Linear-Phase 32-bit FIR sample rate
                DsdFirSampleRateSelector(
                    label = "线性相位 32-bit 直解采样率",
                    selectedRate = settings.dsdTargetSampleRate,
                    emphasized = true,
                    onSelect = onFallbackRateSelect,
                )

                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                // Standby USB-C UAC2 preset row
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        text = "外接 USB-C UAC2 解码器输出预设（接入后生效）",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        DsdModeOptionButton(
                            title = "DoP v1.1",
                            subtitle = "UAC2 位流",
                            selected = isDopPreset,
                            standby = true,
                            onClick = { onModeSelect("dop") },
                            modifier = Modifier.weight(1f),
                        )
                        DsdModeOptionButton(
                            title = "线性相位 PCM",
                            subtitle = "32-bit FIR",
                            selected = isPcmPreset,
                            standby = true,
                            onClick = { onModeSelect("pcm") },
                            modifier = Modifier.weight(1f),
                        )
                        DsdModeOptionButton(
                            title = "Native DSD",
                            subtitle = "UAC2 原生",
                            selected = isNativePreset,
                            standby = true,
                            onClick = { onModeSelect("native") },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            } else {
                // External USB-C UAC2 connected
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        text = "外接 USB-C UAC2 实时输出协议",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        DsdModeOptionButton(
                            title = "DoP v1.1",
                            subtitle = "UAC2 位流",
                            selected = isDopPreset,
                            standby = false,
                            onClick = { onModeSelect("dop") },
                            modifier = Modifier.weight(1f),
                        )
                        DsdModeOptionButton(
                            title = "线性相位 PCM",
                            subtitle = "32-bit FIR",
                            selected = isPcmPreset,
                            standby = false,
                            onClick = { onModeSelect("pcm") },
                            modifier = Modifier.weight(1f),
                        )
                        DsdModeOptionButton(
                            title = "Native DSD",
                            subtitle = "UAC2 原生",
                            selected = isNativePreset,
                            standby = false,
                            onClick = { onModeSelect("native") },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                if (isNativePreset) {
                    Text(
                        text = if (nativeDsdSupported) {
                            "外置 UAC2 解码器支持 Native DSD，将以原生 1-bit 位流直传。"
                        } else {
                            "当前 UAC2 解码器未声明原生 DSD，将自动封装为 DoP v1.1 位流。"
                        },
                        color = if (nativeDsdSupported) DapColors.emerald else DapColors.textMuted,
                        fontSize = 11.sp,
                        lineHeight = 15.sp,
                    )
                }

                HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                DsdFirSampleRateSelector(
                    label = if (isPcmPreset) "线性相位 32-bit 直解采样率" else "PCM FIR 回退基准采样率",
                    selectedRate = settings.dsdTargetSampleRate,
                    emphasized = isPcmPreset,
                    onSelect = onFallbackRateSelect,
                )
            }
        }
    }
}

@Composable
private fun DsdFirSampleRateSelector(
    label: String,
    selectedRate: Int,
    emphasized: Boolean,
    onSelect: (Int) -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            text = label,
            color = if (emphasized) DapColors.textPrimary else DapColors.textSecondary,
            fontSize = 12.sp,
            fontWeight = if (emphasized) FontWeight.SemiBold else FontWeight.Medium,
        )
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            DSD_FIR_RATE_TIERS.forEach { (rate, tierLabel) ->
                val selected = if (rate == 0) selectedRate <= 0 else selectedRate == rate
                val containerColor = when {
                    selected && emphasized -> DapColors.gold
                    selected -> DapColors.cyanMuted
                    else -> DapColors.elevated
                }
                val borderColor = when {
                    selected && emphasized -> DapColors.gold
                    selected -> DapColors.cyan.copy(alpha = 0.50f)
                    else -> DapColors.border
                }
                val textColor = when {
                    selected && emphasized -> DapColors.bg
                    selected -> DapColors.cyan
                    else -> DapColors.textSecondary
                }
                Surface(
                    shape = RoundedCornerShape(7.dp),
                    color = containerColor,
                    border = BorderStroke(1.dp, borderColor),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable { onSelect(rate) },
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 4.dp, vertical = 8.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = tierLabel,
                            color = textColor,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            fontFamily = if (rate == 0) FontFamily.Default else FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            maxLines = 1,
                        )
                    }
                }
            }
        }
        if (selectedRate <= 0) {
            Text(
                text = "自适应：DSD64→176.4kHz，DSD128+→352.8k/384kHz 整倍直解。",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 15.sp,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

@Composable
private fun DsdModeOptionButton(
    title: String,
    subtitle: String,
    selected: Boolean,
    standby: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val containerColor = when {
        selected && !standby -> DapColors.goldMuted
        selected && standby -> DapColors.cyanMuted.copy(alpha = 0.45f)
        standby -> DapColors.bg
        else -> DapColors.elevated
    }
    val borderColor = when {
        selected && !standby -> DapColors.gold
        selected && standby -> DapColors.cyan.copy(alpha = 0.42f)
        else -> DapColors.borderSubtle
    }
    val titleColor = when {
        selected && !standby -> DapColors.gold
        selected && standby -> DapColors.cyan
        standby -> DapColors.textSecondary
        else -> DapColors.textPrimary
    }

    Surface(
        modifier = modifier
            .heightIn(min = 46.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(8.dp),
        color = containerColor,
        border = BorderStroke(
            width = 1.dp,
            color = borderColor,
        ),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                text = title,
                color = titleColor,
                fontSize = 11.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = subtitle,
                color = DapColors.textMuted,
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun PureAudioOutputCard(
    antiPopEnabled: Boolean,
    channelGuardEnabled: Boolean,
    dacLockDelayMs: Int,
    usbHwVolumeGuardEnabled: Boolean,
    usbHwVolumeSafeCeilingDb: Float,
    onAntiPopToggle: (Boolean) -> Unit,
    onChannelGuardToggle: (Boolean) -> Unit,
    onDacLockDelaySelect: (Int) -> Unit,
    onUsbHwVolumeGuardToggle: (Boolean) -> Unit,
    onUsbHwVolumeSafeCeilingSelect: (Float) -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Clean card header with single right status tag (zero nested bordered box)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "数字增益与静音保护",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(modifier = Modifier.width(6.dp))
                SpecBadgePill(text = "0.0 dB 直出", tone = BadgeTone.EMERALD, compact = true)
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Switch: Cross-sample-rate 45ms anti-pop silence drain
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clickable { onAntiPopToggle(!antiPopEnabled) },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "跨采样率 45ms 抗爆音静音排空",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    Text(
                        text = "切频前排空 45ms 数字零帧，消除继电器爆音",
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Switch(
                    checked = antiPopEnabled,
                    onCheckedChange = onAntiPopToggle,
                    colors = settingsSwitchColors(DapColors.emerald),
                )
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Switch: Multichannel lossless front L/R channel guard (0.0 dB bit-exact)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clickable { onChannelGuardToggle(!channelGuardEnabled) },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "多声道无损保护（前置 L/R 直出）",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        lineHeight = 16.sp,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    Text(
                        text = "多声道音源直取前置左右声道，不混缩衰减",
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Switch(
                    checked = channelGuardEnabled,
                    onCheckedChange = onChannelGuardToggle,
                    colors = settingsSwitchColors(DapColors.emerald),
                )
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Tier selector: DAC crystal/relay lock pre-delay (`dacLockDelayMs`)
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "DAC 时钟锁相静音预热",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        text = "${dacLockDelayMs} ms",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    DAC_LOCK_DELAY_TIERS.forEach { (delayMs, label) ->
                        val selected = dacLockDelayMs == delayMs
                        Surface(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable { onDacLockDelaySelect(delayMs) },
                            shape = RoundedCornerShape(7.dp),
                            color = if (selected) DapColors.gold else DapColors.elevated,
                            border = BorderStroke(
                                1.dp,
                                if (selected) DapColors.gold else DapColors.borderSubtle,
                            ),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 4.dp, vertical = 8.dp),
                            ) {
                                Text(
                                    text = label,
                                    color = if (selected) DapColors.bg else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                    fontFamily = FontFamily.Monospace,
                                    maxLines = 1,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // High-sensitivity IEM hearing protection guard on first USB DAC attach
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clickable { onUsbHwVolumeGuardToggle(!usbHwVolumeGuardEnabled) },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "外置解码首次接入音量保护",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        text = "首次接入满幅输出的小尾巴时自动钳位硬件寄存器至安全分贝",
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Switch(
                    checked = usbHwVolumeGuardEnabled,
                    onCheckedChange = onUsbHwVolumeGuardToggle,
                    colors = settingsSwitchColors(DapColors.emerald),
                )
            }

            if (usbHwVolumeGuardEnabled) {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "首次接入安全衰减上限",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = String.format(Locale.US, "%.0f dB", usbHwVolumeSafeCeilingDb),
                            color = DapColors.gold,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        USB_HW_VOLUME_CEILING_TIERS.forEach { (ceilingDb, tierLabel) ->
                            val selected = kotlin.math.abs(usbHwVolumeSafeCeilingDb - ceilingDb) < 0.5f
                            Surface(
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable { onUsbHwVolumeSafeCeilingSelect(ceilingDb) },
                                shape = RoundedCornerShape(7.dp),
                                color = if (selected) DapColors.gold else DapColors.elevated,
                                border = BorderStroke(
                                    1.dp,
                                    if (selected) DapColors.gold else DapColors.borderSubtle,
                                ),
                            ) {
                                Box(
                                    contentAlignment = Alignment.Center,
                                    modifier = Modifier.padding(horizontal = 4.dp, vertical = 8.dp),
                                ) {
                                    Text(
                                        text = tierLabel,
                                        color = if (selected) DapColors.bg else DapColors.textSecondary,
                                        fontSize = 11.sp,
                                        fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                        fontFamily = FontFamily.Monospace,
                                        maxLines = 1,
                                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun RamPreloadCapCard(
    currentMb: Int,
    onSelectTier: (Int) -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "内存预载上限",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "$currentMb MB",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                RAM_PRELOAD_TIERS.forEach { (tierMb, label) ->
                    val selected = currentMb == tierMb
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable { onSelectTier(tierMb) },
                        shape = RoundedCornerShape(7.dp),
                        color = if (selected) DapColors.gold else DapColors.elevated,
                        border = BorderStroke(
                            1.dp,
                            if (selected) DapColors.gold else DapColors.borderSubtle,
                        ),
                    ) {
                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier.padding(horizontal = 4.dp, vertical = 8.dp),
                        ) {
                            Text(
                                text = label,
                                color = if (selected) DapColors.bg else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                fontFamily = FontFamily.Monospace,
                                maxLines = 1,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                    }
                }
            }

            Text(
                text = "推荐 64 MB · 减少存储卡读取波动，系统内存紧张时自动缩减至 16 MB。",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                lineHeight = 15.sp,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

// ============================================================================
// Tab 2: 交互外观 & 下载归档与封面策略
// ============================================================================

@Composable
private fun DownloadArchiveCoverStrategyCard(
    settings: AppSettings,
    effectiveDefaultDir: String,
    onOpenStorageManager: () -> Unit,
    onSelectFolderTemplate: (String) -> Unit,
    onMaxConcurrentDownloadsChange: (Int) -> Unit,
    onAutoDeleteArchivesChange: (Boolean) -> Unit,
    onAutoCleanCloudTempChange: (Boolean) -> Unit,
    onAutoFetchOnlineCoversChange: (Boolean) -> Unit,
    onFetchMissingCoversNow: () -> Unit,
) {
    val activeIsRemovable = remember(effectiveDefaultDir) {
        !effectiveDefaultDir.startsWith("/storage/emulated/0", ignoreCase = true) &&
            !effectiveDefaultDir.startsWith("/sdcard", ignoreCase = true) &&
            effectiveDefaultDir.startsWith("/storage/", ignoreCase = true)
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "下载归档与封面策略",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )

                SpecBadgePill(
                    text = if (activeIsRemovable) "TF 卡落盘" else "内置存储落盘",
                    tone = if (activeIsRemovable) BadgeTone.EMERALD else BadgeTone.NEUTRAL,
                    compact = true,
                )
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Canonical 1-line link to DualStorageScreen (flattened without nested bordered box)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onOpenStorageManager)
                    .padding(vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = if (activeIsRemovable) Icons.Rounded.SdCard else Icons.Rounded.Folder,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = effectiveDefaultDir,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Text(
                    text = "在存储中更改",
                    color = DapColors.gold,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // folderTemplate selector (`{artist} - {album} [{format}]` / `{artist}/{album}`)
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    text = "专辑归档目录命名模板",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                )

                FOLDER_TEMPLATE_PRESETS.forEachIndexed { idx, (template, title) ->
                    if (idx > 0) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                    val selected = settings.folderTemplate.trim() == template
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (selected) DapColors.goldMuted else Color.Transparent)
                            .clickable { onSelectFolderTemplate(template) }
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = title,
                                color = if (selected) DapColors.gold else DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = template,
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                            )
                        }
                        if (selected) {
                            Icon(
                                imageVector = Icons.Rounded.Check,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // maxConcurrentDownloads selector (1 任务 (稳速) | 2 任务 (并发))
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                val activeConcurrency = settings.maxConcurrentDownloads.coerceIn(1, 2)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "并发下载任务数",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        text = if (activeConcurrency == 2) "2 并发" else "1 任务",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    CONCURRENT_DOWNLOAD_TIERS.forEach { (count, label) ->
                        val selected = activeConcurrency == count
                        Surface(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .clickable { onMaxConcurrentDownloadsChange(count) },
                            shape = RoundedCornerShape(8.dp),
                            color = if (selected) DapColors.gold else DapColors.elevated,
                            border = BorderStroke(
                                1.dp,
                                if (selected) DapColors.gold else DapColors.borderSubtle,
                            ),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 8.dp),
                            ) {
                                Text(
                                    text = label,
                                    color = if (selected) DapColors.bg else DapColors.textSecondary,
                                    fontSize = 12.sp,
                                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }
                    }
                }

                Text(
                    text = "TF 卡持续高速写入时推荐 1 任务稳速，减少随机写波动。",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                )
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Pipeline cleanup & cover switches
            PreferenceToggleRow(
                icon = Icons.Rounded.Folder,
                title = "解压入库后自动删除本地压缩包",
                subtitle = "完整解压并校验入库后移除原 .zip/.7z/.rar 包，节省 TF 卡容量",
                checked = settings.autoDeleteArchives,
                onCheckedChange = onAutoDeleteArchivesChange,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.Cloud,
                title = "下载完成后自动清理网盘中转文件",
                subtitle = "自动清除百度网盘 /HiResDesk_tmp 临时转存目录，防止占满云盘配额",
                checked = settings.autoCleanCloudTemp,
                onCheckedChange = onAutoCleanCloudTempChange,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.Album,
                title = "入库后自动匹配高分辨率在线封面",
                subtitle = "本地目录缺少 cover.jpg 且音频未内嵌封面时，自动检索并落盘高清封面",
                checked = settings.autoFetchOnlineCovers,
                onCheckedChange = onAutoFetchOnlineCoversChange,
            )

            OutlinedButton(
                onClick = onFetchMissingCoversNow,
                border = BorderStroke(1.dp, DapColors.gold.copy(alpha = 0.45f)),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Refresh,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "立即补全缺失封面",
                    color = DapColors.gold,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}

@Composable
private fun AppearanceInteractionSection(
    uiPrefs: UiPrefs,
    closeToBackground: Boolean,
    onPureBlackToggle: (Boolean) -> Unit,
    onBottomThumbToggle: (Boolean) -> Unit,
    onSplitDeckToggle: (Boolean) -> Unit,
    onQuickNowPlayingDeleteToggle: (Boolean) -> Unit,
    onPeakMeterToggle: (Boolean) -> Unit,
    onHardwareKeysToggle: (Boolean) -> Unit,
    onZeroImageToggle: (Boolean) -> Unit,
    onCloseToBackgroundToggle: (Boolean) -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = "单手交互与显示设置",
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(bottom = 6.dp),
            )

            PreferenceToggleRow(
                icon = Icons.Rounded.DarkMode,
                title = "纯黑盲操省电模式",
                subtitle = "纯黑背景极简大按键，适合暗光与口袋盲操",
                checked = uiPrefs.pureBlackMode,
                onCheckedChange = onPureBlackToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.TouchApp,
                title = "单手底弧搜索栏",
                subtitle = "将曲库与在线精选搜索框及格式筛选栏停靠至底部拇指热区",
                checked = uiPrefs.bottomThumbMode,
                onCheckedChange = onBottomThumbToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.ViewAgenda,
                title = "上下分屏同显",
                subtitle = "在曲库内同时展示上方播控与下方专辑曲目列表，免跳转直接切歌",
                checked = uiPrefs.splitDeckMode,
                onCheckedChange = onSplitDeckToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.DeleteOutline,
                title = "播放页单手快删模式",
                subtitle = "单曲本地文件点按删除键两次直接删盘并切下一曲（整轨 CUE/ISO 始终保留弹窗确认）",
                checked = uiPrefs.quickNowPlayingDelete,
                onCheckedChange = onQuickNowPlayingDeleteToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.BarChart,
                title = "数字峰值电平细线",
                subtitle = "播放页展示左右声道数字峰值 dBFS 细线，纯只读旁路不干预音频位流",
                checked = uiPrefs.peakMeterEnabled,
                onCheckedChange = onPeakMeterToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.SkipNext,
                title = "熄屏硬件侧键切歌",
                subtitle = "锁屏与熄屏期间响应机身侧边实体按键及线控播放/暂停、上一曲、下一曲",
                checked = uiPrefs.hardwareMediaKeysEnabled,
                onCheckedChange = onHardwareKeysToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.BarChart,
                title = "极速无图曲目列表",
                subtitle = "海量曲目列表跳过缩略图解码，释放图形内存保持流畅滚动",
                checked = uiPrefs.zeroImageTrackMode,
                onCheckedChange = onZeroImageToggle,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            PreferenceToggleRow(
                icon = Icons.Rounded.Layers,
                title = "空闲按返回键驻留后台",
                subtitle = "未播放时在顶层页面按返回键退回后台运行，保留当前曲库状态",
                checked = closeToBackground,
                onCheckedChange = onCloseToBackgroundToggle,
            )
        }
    }
}

@Composable
private fun PreferenceToggleRow(
    icon: ImageVector,
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable { onCheckedChange(!checked) }
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(
            modifier = Modifier
                .size(32.dp)
                .clip(RoundedCornerShape(7.dp))
                .background(if (checked) DapColors.goldMuted else DapColors.elevated),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (checked) DapColors.gold else DapColors.textSecondary,
                modifier = Modifier.size(16.dp),
            )
        }

        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = DapColors.textPrimary,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                lineHeight = 17.sp,
            )
            Text(
                text = subtitle,
                color = DapColors.textMuted,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )
        }

        Switch(
            checked = checked,
            onCheckedChange = onCheckedChange,
            colors = settingsSwitchColors(DapColors.gold),
        )
    }
}

// ============================================================================
// Tab 3: 账号凭证
// ============================================================================

@Composable
private fun SiteAccountCard(
    siteAuth: SiteAuthStatus,
    onDirectLogin: (phone: String, password: String) -> Unit,
    onWebViewLogin: () -> Unit,
    onLogout: () -> Unit,
) {
    // Sleek 1-row emerald logged-in summary card when authenticated (hides empty phone/password fields)
    if (siteAuth.loggedIn) {
        val phoneDisplay = siteAuth.phoneMasked?.takeIf { it.isNotBlank() }
        val summaryText = if (phoneDisplay != null) {
            "已登录官网账号 $phoneDisplay"
        } else {
            "已登录官网账号"
        }

        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.emeraldMuted,
            border = BorderStroke(1.dp, DapColors.emerald.copy(alpha = 0.45f)),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.CheckCircle,
                        contentDescription = null,
                        tint = DapColors.emerald,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = summaryText,
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }

                Spacer(modifier = Modifier.width(6.dp))

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .defaultMinSize(minWidth = 56.dp, minHeight = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onWebViewLogin),
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Text(
                                text = "重新同步",
                                color = DapColors.textPrimary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                            )
                        }
                    }

                    Box(
                        modifier = Modifier
                            .defaultMinSize(minWidth = 48.dp, minHeight = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onLogout),
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = DapColors.dangerMuted,
                            border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.45f)),
                        ) {
                            Text(
                                text = "退出",
                                color = DapColors.danger,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                            )
                        }
                    }
                }
            }
        }
        return
    }

    var phone by rememberSaveable { mutableStateOf("") }
    var password by rememberSaveable { mutableStateOf("") }
    var showPassword by rememberSaveable { mutableStateOf(false) }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Person,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = "官网账号",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }

                SpecBadgePill(
                    text = "未登录",
                    tone = BadgeTone.NEUTRAL,
                    compact = true,
                )
            }

            OutlinedTextField(
                value = phone,
                onValueChange = { phone = it },
                singleLine = true,
                label = { Text("手机号 / 账号", fontSize = 11.sp) },
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Phone),
                textStyle = TextStyle(
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontFeatureSettings = TABULAR_NUMS_FEATURE,
                ),
                colors = settingsTextFieldColors(),
                modifier = Modifier.fillMaxWidth(),
            )

            OutlinedTextField(
                value = password,
                onValueChange = { password = it },
                singleLine = true,
                label = { Text("密码", fontSize = 11.sp) },
                visualTransformation = if (showPassword) VisualTransformation.None else PasswordVisualTransformation(),
                trailingIcon = {
                    IconButton(onClick = { showPassword = !showPassword }) {
                        Icon(
                            imageVector = if (showPassword) Icons.Rounded.VisibilityOff else Icons.Rounded.Visibility,
                            contentDescription = "切换密码可见",
                            tint = DapColors.textMuted,
                            modifier = Modifier.size(17.dp),
                        )
                    }
                },
                textStyle = TextStyle(color = DapColors.textPrimary, fontSize = 13.sp),
                colors = settingsTextFieldColors(),
                modifier = Modifier.fillMaxWidth(),
            )

            Button(
                onClick = {
                    if (phone.isNotBlank() && password.isNotBlank()) {
                        onDirectLogin(phone.trim(), password)
                        password = ""
                    }
                },
                enabled = phone.isNotBlank() && password.isNotBlank(),
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.bg,
                    disabledContainerColor = DapColors.elevated,
                    disabledContentColor = DapColors.textMuted,
                ),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Person,
                    contentDescription = null,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "账号密码登录",
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }

            OutlinedButton(
                onClick = onWebViewLogin,
                border = BorderStroke(1.dp, DapColors.border),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Language,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text("网页登录（支持验证码）", color = DapColors.textPrimary, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun BaiduSvipAccountCard(
    config: BaiduConfig,
    auth: BaiduAuthStatus,
    onSaveConfig: (appKey: String, secretKey: String?, appDirName: String) -> Unit,
    onStartOauth: (appKey: String) -> Unit,
    onCompleteOauthCode: (code: String) -> Unit,
    onOpenWebViewBduss: () -> Unit,
    onImportCookies: (cookieOrBduss: String) -> Unit,
    onEmptyClipboard: () -> Unit,
    onDisconnect: () -> Unit,
) {
    val context = LocalContext.current
    var pasteExpanded by rememberSaveable { mutableStateOf(false) }
    var pastedInput by rememberSaveable { mutableStateOf("") }
    var advancedExpanded by rememberSaveable { mutableStateOf(false) }
    var appKey by rememberSaveable(config.appKey) { mutableStateOf(config.appKey) }
    var secretKey by rememberSaveable { mutableStateOf("") }
    var appDirName by rememberSaveable(config.appDirName) {
        mutableStateOf(config.appDirName.ifBlank { "HiResDesk" })
    }
    var showSecret by rememberSaveable { mutableStateOf(false) }
    var oauthCode by rememberSaveable { mutableStateOf("") }

    val vipBadge = when {
        auth.vipType >= 2 -> "SVIP" to BadgeTone.GOLD
        auth.vipType == 1 -> "VIP" to BadgeTone.AMBER
        auth.oauthConnected || auth.webSessionReady -> "已连接" to BadgeTone.EMERALD
        else -> "未授权" to BadgeTone.NEUTRAL
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            // a) Header + Status Badges
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Cloud,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Column {
                        Text(
                            text = "百度网盘 SVIP",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        if (!auth.userName.isNullOrBlank()) {
                            Text(
                                text = auth.userName,
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                            )
                        }
                    }
                }

                SpecBadgePill(text = vipBadge.first, tone = vipBadge.second, compact = true)
            }

            // Cloud quota readout when connected
            if (auth.totalBytes > 0L) {
                val quotaRatio = (auth.usedBytes.toDouble() / auth.totalBytes.toDouble()).toFloat().coerceIn(0f, 1f)
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text("网盘容量", color = DapColors.textMuted, fontSize = 11.sp)
                        Text(
                            text = "${formatBytesSize(auth.usedBytes)} / ${formatBytesSize(auth.totalBytes)}",
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularClock,
                        )
                    }
                    LinearProgressIndicator(
                        progress = { quotaRatio },
                        color = DapColors.gold,
                        trackColor = DapColors.bg,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(4.dp)
                            .clip(RoundedCornerShape(2.dp)),
                    )
                }
            }

            // b) Primary Gold CTA Button (44.dp+ height, full width) right at the top
            Button(
                onClick = onOpenWebViewBduss,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.bg,
                ),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Language,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = if (auth.webSessionReady) {
                        "重新登录 / 切换百度网盘账号"
                    } else {
                        "网页登录百度网盘（密码 / 短信 / 扫码）"
                    },
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            Text(
                text = "登录后自动同步网盘会话，支持高速下载与在线试听",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // c) Quick Manual BDUSS / Cookie Paste Toggle (flattened clean row)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clickable { pasteExpanded = !pasteExpanded }
                    .padding(vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.ContentPaste,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "手动粘贴 BDUSS / Cookie 凭证",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Icon(
                    imageVector = if (pasteExpanded) {
                        Icons.Rounded.KeyboardArrowUp
                    } else {
                        Icons.Rounded.KeyboardArrowDown
                    },
                    contentDescription = null,
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(17.dp),
                )
            }

            if (pasteExpanded) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(DapColors.bg)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = pastedInput,
                        onValueChange = { pastedInput = it },
                        minLines = 2,
                        maxLines = 4,
                        placeholder = {
                            Text(
                                text = "支持粘贴 BDUSS 或完整 Cookie 字符串",
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                            )
                        },
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            fontFeatureSettings = TABULAR_NUMS_FEATURE,
                        ),
                        colors = settingsTextFieldColors(),
                        modifier = Modifier.fillMaxWidth(),
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedButton(
                            onClick = {
                                val clipText = readClipboardText(context)
                                if (clipText.isNotBlank()) {
                                    pastedInput = normalizeBaiduCookieOrBduss(clipText)
                                } else {
                                    onEmptyClipboard()
                                }
                            },
                            border = BorderStroke(1.dp, DapColors.border),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                            modifier = Modifier.heightIn(min = 44.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.ContentPaste,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(14.dp),
                            )
                            Spacer(modifier = Modifier.width(4.dp))
                            Text(
                                text = "读取剪贴板",
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                maxLines = 1,
                            )
                        }

                        Button(
                            onClick = {
                                val normalized = normalizeBaiduCookieOrBduss(pastedInput)
                                if (normalized.isNotEmpty()) {
                                    onImportCookies(normalized)
                                    pastedInput = ""
                                }
                            },
                            enabled = pastedInput.isNotBlank(),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = DapColors.gold,
                                contentColor = DapColors.bg,
                                disabledContainerColor = DapColors.elevated,
                                disabledContentColor = DapColors.textMuted,
                            ),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                        ) {
                            Text(
                                text = "验证并保存",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // d) Collapsed Advanced Accordion (flattened clean row)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clickable { advancedExpanded = !advancedExpanded }
                    .padding(vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Settings,
                        contentDescription = null,
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "高级选项：云端目录与开放平台密钥（选填）",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Icon(
                    imageVector = if (advancedExpanded) {
                        Icons.Rounded.KeyboardArrowUp
                    } else {
                        Icons.Rounded.KeyboardArrowDown
                    },
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(17.dp),
                )
            }

            if (advancedExpanded) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(DapColors.bg)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = appDirName,
                        onValueChange = { appDirName = it },
                        singleLine = true,
                        label = { Text("应用目录 AppDir (/apps/<目录>)", fontSize = 11.sp) },
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                        ),
                        colors = settingsTextFieldColors(),
                        modifier = Modifier.fillMaxWidth(),
                    )

                    OutlinedTextField(
                        value = appKey,
                        onValueChange = { appKey = it },
                        singleLine = true,
                        label = { Text("AppKey（选填）", fontSize = 11.sp) },
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                        ),
                        colors = settingsTextFieldColors(),
                        modifier = Modifier.fillMaxWidth(),
                    )

                    OutlinedTextField(
                        value = secretKey,
                        onValueChange = { secretKey = it },
                        singleLine = true,
                        label = {
                            Text(
                                text = if (config.hasSecretKey) {
                                    "SecretKey（已保存，留空保持）"
                                } else {
                                    "SecretKey（选填）"
                                },
                                fontSize = 11.sp,
                            )
                        },
                        visualTransformation = if (showSecret) {
                            VisualTransformation.None
                        } else {
                            PasswordVisualTransformation()
                        },
                        trailingIcon = {
                            IconButton(onClick = { showSecret = !showSecret }) {
                                Icon(
                                    imageVector = if (showSecret) {
                                        Icons.Rounded.VisibilityOff
                                    } else {
                                        Icons.Rounded.Visibility
                                    },
                                    contentDescription = "切换密钥可见",
                                    tint = DapColors.textMuted,
                                    modifier = Modifier.size(17.dp),
                                )
                            }
                        },
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                        ),
                        colors = settingsTextFieldColors(),
                        modifier = Modifier.fillMaxWidth(),
                    )

                    Button(
                        onClick = {
                            onSaveConfig(
                                appKey.trim(),
                                secretKey.trim().takeIf { it.isNotEmpty() },
                                appDirName.trim().ifEmpty { "HiResDesk" },
                            )
                            secretKey = ""
                        },
                        enabled = appDirName.isNotBlank() || appKey.isNotBlank(),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.bg,
                            disabledContainerColor = DapColors.elevated,
                            disabledContentColor = DapColors.textMuted,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.VpnKey,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = "保存云端目录与密钥配置",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }

                    HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

                    OutlinedTextField(
                        value = oauthCode,
                        onValueChange = { oauthCode = it },
                        singleLine = true,
                        label = { Text("OAuth 授权码 (code)", fontSize = 11.sp) },
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                        ),
                        colors = settingsTextFieldColors(),
                        modifier = Modifier.fillMaxWidth(),
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedButton(
                            onClick = { onStartOauth(appKey.trim()) },
                            border = BorderStroke(1.dp, DapColors.border),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 6.dp),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                        ) {
                            Text(
                                text = "获取 OAuth 授权码",
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }

                        Button(
                            onClick = {
                                val code = oauthCode.trim()
                                if (code.isNotEmpty()) {
                                    onCompleteOauthCode(code)
                                    oauthCode = ""
                                }
                            },
                            enabled = oauthCode.isNotBlank(),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = DapColors.gold,
                                contentColor = DapColors.bg,
                                disabledContainerColor = DapColors.elevated,
                                disabledContentColor = DapColors.textMuted,
                            ),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 6.dp),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                        ) {
                            Text(
                                text = "绑定授权码",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }

            // e) Keep disconnect danger button at the bottom
            if (auth.webSessionReady || auth.oauthConnected || auth.configured) {
                OutlinedButton(
                    onClick = onDisconnect,
                    border = BorderStroke(1.dp, DapColors.danger.copy(alpha = 0.45f)),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.LinkOff,
                        contentDescription = null,
                        tint = DapColors.danger,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text("断开百度网盘授权", color = DapColors.danger, fontSize = 12.sp)
                }
            }
        }
    }
}

// ============================================================================
// Tab 4: 备份更新
// ============================================================================

@Composable
private fun BackupBundleCard(
    lastExportedPath: String?,
    safExporting: Boolean,
    onSafExportClick: () -> Unit,
    onDirectExportClick: () -> Unit,
    onImportClick: () -> Unit,
    onExportJournalClick: () -> Unit,
    onImportJournalClick: () -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Backup,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = ".hiresbackup 曲库与歌单备份",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
                SpecBadgePill(text = "桌面互通", tone = BadgeTone.CYAN, compact = true)
            }

            Text(
                text = "与桌面端备份格式互通，包含曲库索引、收藏与本地歌单（不包含登录凭证）。",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(
                    onClick = onSafExportClick,
                    enabled = !safExporting,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.bg,
                        disabledContainerColor = DapColors.elevated,
                        disabledContentColor = DapColors.textMuted,
                    ),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Upload,
                        contentDescription = null,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text(
                        text = if (safExporting) "导出中..." else "SAF 选择器导出",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }

                OutlinedButton(
                    onClick = onDirectExportClick,
                    border = BorderStroke(1.dp, DapColors.gold.copy(alpha = 0.45f)),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SdCard,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text(
                        text = "直存 TF/音乐目录",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            OutlinedButton(
                onClick = onImportClick,
                border = BorderStroke(1.dp, DapColors.border),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Restore,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "导入并恢复 .hiresbackup 备份包",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                )
            }

            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

            Text(
                text = "跨端聆听典藏快照 (.hiressnap.json · 合并收藏 / 歌单 / 播放统计 / 歌词偏移)",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    onClick = onExportJournalClick,
                    border = BorderStroke(1.dp, DapColors.gold.copy(alpha = 0.45f)),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 42.dp),
                ) {
                    Text(
                        text = "导出典藏快照",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                }

                OutlinedButton(
                    onClick = onImportJournalClick,
                    border = BorderStroke(1.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 42.dp),
                ) {
                    Text(
                        text = "合并典藏快照",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                }
            }

            if (!lastExportedPath.isNullOrBlank()) {
                Text(
                    text = "最近导出路径：$lastExportedPath",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun GitHubApkUpdaterCard(
    installedVersion: String,
    checking: Boolean,
    updateCheck: AppUpdateCheckResult?,
    progress: AppUpdateProgressEvent,
    onCheckOnly: () -> Unit,
    onDownloadAndInstall: () -> Unit,
    onInstallDownloadedApk: (String) -> Unit,
) {
    val currentVerTag = formatSemVerTag(
        updateCheck?.currentVersion?.takeIf { it.isNotBlank() } ?: installedVersion,
    )
    val latestVerTag = updateCheck?.latestVersion?.takeIf { it.isNotBlank() }?.let {
        formatSemVerTag(it)
    }
    val stage = progress.stage.lowercase(Locale.US)
    val isDownloading = stage == "downloading" || stage == "verifying"
    val isAlreadyUpToDate = updateCheck != null && !updateCheck.hasUpdate
    val shaStatus = when {
        stage == "verifying" -> "正在校验 FIPS SHA-256..." to BadgeTone.AMBER
        stage == "applying" || !progress.downloadedApkPath.isNullOrBlank() -> "SHA-256 校验通过" to BadgeTone.EMERALD
        stage == "error" || stage == "failed" -> "校验或下载失败" to BadgeTone.DANGER
        !updateCheck?.expectedSha256.isNullOrBlank() -> "已获取远端 SHA-256 摘要" to BadgeTone.CYAN
        else -> "待检查远端摘要" to BadgeTone.NEUTRAL
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(
            1.dp,
            if (updateCheck?.hasUpdate == true) DapColors.gold.copy(alpha = 0.50f) else DapColors.border,
        ),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SystemUpdate,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = "GitHub 在线更新",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(6.dp))
                if (updateCheck != null) {
                    SpecBadgePill(
                        text = if (updateCheck.hasUpdate) "有新版本" else "已是最新",
                        tone = if (updateCheck.hasUpdate) BadgeTone.EMERALD else BadgeTone.NEUTRAL,
                        compact = true,
                    )
                } else {
                    Text(
                        text = GITHUB_REPO_SLUG,
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                    )
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // Version & Release Tag summary row (clean flat layout)
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text("当前安装版本", color = DapColors.textMuted, fontSize = 11.sp)
                    Text(
                        text = currentVerTag,
                        color = DapColors.textPrimary,
                        style = DapTypography.tabularMetric.copy(fontSize = 15.sp),
                        maxLines = 1,
                    )
                }
                Column(
                    horizontalAlignment = Alignment.End,
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text("GitHub 最新版本", color = DapColors.textMuted, fontSize = 11.sp)
                    Text(
                        text = latestVerTag ?: "尚未检查",
                        color = if (updateCheck?.hasUpdate == true) DapColors.emerald else DapColors.textSecondary,
                        style = DapTypography.tabularMetric.copy(fontSize = 15.sp),
                        maxLines = 1,
                    )
                }
            }

            HorizontalDivider(thickness = 1.dp, color = DapColors.borderSubtle)

            // SHA-256 verification status row (clean unbordered row, zero decorative shield icon)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "安装包 SHA-256 校验",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                    )
                    val shaDigest = updateCheck?.expectedSha256
                    if (!shaDigest.isNullOrBlank()) {
                        Text(
                            text = shaDigest.take(24) + "...",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
                Text(
                    text = shaStatus.first,
                    color = when (shaStatus.second) {
                        BadgeTone.EMERALD -> DapColors.emerald
                        BadgeTone.AMBER -> DapColors.amber
                        BadgeTone.DANGER -> DapColors.danger
                        BadgeTone.CYAN -> DapColors.cyan
                        else -> DapColors.textSecondary
                    },
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
            }

            // Asset info
            if (updateCheck?.assetName != null) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = updateCheck.assetName,
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (updateCheck.assetSize > 0L) {
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = formatBytesSize(updateCheck.assetSize),
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularClock,
                        )
                    }
                }
            }

            // Download & Verification Progress Bar / Up-to-Date Status Line
            val normalizedPct = (
                if (progress.progress > 1.0001) progress.progress else progress.progress * 100.0
            ).coerceIn(0.0, 100.0)
            val normalizedFraction = (normalizedPct / 100.0).toFloat().coerceIn(0f, 1f)
            val showTransferProgress =
                (stage == "checking" && checking) || stage in setOf("downloading", "verifying", "applying")
            val isUpToDateStage = progress.stage.equals("upToDate", ignoreCase = true) || stage == "uptodate"

            if (showTransferProgress) {
                Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
                    LinearProgressIndicator(
                        progress = { normalizedFraction },
                        color = if (stage == "verifying" || stage == "applying") DapColors.emerald else DapColors.gold,
                        trackColor = DapColors.bg,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(5.dp)
                            .clip(RoundedCornerShape(3.dp)),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = progress.message.ifBlank {
                                when (stage) {
                                    "checking" -> "正在检查 GitHub 最新 APK 版本..."
                                    "verifying" -> "正在核验 SHA-256..."
                                    "applying" -> "SHA-256 校验通过，准备覆盖安装..."
                                    else -> "正在下载 APK..."
                                }
                            },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = if (progress.totalBytes > 0L && stage == "downloading") {
                                "${formatBytesSize(progress.downloadedBytes)} / ${formatBytesSize(progress.totalBytes)} · ${formatTransferSpeed(progress.speedBytesPerSec)}"
                            } else {
                                "${normalizedPct.roundToInt()}%"
                            },
                            color = DapColors.gold,
                            style = DapTypography.tabularClock,
                        )
                    }
                }
            } else if (isUpToDateStage) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.CheckCircle,
                        contentDescription = null,
                        tint = DapColors.emerald,
                        modifier = Modifier.size(13.dp),
                    )
                    Text(
                        text = progress.message.ifBlank { "当前已是最新版本" },
                        color = DapColors.emerald,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            } else if ((stage == "failed" || stage == "error") && progress.message.isNotBlank()) {
                Text(
                    text = progress.message,
                    color = DapColors.danger,
                    fontSize = 11.sp,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    onClick = onCheckOnly,
                    enabled = !checking && !isDownloading,
                    border = BorderStroke(1.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text(
                        text = if (checking) "检查中..." else "检查更新",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                    )
                }

                val downloadedPath = progress.downloadedApkPath
                if (!downloadedPath.isNullOrBlank() && File(downloadedPath).exists()) {
                    Button(
                        onClick = { onInstallDownloadedApk(downloadedPath) },
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.emerald,
                            contentColor = DapColors.bg,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Check,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                        )
                        Spacer(modifier = Modifier.width(5.dp))
                        Text("立即覆盖安装 APK", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                    }
                } else {
                    Button(
                        onClick = onDownloadAndInstall,
                        enabled = !checking && !isDownloading && (updateCheck == null || updateCheck.hasUpdate),
                        border = if (isAlreadyUpToDate) BorderStroke(1.dp, DapColors.border) else null,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.bg,
                            disabledContainerColor = DapColors.elevated,
                            disabledContentColor = DapColors.textMuted,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = when {
                                isAlreadyUpToDate -> Icons.Rounded.CheckCircle
                                updateCheck?.hasUpdate == true -> Icons.Rounded.Download
                                else -> Icons.Rounded.CloudDownload
                            },
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                        )
                        Spacer(modifier = Modifier.width(5.dp))
                        Text(
                            text = when {
                                isDownloading -> "正在下载校验..."
                                isAlreadyUpToDate -> "当前已是最新版本"
                                else -> "下载并安装更新"
                            },
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            Text(
                text = "覆盖安装后自动保留本地曲库、歌单与账号登录状态。",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )
        }
    }
}

@Composable
private fun settingsSwitchColors(checkedColor: Color) = SwitchDefaults.colors(
    checkedThumbColor = DapColors.bg,
    checkedTrackColor = checkedColor,
    checkedBorderColor = checkedColor,
    uncheckedThumbColor = DapColors.textSecondary,
    uncheckedTrackColor = DapColors.elevated,
    uncheckedBorderColor = DapColors.border,
)

@Composable
private fun settingsTextFieldColors() = OutlinedTextFieldDefaults.colors(
    focusedBorderColor = DapColors.gold,
    unfocusedBorderColor = DapColors.border,
    focusedContainerColor = DapColors.bg,
    unfocusedContainerColor = DapColors.bg,
    focusedTextColor = DapColors.textPrimary,
    unfocusedTextColor = DapColors.textPrimary,
    focusedLabelColor = DapColors.gold,
    unfocusedLabelColor = DapColors.textMuted,
    cursorColor = DapColors.gold,
)

// ============================================================================
// BDUSS Normalizer, Storage Volume Fallback, PackageInstaller & SAF Helpers
// ============================================================================

private fun stripWrappingQuotes(text: String): String =
    text.trim().trim('"', '\'', '`', '“', '”', '‘', '’').trim()

/**
 * Normalizes user-pasted Baidu `BDUSS` or `Cookie:` header strings:
 * - Strips leading `Cookie:` / `Set-Cookie:` header labels, surrounding quotes, and invisible chars.
 * - Preserves 100% of trailing Base64 `=` / `==` padding on both bare `BDUSS` values and `BDUSS=...` pairs.
 * - Prefixes bare `BDUSS` tokens (even those ending in `=` / `==`) with `BDUSS=` so downstream
 *   `split_once('=')` cookie parsers never misinterpret trailing Base64 padding as a `key=value` separator.
 */
private fun normalizeBaiduCookieOrBduss(rawInput: String): String {
    var cleaned = rawInput
        .replace(INVISIBLE_PASTE_CHARS_RE, "")
        .trim()
    if (cleaned.isEmpty()) return ""

    cleaned = stripWrappingQuotes(cleaned)
    cleaned = cleaned.replace(COOKIE_HEADER_PREFIX_RE, "").trim()
    cleaned = stripWrappingQuotes(cleaned)
    if (cleaned.isEmpty()) return ""

    val rawSegments = cleaned
        .split(';', '\r', '\n')
        .map { stripWrappingQuotes(it) }
        .filter { it.isNotEmpty() }
    if (rawSegments.isEmpty()) return ""

    // Distinguish real `name=value` cookie pairs (`part.trimEnd('=').contains('=')`)
    // from bare Base64 BDUSS tokens whose only `=` characters are trailing Base64 padding (`=` / `==`).
    val hasKeyValuePairs = rawSegments.any { seg ->
        val withoutTrailingPad = seg.trimEnd('=')
        val eqIdx = withoutTrailingPad.indexOf('=')
        eqIdx > 0 && withoutTrailingPad.substring(0, eqIdx).trim().all { ch ->
            ch.isLetterOrDigit() || ch == '_' || ch == '-'
        }
    }

    if (!hasKeyValuePairs) {
        val bareToken = stripWrappingQuotes(
            cleaned.replace(WHITESPACE_COLLAPSE_RE, "").trimEnd(';'),
        )
        return if (bareToken.isEmpty()) "" else "BDUSS=$bareToken"
    }

    val normalizedPairs = ArrayList<String>(rawSegments.size)
    for (seg in rawSegments) {
        val withoutTrailingPad = seg.trimEnd('=')
        if (!withoutTrailingPad.contains('=')) {
            val bare = stripWrappingQuotes(seg.replace(WHITESPACE_COLLAPSE_RE, ""))
            if (bare.isNotEmpty()) {
                normalizedPairs += "BDUSS=$bare"
            }
            continue
        }
        val eqIdx = seg.indexOf('=')
        if (eqIdx <= 0) continue
        val rawKey = stripWrappingQuotes(seg.substring(0, eqIdx))
        // Strip quotes and whitespace ONLY — never strip `=` so Base64 `=` / `==` padding stays intact.
        val rawVal = stripWrappingQuotes(seg.substring(eqIdx + 1))
        if (rawKey.isEmpty() || rawVal.isEmpty()) continue
        val normKey = when {
            rawKey.equals("bduss", ignoreCase = true) -> "BDUSS"
            rawKey.equals("bduss_bfess", ignoreCase = true) -> "BDUSS_BFESS"
            rawKey.equals("stoken", ignoreCase = true) -> "STOKEN"
            else -> rawKey
        }
        normalizedPairs += "$normKey=$rawVal"
    }

    return normalizedPairs.joinToString("; ")
}

private fun formatCompactRateShort(sampleRate: Int): String {
    if (sampleRate <= 0) return "--"
    if (sampleRate >= 2_800_000) {
        return String.format(Locale.US, "%.1fM", sampleRate / 1_000_000.0)
    }
    return if (sampleRate % 1000 == 0) {
        "${sampleRate / 1000}k"
    } else {
        String.format(Locale.US, "%.1fk", sampleRate / 1000.0)
    }
}

private fun formatSemVerTag(raw: String): String {
    val trimmed = raw.trim().removePrefix("v").removePrefix("V").trim()
    if (trimmed.isEmpty()) return "v0.0.0"
    val coreAndSuffix = trimmed.split('-', limit = 2)
    val numericParts = coreAndSuffix[0].split('.').filter { it.isNotEmpty() }
    val normalizedCore = when {
        numericParts.size >= 3 && numericParts.take(3).all { it.all(Char::isDigit) } ->
            numericParts.joinToString(".")
        numericParts.size == 2 && numericParts.all { it.all(Char::isDigit) } ->
            "${numericParts[0]}.${numericParts[1]}.0"
        numericParts.size == 1 && numericParts[0].all(Char::isDigit) ->
            "${numericParts[0]}.0.0"
        else -> coreAndSuffix[0]
    }
    val suffix = if (coreAndSuffix.size > 1) "-${coreAndSuffix[1]}" else ""
    return "v$normalizedCore$suffix"
}

private fun resolveInstalledVersionName(context: Context): String {
    return runCatching {
        @Suppress("DEPRECATION")
        context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: "1.0.0"
    }.getOrDefault("1.0.0")
}

private fun launchBaiduOauthBrowser(context: Context, appKey: String) {
    val encodedKey = URLEncoder.encode(appKey.trim(), "UTF-8")
    val url = "https://openapi.baidu.com/oauth/2.0/authorize" +
        "?response_type=code&client_id=$encodedKey&redirect_uri=oob&scope=basic,netdisk&display=mobile"
    val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    runCatching { context.startActivity(intent) }
}

private fun readClipboardText(context: Context): String {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return ""
    val clip = clipboard.primaryClip ?: return ""
    if (clip.itemCount <= 0) return ""
    return clip.getItemAt(0)?.coerceToText(context)?.toString()?.trim().orEmpty()
}

private fun copyUriToCacheFile(context: Context, uri: Uri, fileName: String): File? {
    return runCatching {
        val target = File(context.cacheDir, fileName)
        context.contentResolver.openInputStream(uri)?.use { input ->
            target.outputStream().use { output ->
                input.copyTo(output, bufferSize = 32 * 1024)
            }
        } ?: return null
        target
    }.getOrNull()
}

private fun launchApkPackageInstaller(
    context: Context,
    apkPath: String,
    onToast: (String, ToastTone) -> Unit,
) {
    val sourceFile = File(apkPath)
    if (!sourceFile.exists() || !sourceFile.isFile) {
        onToast("未找到已校验的安装包文件", ToastTone.ERROR)
        return
    }

    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !context.packageManager.canRequestPackageInstalls()) {
        onToast("请先允许安装本应用更新包，授权后返回继续覆盖安装", ToastTone.WARNING)
        val permIntent = Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            Uri.parse("package:${context.packageName}"),
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(permIntent) }
        return
    }

    val authority = "${context.packageName}.fileprovider"
    val apkUri = runCatching {
        FileProvider.getUriForFile(context, authority, sourceFile)
    }.getOrElse {
        val stagedDir = File(context.cacheDir, "updates").apply { mkdirs() }
        val stagedFile = File(stagedDir, sourceFile.name.ifBlank { "hiresdap_update.apk" })
        runCatching {
            sourceFile.copyTo(stagedFile, overwrite = true)
            FileProvider.getUriForFile(context, authority, stagedFile)
        }.getOrNull()
    }

    if (apkUri == null) {
        onToast("无法生成安全安装包 URI", ToastTone.ERROR)
        return
    }

    val installIntent = Intent(Intent.ACTION_VIEW).apply {
        setDataAndType(apkUri, "application/vnd.android.package-archive")
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    runCatching {
        context.startActivity(installIntent)
    }.onFailure { err ->
        onToast("拉起系统安装器失败: ${err.message ?: "未知错误"}", ToastTone.ERROR)
    }
}
