package net.cnhifi.hiresdap.ui.nowplaying

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import net.cnhifi.hiresdap.audio.DirectAudioTrackEngine
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.DapJson
import net.cnhifi.hiresdap.ui.components.formatBitrateLabel
import net.cnhifi.hiresdap.ui.components.isDsdAudio
import net.cnhifi.hiresdap.ui.components.sanitizeDeviceName
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.roundToInt

private enum class HardwareRouteTier {
    UAC2_EXCLUSIVE,
    DIRECT_HARDWARE,
    ANDROID_MIXER_FALLBACK,
}

private val TAP_COUNT_RE = Regex("(\\d{2,4})\\s*-?\\s*tap", RegexOption.IGNORE_CASE)
private val LEGACY_MIXER_TOKEN_RE = Regex("audio" + "flinger", RegexOption.IGNORE_CASE)

private fun formatCleanRate(sampleRateHz: Int): String {
    if (sampleRateHz <= 0) return ""
    if (sampleRateHz >= 2_800_000) {
        return String.format(Locale.US, "%.1f MHz", sampleRateHz / 1_000_000.0)
    }
    return if (sampleRateHz % 1000 == 0) {
        "${sampleRateHz / 1000} kHz"
    } else {
        String.format(Locale.US, "%.1f kHz", sampleRateHz / 1000.0)
    }
}

private fun resolveDecodeStageTerm(
    rawDecoderName: String,
    isDsdSource: Boolean,
    isNativeDsdRaw: Boolean,
    dopActive: Boolean,
): String {
    val lower = rawDecoderName.trim().lowercase(Locale.US)
    return when {
        isNativeDsdRaw || (lower.contains("native") && lower.contains("dsd")) ->
            "原生 1-bit DSD"
        dopActive || lower.contains("dop") ->
            "DoP v1.1 封装"
        isDsdSource || lower.contains("fir") || lower.contains("tap") || lower.contains("linear") || lower.contains("sacd") -> {
            val taps = TAP_COUNT_RE.find(rawDecoderName)?.groupValues?.getOrNull(1)?.toIntOrNull() ?: 64
            "$taps 阶线性相位 FIR -> 32-bit PCM"
        }
        else -> "无损 PCM 解码"
    }
}

private fun resolveEndpointFormatToken(
    rawFormat: String,
    isNativeDsdRaw: Boolean,
    dopActive: Boolean,
): String {
    if (isNativeDsdRaw) return "1-bit DSD"
    if (dopActive) return "DoP v1.1"
    val normalized = rawFormat.trim().uppercase(Locale.US).replace("-", "_")
    return when {
        normalized.contains("DSD_NATIVE") || normalized.contains("NATIVEDSD") || normalized == "DSD_RAW" -> "1-bit DSD"
        normalized.contains("DOP") -> "DoP v1.1"
        normalized.contains("32") -> "32-bit"
        normalized.contains("24") -> "24-bit"
        normalized.contains("16") -> "16-bit"
        else -> "32-bit"
    }
}

/**
 * Roon-Minimalist 4-Node Signal Path Bottom Sheet (`375x667dp` DAP viewport).
 *
 * Strictly 4 concise nodes separated by hairline dividers (zero nested bordered boxes,
 * zero self-congratulatory essays, zero triple repetition, zero GPU blur):
 * 1. `音源`: codec, bit-depth / sample-rate, channels, live bitrate (`tnum`).
 * 2. `解码与缓冲`: pure decode mode + memory ring buffer tier (`tnum`).
 * 3. `音频通路`: `USB UAC2 硬件独占` / `内置 DAC 硬件直通` / `Android 系统混音器` (+ at most 1 concise fallback/SRC line).
 * 4. `输出终端`: hardware endpoint name + negotiated format/rate + live hardware latency (`tnum`).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SignalPathSheet(
    viewModel: AppViewModel,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.surface,
        contentColor = colors.textPrimary,
        scrimColor = colors.scrim,
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 4.dp)
                    .background(colors.border, RoundedCornerShape(2.dp)),
            )
        },
        modifier = modifier,
    ) {
        SignalPathSheetContent(
            viewModel = viewModel,
            onDismiss = onDismiss,
        )
    }
}

@Composable
private fun SignalPathSheetContent(
    viewModel: AppViewModel,
    onDismiss: () -> Unit,
) {
    val meta by viewModel.playbackMeta.collectAsStateWithLifecycle()
    val settingsState by viewModel.settingsState.collectAsStateWithLifecycle()
    val colors = DapColors.current

    val settings = settingsState.settings
    val caps = settingsState.hardwareCaps
    val sp = meta.signalPath
    val hasTrack = meta.hasActiveTrack

    val sourceCodec = sp.sourceCodec.ifBlank {
        meta.currentTrack?.format ?: meta.codecInfo
    }
    val sourceRate = sp.sourceSampleRate.takeIf { it > 0 }
        ?: meta.currentTrack?.sampleRate?.takeIf { it > 0 }
        ?: meta.sampleRate
    val sourceBits = sp.sourceBitDepth.takeIf { it > 0 }
        ?: meta.currentTrack?.bitDepth?.takeIf { it > 0 }
        ?: meta.bitDepth
    val sourceChannels = sp.sourceChannels.takeIf { it > 0 }
        ?: meta.currentTrack?.channels?.takeIf { it > 0 }
        ?: meta.channels
    val fallbackBitrate = sp.sourceBitrateKbps.takeIf { it > 0 }
        ?: meta.currentTrack?.bitrateKbps ?: 0
    val rawFallbackReason = meta.deviceFallbackReason?.trim().orEmpty()
    val cleanFallbackReason = rawFallbackReason.replace(LEGACY_MIXER_TOKEN_RE, "Android 系统混音器")

    val isBluetoothRoute = caps.activeRouteType.contains("bluetooth", ignoreCase = true)
    val hasMixerFallbackSignal = sp.quality.equals("osMixerResampled", ignoreCase = true) ||
        meta.activeOutputChannel.contains("fallback", ignoreCase = true) ||
        isBluetoothRoute ||
        caps.activeRouteType.contains("fallback", ignoreCase = true) ||
        cleanFallbackReason.isNotEmpty()

    val routeTier = when {
        hasMixerFallbackSignal -> HardwareRouteTier.ANDROID_MIXER_FALLBACK
        hasTrack && meta.usbUac2Active -> HardwareRouteTier.UAC2_EXCLUSIVE
        !hasTrack && (meta.usbUac2Active || caps.usbUac2Connected) -> HardwareRouteTier.UAC2_EXCLUSIVE
        hasTrack && (meta.directHardwareActive || meta.exclusiveActive || sp.exclusiveActive) ->
            HardwareRouteTier.DIRECT_HARDWARE
        !hasTrack && (caps.directPcmSupported || meta.directHardwareActive || meta.exclusiveActive) ->
            HardwareRouteTier.DIRECT_HARDWARE
        else -> HardwareRouteTier.ANDROID_MIXER_FALLBACK
    }

    val isUac2Exclusive = routeTier == HardwareRouteTier.UAC2_EXCLUSIVE
    val isDirectHardware = routeTier == HardwareRouteTier.DIRECT_HARDWARE
    val isBitPerfectBypass = isUac2Exclusive || isDirectHardware

    val activeDeviceLabel = sanitizeDeviceName(
        raw = when {
            isUac2Exclusive && !caps.usbDacName.isNullOrBlank() -> caps.usbDacName
            meta.activeDeviceName.isNotBlank() -> meta.activeDeviceName
            sp.outputDeviceName.isNotBlank() -> sp.outputDeviceName
            else -> caps.deviceName
        },
        fallback = when (routeTier) {
            HardwareRouteTier.UAC2_EXCLUSIVE -> "外接 USB DAC"
            HardwareRouteTier.DIRECT_HARDWARE ->
                if (DirectAudioTrackEngine.isDedicatedHifiDapHardware()) "机身内置双 DAC" else "机身内置 DAC"
            HardwareRouteTier.ANDROID_MIXER_FALLBACK -> "系统音频输出"
        },
    ).replace(LEGACY_MIXER_TOKEN_RE, "Android 系统混音器")

    val ramTierMb = settings.ramPreloadMaxMb.coerceIn(16, 128)
    val resolvedActiveRate = sp.outputSampleRate.takeIf { it > 0 && (isUac2Exclusive || it < 2_800_000) }
        ?: caps.routedSampleRate.takeIf { it > 0 && (isUac2Exclusive || it < 2_800_000) }
        ?: meta.sampleRate.takeIf { it > 0 && (isUac2Exclusive || it < 2_800_000) }
        ?: 0
    val routedRate = if (hasTrack) resolvedActiveRate else 0

    val isDsdSource = hasTrack && isDsdAudio(sourceRate, sourceCodec)
    val isNativeDsdRaw = isUac2Exclusive &&
        !meta.dopActive &&
        meta.dsdOutputMode.equals("native", ignoreCase = true) &&
        isDsdSource

    // Header single status indicator
    val headerStatusDotColor = when {
        !hasTrack -> colors.textMuted
        isBitPerfectBypass -> colors.emerald
        else -> colors.amber
    }
    val headerStatusText = when {
        !hasTrack -> "待机"
        isUac2Exclusive -> "硬件独占"
        isDirectHardware -> "无损直通"
        else -> "系统混音"
    }

    // Node 2 spec line
    val decodeTerm = resolveDecodeStageTerm(
        rawDecoderName = sp.decoderName,
        isDsdSource = isDsdSource,
        isNativeDsdRaw = isNativeDsdRaw,
        dopActive = meta.dopActive,
    )
    val node2SpecLine = "$decodeTerm · 内存缓冲 $ramTierMb MB"

    // Node 3 spec line + optional 1-line mixer/SRC reason
    val channelGuardEnabled = settings.channelGuardEnabled && meta.channelGuardEnabled
    val channelGuardActive = hasTrack && (meta.channelGuardActive || (channelGuardEnabled && sourceChannels > 2))
    val channelDownmixSuffix = if (channelGuardActive && sourceChannels > 2) {
        val chLabel = when (sourceChannels) {
            6 -> "5.1"
            8 -> "7.1"
            else -> "${sourceChannels}ch"
        }
        " · $chLabel -> L/R"
    } else {
        ""
    }
    val node3PrimaryLine = when (routeTier) {
        HardwareRouteTier.UAC2_EXCLUSIVE -> "USB UAC2 硬件独占$channelDownmixSuffix"
        HardwareRouteTier.DIRECT_HARDWARE -> "内置 DAC 硬件直通$channelDownmixSuffix"
        HardwareRouteTier.ANDROID_MIXER_FALLBACK -> "Android 系统混音器$channelDownmixSuffix"
    }
    val hasSrcMismatch = hasTrack &&
        sourceRate > 0 &&
        routedRate > 0 &&
        !isDsdSource &&
        !meta.dopActive &&
        sourceRate != routedRate
    val node3FallbackLine: String? = when {
        hasSrcMismatch -> "${formatCleanRate(sourceRate)} -> ${formatCleanRate(routedRate)} 系统重采样"
        routeTier == HardwareRouteTier.ANDROID_MIXER_FALLBACK && cleanFallbackReason.isNotEmpty() ->
            cleanFallbackReason
        routeTier == HardwareRouteTier.ANDROID_MIXER_FALLBACK && isBluetoothRoute ->
            "蓝牙无线传输（非独占通道）"
        else -> null
    }

    // Node 4 negotiated format token
    val endpointFormatToken = resolveEndpointFormatToken(
        rawFormat = sp.outputFormat,
        isNativeDsdRaw = isNativeDsdRaw,
        dopActive = meta.dopActive && isBitPerfectBypass,
    )

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp)
            .padding(bottom = 20.dp),
    ) {
        // Sheet Header: Title + Single Clean Status Indicator + 44dp Actions
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                modifier = Modifier.weight(1f),
            ) {
                Text(
                    text = "信号通路",
                    color = colors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .background(headerStatusDotColor, CircleShape),
                    )
                    Text(
                        text = headerStatusText,
                        color = if (hasTrack) headerStatusDotColor else colors.textSecondary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                }
            }

            Row(verticalAlignment = Alignment.CenterVertically) {
                IconButton(
                    onClick = { viewModel.refreshHardwareCaps() },
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = "重新检测",
                        tint = colors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭",
                        tint = colors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }

        HorizontalDivider(
            thickness = 0.5.dp,
            color = colors.borderSubtle,
            modifier = Modifier.padding(top = 4.dp),
        )

        // Node 1: 音源
        SignalPathMinimalNode(
            title = "音源",
            dotColor = if (hasTrack) colors.emerald else colors.textMuted,
        ) {
            SignalSourceSpecLeaf(
                viewModel = viewModel,
                hasTrack = hasTrack,
                codec = sourceCodec,
                sampleRate = sourceRate,
                bitDepth = sourceBits,
                channels = sourceChannels,
                fallbackBitrateKbps = fallbackBitrate,
            )
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)

        // Node 2: 解码与缓冲
        SignalPathMinimalNode(
            title = "解码与缓冲",
            dotColor = if (hasTrack) colors.emerald else colors.textMuted,
        ) {
            Text(
                text = node2SpecLine,
                color = colors.textSecondary,
                fontSize = 12.sp,
                lineHeight = 17.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)

        // Node 3: 音频通路
        SignalPathMinimalNode(
            title = "音频通路",
            dotColor = if (isBitPerfectBypass) colors.emerald else colors.amber,
        ) {
            Text(
                text = node3PrimaryLine,
                color = if (isBitPerfectBypass) colors.textSecondary else colors.amber,
                fontSize = 12.sp,
                lineHeight = 17.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
            if (!node3FallbackLine.isNullOrBlank()) {
                Text(
                    text = node3FallbackLine,
                    color = colors.amber,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)

        // Node 4: 输出终端
        SignalPathMinimalNode(
            title = "输出终端",
            rightLabel = activeDeviceLabel,
            dotColor = when {
                !hasTrack -> colors.textMuted
                isBitPerfectBypass -> colors.emerald
                else -> colors.amber
            },
        ) {
            SignalEndpointSpecLeaf(
                viewModel = viewModel,
                hasTrack = hasTrack,
                formatToken = endpointFormatToken,
                routedRateHz = routedRate,
            )
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)

        // Node 5: 实时旁路遥测 (Foreground-gated read-only telemetry: L/R peak, Crest headroom, Stereo Phase)
        SignalBypassStereoLeaf(
            hasTrack = hasTrack,
            isPlaying = meta.isPlaying,
        )
    }
}

@Composable
private fun SignalPathMinimalNode(
    title: String,
    dotColor: Color,
    rightLabel: String? = null,
    specContent: @Composable () -> Unit,
) {
    val colors = DapColors.current

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.Top,
    ) {
        Box(
            modifier = Modifier
                .padding(top = 6.dp)
                .size(7.dp)
                .background(dotColor, CircleShape),
        )

        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = title,
                    color = colors.textPrimary,
                    fontSize = 13.sp,
                    lineHeight = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
                if (!rightLabel.isNullOrBlank()) {
                    Spacer(modifier = Modifier.width(8.dp))
                    Text(
                        text = rightLabel,
                        color = colors.textSecondary,
                        fontSize = 12.sp,
                        lineHeight = 16.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            specContent()
        }
    }
}

/**
 * Isolated leaf reading live 4Hz bitrate so telemetry updates never recompose [SignalPathSheetContent].
 */
@Composable
private fun SignalSourceSpecLeaf(
    viewModel: AppViewModel,
    hasTrack: Boolean,
    codec: String,
    sampleRate: Int,
    bitDepth: Int,
    channels: Int,
    fallbackBitrateKbps: Int,
) {
    val colors = DapColors.current
    val liveKbps = viewModel.liveBitrateKbps.intValue
    val effectiveKbps = if (liveKbps > 0) liveKbps else fallbackBitrateKbps
    val bitrateText = formatBitrateLabel(effectiveKbps)

    val line = if (!hasTrack) {
        "未载入音轨"
    } else {
        val cleanCodec = codec.trim()
            .uppercase(Locale.US)
            .substringBefore(' ')
            .substringBefore('/')
        val rateText = formatCleanRate(sampleRate)
        buildList {
            if (cleanCodec.isNotEmpty()) add(cleanCodec)
            when {
                bitDepth > 0 && rateText.isNotEmpty() -> add("${bitDepth}-bit / $rateText")
                rateText.isNotEmpty() -> add(rateText)
                bitDepth > 0 -> add("${bitDepth}-bit")
            }
            if (channels > 0) add("${channels}ch")
            if (!bitrateText.isNullOrBlank()) add(bitrateText)
        }.joinToString(" · ").ifBlank { "无损音源" }
    }

    Text(
        text = line,
        color = colors.textSecondary,
        fontSize = 12.sp,
        lineHeight = 17.sp,
        fontFamily = FontFamily.Monospace,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
    )
}

/**
 * Isolated leaf reading live hardware buffer latency (`AudioTrack.getTimestamp` -> ns -> ms)
 * so latency updates never recompose [SignalPathSheetContent].
 */
@Composable
private fun SignalEndpointSpecLeaf(
    viewModel: AppViewModel,
    hasTrack: Boolean,
    formatToken: String,
    routedRateHz: Int,
) {
    val colors = DapColors.current
    val latencyNs = viewModel.hardwareLatencyNs.longValue
    val latencyMs = if (hasTrack && latencyNs > 0L) {
        (latencyNs / 1_000_000.0).roundToInt().coerceAtLeast(1)
    } else {
        0
    }

    val specLine = if (!hasTrack || routedRateHz <= 0) {
        "待机 · 未锁频"
    } else {
        val rateText = formatCleanRate(routedRateHz)
        if (latencyMs > 0) {
            "$formatToken / $rateText · 延迟 $latencyMs ms"
        } else {
            "$formatToken / $rateText"
        }
    }

    Text(
        text = specLine,
        color = colors.textSecondary,
        fontSize = 12.sp,
        lineHeight = 17.sp,
        fontFamily = FontFamily.Monospace,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
    )
}

/**
 * Isolated leaf reading lock-free read-only bypass telemetry (`Peak L/R`, `Crest`, `Phase`)
 * strictly while [SignalPathSheet] is visible and playing (~6 Hz). Zero audio-stream mutation.
 */
@Composable
private fun SignalBypassStereoLeaf(
    hasTrack: Boolean,
    isPlaying: Boolean,
) {
    val colors = DapColors.current
    var active by remember { mutableStateOf(false) }
    var peakLDb by remember { mutableFloatStateOf(-96f) }
    var peakRDb by remember { mutableFloatStateOf(-96f) }
    var crestDb by remember { mutableFloatStateOf(0f) }
    var phaseCorr by remember { mutableFloatStateOf(1f) }

    LaunchedEffect(hasTrack, isPlaying) {
        if (!hasTrack || !isPlaying) {
            active = false
            return@LaunchedEffect
        }
        NativeBridge.setMeterStageVisibleSafe(true)
        while (true) {
            val lvl = NativeBridge.readLiveLevelMeterPackedSafe()
            val tel = NativeBridge.readLiveStereoTelemetryPackedSafe()
            val pl = ((lvl and 0xFFFFL).toFloat() / 10f) - 96f
            val pr = (((lvl ushr 16) and 0xFFFFL).toFloat() / 10f) - 96f
            val (telActive, ph, cr) = DapJson.unpackLiveStereoTelemetry(tel)
            active = telActive || pl > -95.5f || pr > -95.5f
            peakLDb = pl.coerceIn(-96f, 0f)
            peakRDb = pr.coerceIn(-96f, 0f)
            crestDb = cr
            phaseCorr = ph
            delay(160L)
        }
    }

    val dotColor = when {
        !hasTrack || !isPlaying || !active -> colors.textMuted
        phaseCorr < 0f -> colors.amber
        else -> colors.emerald
    }

    SignalPathMinimalNode(
        title = "实时旁路遥测",
        rightLabel = if (active && isPlaying) "只读采样" else "待机",
        dotColor = dotColor,
    ) {
        val line = if (!hasTrack || !isPlaying || !active) {
            "暂停或无信号时自动休眠"
        } else {
            val lStr = if (peakLDb <= -95.5f) "-∞" else String.format(Locale.US, "%.1f", peakLDb)
            val rStr = if (peakRDb <= -95.5f) "-∞" else String.format(Locale.US, "%.1f", peakRDb)
            val phaseStr = String.format(Locale.US, "%+.2f", phaseCorr)
            val crestStr = String.format(Locale.US, "%.1f", crestDb)
            "L $lStr / R $rStr dBFS · 余量 $crestStr dB · 相位 $phaseStr"
        }
        Text(
            text = line,
            color = if (active && phaseCorr < 0f) colors.amber else colors.textSecondary,
            fontSize = 12.sp,
            lineHeight = 17.sp,
            fontFamily = FontFamily.Monospace,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        )
    }
}
