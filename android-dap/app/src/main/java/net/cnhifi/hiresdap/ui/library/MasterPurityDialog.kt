package net.cnhifi.hiresdap.ui.library

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ShowChart
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Save
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AlbumDrReport
import net.cnhifi.hiresdap.state.AlbumIntegrityReport
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.EditionDiffReport
import net.cnhifi.hiresdap.state.EditionDiffSlotReport
import net.cnhifi.hiresdap.state.MasterPurityReport
import net.cnhifi.hiresdap.state.PurityUiState
import net.cnhifi.hiresdap.state.RipLogEntry
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.state.TrackIntegrityReport
import net.cnhifi.hiresdap.state.UltrasonicSpectrumReport
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatSampleRateLabel
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.abs
import kotlin.math.roundToInt

private const val SPECTRUM_MIN_DB = -110f
private const val SPECTRUM_MAX_DB = 0f
private const val LOSSY_CLIFF_HZ = 16_000f
private const val REDBOOK_NYQUIST_HZ = 22_050f

private val DSD_TIER_RE = Regex("DSD\\d+", RegexOption.IGNORE_CASE)
private val TRAILING_PASS_FAIL_RE = Regex("\\s+(PASS|FAIL)$", RegexOption.IGNORE_CASE)
private val WIRE_ERROR_PREFIX_RE = Regex("^(Io|InvalidInput|NotFound|Internal|Error):\\s*", RegexOption.IGNORE_CASE)

private enum class FakeSourceKind {
    NONE,
    LOSSY_16K_CLIFF,
    CD_22K_UPSAMPLE,
}

/**
 * Read-Only Offline Audio Source Analysis Dialog.
 *
 * - Displays real decoded DR / Peak dBFS / RMS dBFS for BOTH PCM/FLAC and decimated DSD.
 * - Highlights fake-upsampled DSD warnings (`16kHz MP3 断崖假 DSD` / `22.05kHz CD 升频假 DSD`)
 *   in muted red/amber — NEVER a green PASS badge.
 * - Supports full `0..88.2/96 kHz` DSD Welch FFT spectrum readouts.
 * - Strictly zero writes, zero audio pipeline intrusion, opaque flat dark-graphite surfaces,
 *   zero `Modifier.blur`, zero emojis, touch targets `>= 44dp`.
 */
@Composable
fun MasterPurityDialog(
    viewModel: AppViewModel,
) {
    val isOpen by remember(viewModel) {
        viewModel.purityState.map { it.open }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    if (!isOpen) return

    val state by viewModel.purityState.collectAsStateWithLifecycle()
    if (!state.open) return

    MasterPurityDialogContent(
        state = state,
        onDismiss = viewModel::closePurityDialog,
        onStartAlbumDr = { albumId -> viewModel.measureAlbumDr(albumId) },
        onCancelAlbumDr = viewModel::cancelAlbumDrMeasurement,
        onExportAlbumDr = { folder, albumId, text ->
            viewModel.exportAlbumDrReportTxt(folder, albumId, text)
        },
        onVerifyTrackIntegrity = { filePath, trackNo, folderPath ->
            viewModel.verifyTrackIntegrity(filePath, trackNo, folderPath)
        },
        onVerifyAlbumIntegrity = { albumId -> viewModel.verifyAlbumIntegrity(albumId) },
        onCancelIntegrity = viewModel::cancelIntegrityVerification,
        onCopiedToast = { viewModel.pushToast("已复制整专 DR 报告", ToastTone.SUCCESS) },
    )
}

@Composable
fun MasterPurityDialogContent(
    state: PurityUiState,
    onDismiss: () -> Unit,
    onStartAlbumDr: (String) -> Unit = {},
    onCancelAlbumDr: () -> Unit = {},
    onExportAlbumDr: (folderPath: String, albumId: String, reportText: String) -> Unit = { _, _, _ -> },
    onVerifyTrackIntegrity: (filePath: String, trackNo: Int, folderPath: String) -> Unit = { _, _, _ -> },
    onVerifyAlbumIntegrity: (String) -> Unit = {},
    onCancelIntegrity: () -> Unit = {},
    onCopiedToast: () -> Unit = {},
) {
    val subtitle = state.trackTitle.trim().ifEmpty {
        extractPurityFileName(state.report?.filePath ?: state.filePath).ifEmpty { "本地无损音轨" }
    }
    var activeTab by remember(state.filePath, state.initialTab) {
        mutableStateOf(
            when (state.initialTab) {
                "riplog" -> "riplog"
                "album_dr" -> "album_dr"
                "integrity" -> "integrity"
                "edition_diff" -> "edition_diff"
                else -> "purity"
            },
        )
    }
    LaunchedEffect(activeTab, state.filePath) {
        if (activeTab == "integrity" &&
            state.trackIntegrityReport == null &&
            !state.trackIntegrityLoading &&
            state.filePath.isNotBlank()
        ) {
            onVerifyTrackIntegrity(state.filePath, 0, state.folderPath)
        }
    }
    var selectedLogIdx by remember(state.filePath, state.ripLogs.size) { mutableIntStateOf(0) }
    val clipboardManager = LocalClipboardManager.current

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.90f).coerceIn(360.dp, 760.dp)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.95f)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                // Header
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.bg)
                        .padding(start = 14.dp, end = 6.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .background(DapColors.goldMuted),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.ShowChart,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "音源分析",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = subtitle,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onDismiss),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭音源分析",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(19.dp),
                        )
                    }
                }

                HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

                // Compact 4-Tab Switcher: 频谱与位深 | 完整性校验 | 整专 DR | 抓轨日志
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.bg)
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 14.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    val puritySelected = activeTab == "purity"
                    val editionDiffSelected = activeTab == "edition_diff"
                    val integritySelected = activeTab == "integrity"
                    val albumDrSelected = activeTab == "album_dr"
                    val ripLogSelected = activeTab == "riplog"
                    val showEditionDiffTab = state.editionDiffLoading ||
                        state.editionDiffReport != null ||
                        !state.editionDiffError.isNullOrBlank() ||
                        state.initialTab == "edition_diff"
                    val logCountSuffix = if (state.ripLogs.isNotEmpty()) " (${state.ripLogs.size})" else ""
                    if (showEditionDiffTab) {
                        Surface(
                            onClick = { activeTab = "edition_diff" },
                            modifier = Modifier.heightIn(min = 38.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = if (editionDiffSelected) DapColors.goldMuted else DapColors.surface,
                            border = BorderStroke(
                                0.75.dp,
                                if (editionDiffSelected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                            ),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 10.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "版本对比",
                                    color = if (editionDiffSelected) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (editionDiffSelected) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                    Surface(
                        onClick = { activeTab = "purity" },
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = if (puritySelected) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (puritySelected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "频谱与位深",
                                color = if (puritySelected) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (puritySelected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }
                    Surface(
                        onClick = { activeTab = "integrity" },
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = if (integritySelected) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (integritySelected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "完整性校验",
                                color = if (integritySelected) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (integritySelected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }
                    Surface(
                        onClick = {
                            activeTab = "album_dr"
                            if (state.albumDrReport == null && !state.albumDrLoading && state.albumId.isNotBlank()) {
                                onStartAlbumDr(state.albumId)
                            }
                        },
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = if (albumDrSelected) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (albumDrSelected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "整专 DR",
                                color = if (albumDrSelected) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (albumDrSelected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }
                    Surface(
                        onClick = { activeTab = "riplog" },
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = if (ripLogSelected) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (ripLogSelected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "抓轨日志$logCountSuffix",
                                color = if (ripLogSelected) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (ripLogSelected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                    }
                }

                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                // Scrollable Body
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false)
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (activeTab == "edition_diff") {
                        EditionDiffTabContent(state = state)
                    } else if (activeTab == "riplog") {
                        RipLogViewerBody(
                            loading = state.ripLogsLoading,
                            logs = state.ripLogs,
                            selectedIndex = selectedLogIdx.coerceIn(0, (state.ripLogs.size - 1).coerceAtLeast(0)),
                            onSelectIndex = { selectedLogIdx = it },
                        )
                    } else if (activeTab == "integrity") {
                        IntegrityVerifierTabContent(
                            state = state,
                            onVerifyTrack = {
                                if (state.filePath.isNotBlank()) {
                                    onVerifyTrackIntegrity(state.filePath, 0, state.folderPath)
                                }
                            },
                            onVerifyAlbum = {
                                if (state.albumId.isNotBlank()) {
                                    onVerifyAlbumIntegrity(state.albumId)
                                }
                            },
                            onCancelAlbum = onCancelIntegrity,
                        )
                    } else if (activeTab == "album_dr") {
                        AlbumDrViewerBody(
                            state = state,
                            onStart = {
                                if (state.albumId.isNotBlank()) onStartAlbumDr(state.albumId)
                            },
                            onCancel = onCancelAlbumDr,
                            onCopyReport = { txt ->
                                clipboardManager.setText(AnnotatedString(txt))
                                onCopiedToast()
                            },
                            onExportTxt = { report ->
                                onExportAlbumDr(report.folderPath, report.albumId, report.reportText)
                            },
                        )
                    } else {
                        when {
                            state.loading -> PurityLoadingState()
                            !state.error.isNullOrBlank() -> PurityErrorCard(error = state.error)
                            state.report != null -> PurityReportBody(report = state.report)
                            else -> {
                                Text(
                                    text = "暂无可显示的音源分析数据",
                                    color = DapColors.textMuted,
                                    fontSize = 12.sp,
                                    modifier = Modifier.padding(vertical = 24.dp),
                                )
                            }
                        }
                    }
                }

                HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

                // Footer
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.bg)
                        .padding(horizontal = 14.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.End,
                ) {
                    Surface(
                        onClick = onDismiss,
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 68.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 20.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "关闭",
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun EditionDiffTabContent(
    state: PurityUiState,
) {
    val report: EditionDiffReport? = state.editionDiffReport
    when {
        state.editionDiffLoading -> {
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(18.dp),
                        color = DapColors.gold,
                        strokeWidth = 2.dp,
                    )
                    Text(
                        text = "正在执行双版本母带真位深、削波与 48-Bin 同轴频谱对比...",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                    )
                }
            }
        }

        !state.editionDiffError.isNullOrBlank() -> {
            PurityErrorCard(error = state.editionDiffError)
        }

        report != null -> {
            // 1. Objective Mastering Verdict Card
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
            ) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = "双版本母带声学对决结论",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = report.summaryVerdict.ifBlank { "双版本频谱与动态指标已对齐" },
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        lineHeight = 18.sp,
                    )
                }
            }

            // 2. Coaxial 48-Bin Dual-Spectrum Overlay Canvas (Slot A = Gold, Slot B = Cyan)
            CoaxialDualSpectrumCard(report = report)

            // 3. Side-by-Side Quantified Acoustic Comparison Table
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("指标", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.width(74.dp))
                        Text(
                            text = report.slotA.label.ifBlank { "版本 A" },
                            color = DapColors.gold,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = report.slotB.label.ifBlank { "版本 B" },
                            color = DapColors.cyan,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                    }
                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                    fun fmtSpec(s: EditionDiffSlotReport): String =
                        "${s.format.ifBlank { "PCM" }} · ${formatSampleRateLabel(s.sampleRate)}"

                    fun fmtBits(s: EditionDiffSlotReport): String = when {
                        s.containerBitDepth == 1 -> "1-bit DSD"
                        s.isZeroPaddedFakeBitDepth -> "${s.containerBitDepth}→实测${s.effectiveBitDepth}bit(补零)"
                        s.effectiveBitDepth > 0 -> "${s.containerBitDepth} / 实测 ${s.effectiveBitDepth}-bit"
                        else -> "${s.containerBitDepth}-bit"
                    }

                    fun fmtDb(v: Double?): String = v?.let { String.format(Locale.US, "%.1f dBFS", it) } ?: "--"
                    fun fmtCrest(v: Double?): String = v?.let { String.format(Locale.US, "%.1f dB", it) } ?: "--"
                    fun fmtCut(hz: Int?): String = hz?.takeIf { it > 0 }?.let { String.format(Locale.US, "%.1f kHz", it / 1000.0) } ?: "--"

                    EditionDiffMetricRow("格式规格", fmtSpec(report.slotA), fmtSpec(report.slotB))
                    EditionDiffMetricRow(
                        label = "有效位深",
                        valA = fmtBits(report.slotA),
                        valB = fmtBits(report.slotB),
                        colorA = if (report.slotA.isZeroPaddedFakeBitDepth) DapColors.danger else DapColors.textPrimary,
                        colorB = if (report.slotB.isZeroPaddedFakeBitDepth) DapColors.danger else DapColors.textPrimary,
                    )
                    EditionDiffMetricRow(
                        label = "动态范围",
                        valA = report.slotA.drValue?.let { "DR$it" } ?: "--",
                        valB = report.slotB.drValue?.let { "DR$it" } ?: "--",
                        colorA = if (report.drDelta >= 2) DapColors.emerald else DapColors.textPrimary,
                        colorB = if (report.drDelta <= -2) DapColors.emerald else DapColors.textPrimary,
                    )
                    EditionDiffMetricRow("峰值 Peak", fmtDb(report.slotA.peakDbfs), fmtDb(report.slotB.peakDbfs))
                    EditionDiffMetricRow("均方根 RMS", fmtDb(report.slotA.rmsDbfs), fmtDb(report.slotB.rmsDbfs))
                    EditionDiffMetricRow("余量 Crest", fmtCrest(report.slotA.crestDb), fmtCrest(report.slotB.crestDb))
                    EditionDiffMetricRow(
                        label = "0 dBFS 削波",
                        valA = "${report.slotA.clippedSamples} 点",
                        valB = "${report.slotB.clippedSamples} 点",
                        colorA = if (report.slotA.clippedSamples > 0L) DapColors.danger else DapColors.emerald,
                        colorB = if (report.slotB.clippedSamples > 0L) DapColors.danger else DapColors.emerald,
                    )
                    EditionDiffMetricRow("高频截止", fmtCut(report.slotA.cutoffFreqHz), fmtCut(report.slotB.cutoffFreqHz), showDivider = false)
                }
            }
        }

        else -> {
            Text(
                text = "可在「A/B 母带对比」面板选择两个版本发起声学量化对比",
                color = DapColors.textMuted,
                fontSize = 12.sp,
                modifier = Modifier.padding(vertical = 24.dp),
            )
        }
    }
}

@Composable
private fun CoaxialDualSpectrumCard(
    report: EditionDiffReport,
) {
    val goldColor = DapColors.gold
    val cyanColor = DapColors.cyan
    val gridColor = DapColors.borderSubtle
    val nyquistColor = DapColors.amber
    val dashEffect = remember { PathEffect.dashPathEffect(floatArrayOf(6f, 6f), 0f) }

    val binsA = report.alignedBinsA
    val binsB = report.alignedBinsB
    val maxKhz = (report.sharedMaxFreqHz / 1000f).coerceAtLeast(22.05f)
    val showNyquist22k = report.sharedMaxFreqHz > 24_000

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "48-Bin 同轴频谱叠绘 (0–${String.format(Locale.US, "%.1f", maxKhz)} kHz)",
                    color = DapColors.textPrimary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                Row(
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(8.dp)
                                .clip(RoundedCornerShape(2.dp))
                                .background(goldColor),
                        )
                        Text("A", color = goldColor, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                    }
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(8.dp)
                                .clip(RoundedCornerShape(2.dp))
                                .background(cyanColor),
                        )
                        Text("B", color = cyanColor, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }

            Canvas(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(148.dp),
            ) {
                val w = size.width
                val h = size.height
                val minDb = -120f
                val maxDb = 0f
                val spanDb = maxDb - minDb

                // Horizontal dBFS grid (-30, -60, -90 dBFS)
                for (step in 1..3) {
                    val y = h * (step / 4f)
                    drawLine(
                        color = gridColor,
                        start = Offset(0f, y),
                        end = Offset(w, y),
                        strokeWidth = 1f,
                    )
                }

                // 22.05 kHz RedBook Nyquist dashed reference line
                if (showNyquist22k) {
                    val x22 = ((22.05f / maxKhz).coerceIn(0f, 1f)) * w
                    drawLine(
                        color = nyquistColor.copy(alpha = 0.7f),
                        start = Offset(x22, 0f),
                        end = Offset(x22, h),
                        strokeWidth = 1.25f,
                        pathEffect = dashEffect,
                    )
                }

                fun drawCurve(bins: List<Float>, strokeColor: Color) {
                    val n = bins.size
                    if (n < 2) return
                    val stepX = w / (n - 1).toFloat()
                    val strokeW = 2.dp.toPx()
                    for (i in 0 until n - 1) {
                        val v0 = bins[i].coerceIn(minDb, maxDb)
                        val v1 = bins[i + 1].coerceIn(minDb, maxDb)
                        val y0 = h * (1f - (v0 - minDb) / spanDb)
                        val y1 = h * (1f - (v1 - minDb) / spanDb)
                        drawLine(
                            color = strokeColor,
                            start = Offset(i * stepX, y0),
                            end = Offset((i + 1) * stepX, y1),
                            strokeWidth = strokeW,
                        )
                    }
                }

                drawCurve(binsB, cyanColor.copy(alpha = 0.9f))
                drawCurve(binsA, goldColor)
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text("0 kHz", color = DapColors.textMuted, style = DapTypography.tabularClock.copy(fontSize = 10.sp))
                if (showNyquist22k) {
                    Text("22.05k 砖墙基准", color = DapColors.amber, style = DapTypography.tabularClock.copy(fontSize = 10.sp))
                }
                Text(
                    text = String.format(Locale.US, "%.1f kHz", maxKhz),
                    color = DapColors.textMuted,
                    style = DapTypography.tabularClock.copy(fontSize = 10.sp),
                )
            }
        }
    }
}

@Composable
private fun EditionDiffMetricRow(
    label: String,
    valA: String,
    valB: String,
    colorA: Color = DapColors.textPrimary,
    colorB: Color = DapColors.textPrimary,
    showDivider: Boolean = true,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 10.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = label,
            color = DapColors.textMuted,
            fontSize = 11.sp,
            modifier = Modifier.width(74.dp),
        )
        Text(
            text = valA,
            color = colorA,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Spacer(modifier = Modifier.width(6.dp))
        Text(
            text = valB,
            color = colorB,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
    if (showDivider) {
        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
    }
}

@Composable
private fun IntegrityVerifierTabContent(
    state: PurityUiState,
    onVerifyTrack: () -> Unit,
    onVerifyAlbum: () -> Unit,
    onCancelAlbum: () -> Unit,
) {
    val trackRep: TrackIntegrityReport? = state.trackIntegrityReport
    val albumRep: AlbumIntegrityReport? = state.albumIntegrityReport

    // Action row: Re-verify single track + Whole-album batch check
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Surface(
            onClick = onVerifyTrack,
            enabled = !state.trackIntegrityLoading && state.filePath.isNotBlank(),
            modifier = Modifier
                .weight(1f)
                .heightIn(min = 44.dp),
            shape = RoundedCornerShape(8.dp),
            color = DapColors.elevated,
            border = BorderStroke(0.75.dp, DapColors.border),
        ) {
            Box(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = if (state.trackIntegrityLoading) "校验中..." else "单曲 MD5 / CRC 校验",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                )
            }
        }
        if (state.albumId.isNotBlank()) {
            Surface(
                onClick = onVerifyAlbum,
                enabled = !state.albumIntegrityLoading,
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.goldMuted,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = if (state.albumIntegrityLoading) "体检中..." else "整专逐轨体检",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }
        }
    }

    if (!state.integrityError.isNullOrBlank()) {
        PurityErrorCard(error = state.integrityError)
    }

    if (state.trackIntegrityLoading) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, DapColors.border),
        ) {
            Row(
                modifier = Modifier.padding(14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(18.dp),
                    color = DapColors.gold,
                    strokeWidth = 2.dp,
                )
                Text(
                    text = "正在逐帧解码并比对无损流 MD5 与抓轨 CRC32...",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                )
            }
        }
    } else if (trackRep != null) {
        val statusTone = when (trackRep.status) {
            "md5_match", "verified" -> BadgeTone.EMERALD
            "clean_decode" -> BadgeTone.GOLD
            "md5_mismatch", "mismatch", "corrupt", "decode_error", "truncated" -> BadgeTone.DANGER
            else -> BadgeTone.NEUTRAL
        }
        val statusColor = when (statusTone) {
            BadgeTone.EMERALD -> DapColors.emerald
            BadgeTone.GOLD -> DapColors.gold
            BadgeTone.DANGER -> DapColors.danger
            else -> DapColors.textSecondary
        }
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, statusColor.copy(alpha = 0.45f)),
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
                        text = trackRep.verdict.ifBlank { trackRep.status },
                        color = statusColor,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    SpecBadgePill(
                        text = trackRep.container.ifBlank { "LOSSLESS" },
                        tone = statusTone,
                        compact = true,
                    )
                }

                if (trackRep.detail.isNotBlank()) {
                    Text(
                        text = trackRep.detail,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                    )
                }

                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                val frameLine = if (trackRep.declaredFrames > 0L) {
                    "${trackRep.decodedFrames} / ${trackRep.declaredFrames} 帧 · 损坏包 ${trackRep.corruptPackets}"
                } else {
                    "${trackRep.decodedFrames} 帧 · 损坏包 ${trackRep.corruptPackets}"
                }
                IntegrityKeyValueRow("解码帧数", frameLine)
                if (!trackRep.embeddedMd5.isNullOrBlank()) {
                    IntegrityKeyValueRow("头签名 MD5", trackRep.embeddedMd5)
                }
                if (!trackRep.computedMd5.isNullOrBlank()) {
                    IntegrityKeyValueRow("实测流 MD5", trackRep.computedMd5)
                }
                if (trackRep.computedCrc32.isNotBlank()) {
                    IntegrityKeyValueRow("PCM CRC32", trackRep.computedCrc32)
                }
                if (trackRep.computedCrc32NoNulls.isNotBlank()) {
                    IntegrityKeyValueRow("去静音 CRC", trackRep.computedCrc32NoNulls)
                }
                val ripLabel = trackRep.ripCrcLabel.ifBlank {
                    when (trackRep.ripCrcStatus) {
                        "match" -> "抓轨日志 CRC 吻合"
                        "mismatch" -> "抓轨日志 CRC 不一致"
                        else -> "未检测到同目录 EAC / XLD 抓轨日志"
                    }
                }
                val ripValue = if (!trackRep.expectedRipCrc.isNullOrBlank()) {
                    "$ripLabel (${trackRep.expectedRipCrc})"
                } else {
                    ripLabel
                }
                IntegrityKeyValueRow(
                    label = "抓轨日志",
                    value = ripValue,
                    valueColor = when (trackRep.ripCrcStatus) {
                        "match", "matched" -> DapColors.emerald
                        "mismatch" -> DapColors.danger
                        else -> DapColors.textSecondary
                    },
                )
            }
        }
    }

    // Whole-album integrity progress or report
    if (state.albumIntegrityLoading) {
        val done = state.albumIntegrityProgress.done
        val total = state.albumIntegrityProgress.total.coerceAtLeast(1)
        val frac = (done.toFloat() / total.toFloat()).coerceIn(0f, 1f)
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, DapColors.border),
        ) {
            Column(
                modifier = Modifier.padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "正在执行整专逐轨无损校验",
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "$done / ${state.albumIntegrityProgress.total}",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                    )
                }
                LinearProgressIndicator(
                    progress = { frac },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(5.dp)
                        .clip(RoundedCornerShape(3.dp)),
                    color = DapColors.gold,
                    trackColor = DapColors.elevated,
                )
                if (state.albumIntegrityProgress.currentTrack.isNotBlank()) {
                    Text(
                        text = state.albumIntegrityProgress.currentTrack,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                ) {
                    Surface(
                        onClick = onCancelAlbum,
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("取消", color = DapColors.amber, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                        }
                    }
                }
            }
        }
    } else if (albumRep != null) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.bg,
            border = BorderStroke(
                0.75.dp,
                if (albumRep.failedCount == 0) DapColors.emerald.copy(alpha = 0.45f) else DapColors.danger.copy(alpha = 0.55f),
            ),
        ) {
            Column(
                modifier = Modifier.padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = albumRep.albumTitle.ifBlank { "整专无损校验汇总" },
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Text(
                        text = "${albumRep.verifiedCount + albumRep.cleanDecodeCount}/${albumRep.totalTracks} 通过",
                        color = if (albumRep.failedCount == 0) DapColors.emerald else DapColors.danger,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                    )
                }
                Text(
                    text = "MD5 吻合 ${albumRep.verifiedCount} · 完整解码 ${albumRep.cleanDecodeCount} · 日志吻合 ${albumRep.ripCrcMatchedCount} · 异常 ${albumRep.failedCount}",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )
                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                albumRep.tracks.forEachIndexed { idx, row ->
                    val rowColor = when (row.status) {
                        "md5_match", "verified" -> DapColors.emerald
                        "clean_decode" -> DapColors.gold
                        "md5_mismatch", "mismatch", "corrupt", "decode_error", "truncated" -> DapColors.danger
                        else -> DapColors.textMuted
                    }
                    val badgeText = when (row.status) {
                        "md5_match", "verified" -> "MD5 通过"
                        "clean_decode" -> "解码无损"
                        "md5_mismatch", "mismatch" -> "MD5 异常"
                        "corrupt" -> "帧损坏"
                        "truncated" -> "帧截断"
                        "decode_error" -> "解码错误"
                        else -> row.status
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = String.format(Locale.US, "%02d %s", if (row.trackNo > 0) row.trackNo else idx + 1, row.title.ifBlank { extractPurityFileName(row.filePath) }),
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Text(
                            text = badgeText,
                            color = rowColor,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                        )
                    }
                    if (idx < albumRep.tracks.lastIndex) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                }
            }
        }
    }
}

@Composable
private fun IntegrityKeyValueRow(
    label: String,
    value: String,
    valueColor: Color = DapColors.textPrimary,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.Top,
    ) {
        Text(
            text = label,
            color = DapColors.textMuted,
            fontSize = 11.sp,
            modifier = Modifier.width(82.dp),
        )
        Text(
            text = value,
            color = valueColor,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
private fun AlbumDrViewerBody(
    state: PurityUiState,
    onStart: () -> Unit,
    onCancel: () -> Unit,
    onCopyReport: (String) -> Unit,
    onExportTxt: (AlbumDrReport) -> Unit,
) {
    val report = state.albumDrReport
    when {
        state.albumDrLoading -> {
            val done = state.albumDrProgress.done
            val total = state.albumDrProgress.total.coerceAtLeast(1)
            val frac = (done.toFloat() / total.toFloat()).coerceIn(0f, 1f)
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "正在执行整专声学测量",
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "$done / ${state.albumDrProgress.total}",
                            color = DapColors.gold,
                            fontSize = 12.sp,
                            style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                        )
                    }
                    LinearProgressIndicator(
                        progress = { frac },
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(5.dp)
                            .clip(RoundedCornerShape(3.dp)),
                        color = DapColors.gold,
                        trackColor = DapColors.elevated,
                    )
                    if (state.albumDrProgress.currentTrack.isNotBlank()) {
                        Text(
                            text = state.albumDrProgress.currentTrack,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End,
                    ) {
                        Surface(
                            onClick = onCancel,
                            modifier = Modifier.heightIn(min = 38.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text("取消", color = DapColors.amber, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                            }
                        }
                    }
                }
            }
        }

        !state.albumDrError.isNullOrBlank() -> {
            PurityErrorCard(error = state.albumDrError)
        }

        report != null -> {
            // Summary Header Card
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Text(
                            text = report.albumTitle.ifBlank { "整专动态范围档案" },
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "${report.scannedTracks} 轨 · 区间 DR${report.minDr} - DR${report.maxDr} · ${report.formatSummary}",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Spacer(modifier = Modifier.width(10.dp))
                    Column(horizontalAlignment = Alignment.End) {
                        Text(
                            text = if (report.officialAlbumDr > 0) "DR${report.officialAlbumDr}" else "--",
                            color = DapColors.gold,
                            fontSize = 18.sp,
                            fontWeight = FontWeight.Bold,
                            style = DapTypography.tabularClock.copy(fontSize = 18.sp),
                        )
                        Text(
                            text = "Album DR",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                        )
                    }
                }
            }

            // Tabular Per-Track DR / Peak / RMS / Effective Bit Depth Rows
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("曲目", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.weight(1f))
                        Text("DR", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.width(38.dp))
                        Text("Peak", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.width(54.dp))
                        Text("RMS", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.width(54.dp))
                        Text("位深", color = DapColors.textMuted, fontSize = 11.sp, modifier = Modifier.width(36.dp))
                    }
                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    report.tracks.forEachIndexed { idx, row ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = String.format(Locale.US, "%02d %s", row.trackNo, row.title),
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier
                                    .weight(1f)
                                    .padding(end = 6.dp),
                            )
                            Text(
                                text = row.drValue?.let { "DR$it" } ?: "--",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                modifier = Modifier.width(38.dp),
                            )
                            Text(
                                text = row.peakDbfs?.let { String.format(Locale.US, "%.1f", it) } ?: "--",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                modifier = Modifier.width(54.dp),
                            )
                            Text(
                                text = row.rmsDbfs?.let { String.format(Locale.US, "%.1f", it) } ?: "--",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                modifier = Modifier.width(54.dp),
                            )
                            Text(
                                text = if (row.effectiveBitDepth == 1) "1b" else if (row.effectiveBitDepth > 0) "${row.effectiveBitDepth}b" else "--",
                                color = DapColors.emerald,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                modifier = Modifier.width(36.dp),
                            )
                        }
                        if (idx < report.tracks.lastIndex) {
                            HorizontalDivider(
                                thickness = 0.5.dp,
                                color = DapColors.borderSubtle,
                                modifier = Modifier.padding(horizontal = 10.dp),
                            )
                        }
                    }
                }
            }

            // Copy & Export DR_Report.txt Actions
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Surface(
                    onClick = { onCopyReport(report.reportText) },
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 42.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.elevated,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.ContentCopy,
                            contentDescription = null,
                            tint = DapColors.textPrimary,
                            modifier = Modifier.size(14.dp),
                        )
                        Text("复制报告", color = DapColors.textPrimary, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                    }
                }
                Surface(
                    onClick = { onExportTxt(report) },
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 42.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.goldMuted,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Save,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(14.dp),
                        )
                        Text("导出 DR_Report.txt", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }
            if (!state.albumDrExportedPath.isNullOrBlank()) {
                Text(
                    text = "已保存：${state.albumDrExportedPath}",
                    color = DapColors.emerald,
                    fontSize = 11.sp,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        else -> {
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        text = if (state.albumId.isNotBlank()) "点击开始整专动态范围（Album DR）测量" else "请从本地专辑菜单进入整专声学测量",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                    )
                    if (state.albumId.isNotBlank()) {
                        Surface(
                            onClick = onStart,
                            modifier = Modifier.heightIn(min = 42.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = DapColors.gold,
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 18.dp, vertical = 8.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text("开始整专测量", color = DapColors.onGold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun RipLogViewerBody(
    loading: Boolean,
    logs: List<RipLogEntry>,
    selectedIndex: Int,
    onSelectIndex: (Int) -> Unit,
) {
    if (loading) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 28.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            CircularProgressIndicator(
                modifier = Modifier.size(24.dp),
                color = DapColors.gold,
                strokeWidth = 2.dp,
            )
            Text("正在扫描并解码专辑目录 .log 抓轨日志...", color = DapColors.textSecondary, fontSize = 12.sp)
        }
        return
    }

    if (logs.isEmpty()) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 28.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.Description,
                contentDescription = null,
                tint = DapColors.textMuted,
                modifier = Modifier.size(28.dp),
            )
            Text(
                text = "当前专辑目录未发现 .log 抓轨日志",
                color = DapColors.textSecondary,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
            )
            Text(
                text = "支持自动识别 EAC / XLD / CUERipper 的 UTF-16、UTF-8、GB18030 与 Shift-JIS 日志文件",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                lineHeight = 16.sp,
            )
        }
        return
    }

    if (logs.size > 1) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            logs.forEachIndexed { idx, entry ->
                val active = idx == selectedIndex
                Surface(
                    onClick = { onSelectIndex(idx) },
                    shape = RoundedCornerShape(7.dp),
                    color = if (active) DapColors.goldMuted else DapColors.elevated,
                    border = BorderStroke(
                        0.75.dp,
                        if (active) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                    ),
                ) {
                    Text(
                        text = entry.fileName,
                        color = if (active) DapColors.gold else DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                        maxLines = 1,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }
        }
    }

    val current = logs[selectedIndex]
    val kbText = String.format(Locale.US, "%.1f KB", current.sizeBytes / 1024.0)
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            text = current.fileName,
            color = DapColors.textPrimary,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Spacer(Modifier.width(8.dp))
        Text(
            text = "${current.ripper} · ${current.encoding} · $kbText",
            color = DapColors.gold,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            maxLines = 1,
        )
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(10.dp),
        ) {
            Text(
                text = current.content,
                color = DapColors.textPrimary,
                fontSize = 11.sp,
                lineHeight = 16.sp,
                fontFamily = FontFamily.Monospace,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

@Composable
private fun PurityLoadingState() {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        CircularProgressIndicator(
            modifier = Modifier.size(26.dp),
            color = DapColors.gold,
            strokeWidth = 2.5.dp,
        )
        Text(
            text = "正在分析有效位深、动态电平与高频频谱...",
            color = DapColors.textSecondary,
            fontSize = 12.sp,
        )
    }
}

@Composable
private fun PurityErrorCard(error: String) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.dangerMuted,
        border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.5f)),
    ) {
        Row(
            modifier = Modifier.padding(12.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.Top,
        ) {
            Icon(
                imageVector = Icons.Rounded.ErrorOutline,
                contentDescription = null,
                tint = DapColors.danger,
                modifier = Modifier.size(18.dp),
            )
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "音源分析失败",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = localizePurityError(error),
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    lineHeight = 16.sp,
                )
            }
        }
    }
}

@Composable
private fun PurityReportBody(report: MasterPurityReport) {
    val isDsd = isDsdReport(report)
    val fakeKind = detectFakeSourceKind(report, isDsd)
    val isRedBook16 = isRedBook16Bit44k(report, isDsd)
    val verdictStyle = resolvePurityVerdictStyle(report.purityVerdict, fakeKind, isDsd, isRedBook16)
    val cutoffKhz = report.ultrasonicSpectrum?.resolvedCutoffKhz?.takeIf { it.isFinite() && it > 0.0 }
    val cutoffText = cutoffKhz?.let { String.format(Locale.US, "%.1f kHz", it) } ?: "--"

    val rawLabel = report.purityLabel.trim()
    val badgeText = when {
        fakeKind == FakeSourceKind.LOSSY_16K_CLIFF && isDsd -> "16kHz MP3 断崖假 DSD"
        fakeKind == FakeSourceKind.CD_22K_UPSAMPLE && isDsd -> "22.05kHz CD 升频假 DSD"
        fakeKind == FakeSourceKind.LOSSY_16K_CLIFF -> "疑似有损转码"
        fakeKind == FakeSourceKind.CD_22K_UPSAMPLE -> "疑似升频伪高解析"
        report.purityVerdict == "standardLossless" && isRedBook16 -> RED_BOOK_16_LABEL
        rawLabel.isNotEmpty() -> localizePurityLabel(rawLabel, report.purityVerdict, isDsd)
        else -> verdictStyle.badgeFallback
    }
    val isPadded = !isDsd &&
        report.containerBitDepth > 0 &&
        report.effectiveBitDepth in 1 until report.containerBitDepth

    // 1. Purity Verdict Banner (never green PASS when fake upsample / lossy cliff detected)
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = verdictStyle.bgColor,
        border = BorderStroke(0.75.dp, verdictStyle.borderColor),
    ) {
        Column(
            modifier = Modifier.padding(11.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    Icon(
                        imageVector = verdictStyle.icon,
                        contentDescription = null,
                        tint = verdictStyle.accentColor,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = badgeText,
                        color = verdictStyle.accentColor,
                        fontSize = 13.sp,
                        lineHeight = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                val fmtTag = buildFormatTag(report, isDsd)
                if (fmtTag.isNotEmpty()) {
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = fmtTag,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        maxLines = 1,
                    )
                }
            }

            if (isPadded) {
                Text(
                    text = "容器声明 ${report.containerBitDepth}-bit，抽样低位为零填充，实测有效位深为 ${report.effectiveBitDepth}-bit。",
                    color = DapColors.amber,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }

    // 1b. Dedicated Fake-Upsampled DSD / Lossy Brickwall Warning Banner
    if (fakeKind != FakeSourceKind.NONE) {
        val isLossyCliff = fakeKind == FakeSourceKind.LOSSY_16K_CLIFF
        val bannerBg = if (isLossyCliff) DapColors.dangerMuted else DapColors.amberMuted
        val bannerBorder = if (isLossyCliff) DapColors.danger.copy(alpha = 0.55f) else DapColors.amber.copy(alpha = 0.55f)
        val bannerAccent = if (isLossyCliff) DapColors.danger else DapColors.amber
        val bannerTitle = when {
            isDsd && isLossyCliff -> "警告：检测到 16kHz MP3 断崖假 DSD"
            isDsd && !isLossyCliff -> "警告：检测到 22.05kHz CD 升频假 DSD"
            isLossyCliff -> "警告：检测到有损高频截断转封装"
            else -> "警告：检测到 22.05kHz CD 升频特征"
        }
        val bannerDetail = when {
            isDsd && isLossyCliff -> "经低通解调与高频频谱实测，该 DSD 音轨在约 $cutoffText 处出现陡峭截止，高频能量骤降，疑似 MP3/AAC 有损源二次重调制为假 DSD。"
            isDsd && !isLossyCliff -> "经低通解调与高频频谱实测，该 DSD 音轨在 22.05 kHz 附近（约 $cutoffText）存在明显高频截止凹陷，疑似 44.1 kHz 标准 CD 升频重调制为假 DSD。"
            isLossyCliff -> "可听频段在约 $cutoffText 处出现陡峭高频截断，疑似有损压缩源转封装为无损容器。"
            else -> "22.05 kHz 以上超声能量骤降至底噪（截断约 $cutoffText），符合标准 CD 升频重采样特征。"
        }

        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
            color = bannerBg,
            border = BorderStroke(1.dp, bannerBorder),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 11.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.Top,
            ) {
                Icon(
                    imageVector = if (isLossyCliff) Icons.Rounded.ErrorOutline else Icons.Rounded.WarningAmber,
                    contentDescription = null,
                    tint = bannerAccent,
                    modifier = Modifier.size(18.dp),
                )
                Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Text(
                        text = bannerTitle,
                        color = bannerAccent,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    Text(
                        text = bannerDetail,
                        color = DapColors.textPrimary,
                        fontSize = 11.sp,
                        lineHeight = 16.sp,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }
        }
    }

    // 2. 6-Cell Tabular Telemetry Grid (2 cols x 3 rows) — real DR / Peak / RMS for BOTH PCM & DSD
    val bitDepthValue = when {
        isDsd -> "1-bit DSD"
        report.containerBitDepth > 0 || report.effectiveBitDepth > 0 ->
            "${report.containerBitDepth}-bit / ${report.effectiveBitDepth}-bit"
        else -> "--"
    }
    val rateChannelsValue = "${formatSampleRateLabel(report.sampleRate)} · ${if (report.channels > 0) "${report.channels}ch" else "--"}"

    val drVal = report.dynamicRangeDr
    val drValue = drVal?.let { "DR$it" } ?: "暂无"
    val drColor = when {
        drVal == null -> DapColors.textMuted
        drVal >= 11 -> DapColors.emerald
        drVal <= 7 -> DapColors.amber
        else -> DapColors.textPrimary
    }

    val peakFinite = report.peakDbfs?.takeIf { it.isFinite() }
    val peakValue = peakFinite?.let { String.format(Locale.US, "%.2f dBFS", it) } ?: "暂无"
    val peakColor = when {
        peakFinite == null -> DapColors.textMuted
        peakFinite >= -0.05 -> DapColors.amber
        else -> DapColors.textPrimary
    }

    val rmsFinite = report.rmsDbfs?.takeIf { it.isFinite() }
    val rmsValue = rmsFinite?.let { String.format(Locale.US, "%.2f dBFS", it) } ?: "暂无"
    val rmsColor = if (rmsFinite != null) DapColors.textPrimary else DapColors.textMuted

    val clippedCount = report.clippedSamples.coerceAtLeast(0L)
    val clippedValue = String.format(Locale.US, "%,d 采样", clippedCount)
    val clippedColor = if (clippedCount == 0L) DapColors.emerald else DapColors.amber

    Column(verticalArrangement = Arrangement.spacedBy(7.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            TelemetryMetricCell(
                label = if (isDsd) "调制位深" else "容器 / 有效位深",
                value = bitDepthValue,
                valueColor = if (isPadded) DapColors.amber else DapColors.textPrimary,
                highlightBorder = isPadded,
                modifier = Modifier.weight(1f),
            )
            TelemetryMetricCell(
                label = "采样率 · 声道",
                value = rateChannelsValue,
                valueColor = DapColors.textPrimary,
                modifier = Modifier.weight(1f),
            )
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            TelemetryMetricCell(
                label = "动态范围",
                value = drValue,
                valueColor = drColor,
                modifier = Modifier.weight(1f),
            )
            TelemetryMetricCell(
                label = "峰值电平",
                value = peakValue,
                valueColor = peakColor,
                modifier = Modifier.weight(1f),
            )
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            TelemetryMetricCell(
                label = "平均响度",
                value = rmsValue,
                valueColor = rmsColor,
                modifier = Modifier.weight(1f),
            )
            TelemetryMetricCell(
                label = "削波采样",
                value = clippedValue,
                valueColor = clippedColor,
                modifier = Modifier.weight(1f),
            )
        }
    }

    // 3. Welch FFT Ultrasonic Spectrum Chart (0..48 kHz PCM / 0..88.2 or 96 kHz DSD)
    report.ultrasonicSpectrum?.let { spectrum ->
        UltrasonicSpectrumChartCard(
            spectrum = spectrum,
            isDsd = isDsd,
            fakeKind = fakeKind,
        )
    }

    // 4. File Integrity Status Strip
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(
                        imageVector = if (report.integrityOk) Icons.Rounded.CheckCircle else Icons.Rounded.WarningAmber,
                        contentDescription = null,
                        tint = if (report.integrityOk) DapColors.emerald else DapColors.danger,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = localizeIntegrityDetail(report.integrityDetail, report.integrityOk),
                        color = if (report.integrityOk) DapColors.textPrimary else DapColors.danger,
                        fontSize = 11.sp,
                        lineHeight = 15.sp,
                    )
                }
                if (report.totalFrames > 0L) {
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = String.format(Locale.US, "%,d 帧", report.totalFrames),
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularClock,
                    )
                }
            }
            if (report.filePath.isNotBlank()) {
                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.MusicNote,
                        contentDescription = null,
                        tint = DapColors.textMuted,
                        modifier = Modifier.size(13.dp),
                    )
                    Text(
                        text = report.filePath,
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
}

@Composable
private fun TelemetryMetricCell(
    label: String,
    value: String,
    valueColor: Color,
    modifier: Modifier = Modifier,
    highlightBorder: Boolean = false,
) {
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(9.dp),
        color = DapColors.elevated,
        border = if (highlightBorder) {
            BorderStroke(0.75.dp, DapColors.amber.copy(alpha = 0.45f))
        } else {
            null
        },
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                text = label,
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = value,
                color = valueColor,
                style = DapTypography.tabularMetric.copy(fontSize = 13.sp),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun UltrasonicSpectrumChartCard(
    spectrum: UltrasonicSpectrumReport,
    isDsd: Boolean,
    fakeKind: FakeSourceKind,
) {
    val spectrumTone = resolveSpectrumVerdictTone(spectrum.verdict, fakeKind, isDsd)
    val cutoffKhz = spectrum.resolvedCutoffKhz
    val isLowFreqNarrowband = fakeKind == FakeSourceKind.NONE && (
        spectrum.verdict == "narrowbandSignal" ||
            spectrum.verdictLabel.contains("低频") ||
            spectrum.verdictLabel.contains("窄带") ||
            (cutoffKhz != null && cutoffKhz > 0.0 && cutoffKhz < 8.0)
        )
    val verdictLabel = when {
        fakeKind == FakeSourceKind.LOSSY_16K_CLIFF && isDsd -> "16kHz 断崖假 DSD"
        fakeKind == FakeSourceKind.CD_22K_UPSAMPLE && isDsd -> "22.05k 升频假 DSD"
        fakeKind == FakeSourceKind.LOSSY_16K_CLIFF -> "疑似有损截断"
        fakeKind == FakeSourceKind.CD_22K_UPSAMPLE -> "疑似升频伪高解析"
        isLowFreqNarrowband -> "低频窄带信号"
        spectrum.verdict == "nativeHiRes" -> "高解析度超声延伸"
        spectrum.verdict == "dsdNative1Bit" -> "1-bit DSD 原生"
        spectrum.verdict == "redBook44k" -> "标准 CD 无损带宽"
        spectrum.verdict == "suspectedUpsample" -> "疑似升频伪高解析"
        spectrum.verdict == "lossyTranscode" -> "疑似有损截断"
        spectrum.verdictLabel.isNotBlank() -> spectrum.verdictLabel
            .trim()
            .substringBefore("（")
            .substringBefore("(")
            .trim()
            .ifEmpty { spectrumTone.fallbackLabel }
        else -> spectrumTone.fallbackLabel
    }

    // Do NOT clamp DSD Nyquist (88.2 / 96 kHz) down to 48 kHz!
    val maxFreqHz = when {
        spectrum.maxFreqHz > 0 -> spectrum.maxFreqHz.toFloat()
        spectrum.nyquistHz > 0 -> spectrum.nyquistHz.toFloat()
        isDsd -> 88_200f
        else -> 48_000f
    }
    val maxKhzText = formatKhzTick(maxFreqHz)
    val bins = spectrum.binsDbfs
    val cutoffText = cutoffKhz?.takeIf { it.isFinite() && it > 0.0 }
        ?.let { String.format(Locale.US, "%.1f kHz", it) }
        ?: "--"
    val audibleText = if (spectrum.audibleBandMeanDbfs.isFinite()) {
        String.format(Locale.US, "%.1f dBFS", spectrum.audibleBandMeanDbfs)
    } else {
        "--"
    }
    val ultrasonicMean = spectrum.resolvedUltrasonicDbfs?.takeIf { it.isFinite() }
    val ultrasonicText = when {
        ultrasonicMean != null -> String.format(Locale.US, "%.1f dBFS", ultrasonicMean)
        isDsd -> "暂无"
        else -> "--"
    }
    val ultrasonicRangeLabel = if (maxFreqHz > 24_000f) "超声(22-${maxKhzText}k)" else "高频(18-${maxKhzText}k)"

    val goldColor = DapColors.gold
    val emeraldColor = DapColors.emerald
    val amberColor = DapColors.amber
    val dangerColor = DapColors.danger
    val mutedColor = DapColors.textMuted
    val markerRingColor = DapColors.textPrimary
    val guideColor = DapColors.border
    val baselineColor = DapColors.textMuted.copy(alpha = 0.45f)

    val chartTitle = "频谱分布"

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.bg,
        border = BorderStroke(
            0.75.dp,
            when (fakeKind) {
                FakeSourceKind.LOSSY_16K_CLIFF -> DapColors.danger.copy(alpha = 0.45f)
                FakeSourceKind.CD_22K_UPSAMPLE -> DapColors.amber.copy(alpha = 0.45f)
                FakeSourceKind.NONE -> DapColors.border
            },
        ),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Header: concise title + at most 1 core conclusion label (zero vertical capsule stacking)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ShowChart,
                        contentDescription = null,
                        tint = if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) DapColors.danger else DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = chartTitle,
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
                Spacer(modifier = Modifier.width(6.dp))
                SpecBadgePill(
                    text = verdictLabel,
                    tone = spectrumTone.badgeTone,
                    compact = true,
                )
            }

            // Concise cutoff frequency & frequency span readout (zero stacked capsule)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = if (isLowFreqNarrowband) "有效带宽上限" else "高频延伸",
                        color = DapColors.textMuted,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                        maxLines = 1,
                    )
                    Text(
                        text = cutoffText,
                        color = when (fakeKind) {
                            FakeSourceKind.LOSSY_16K_CLIFF -> DapColors.danger
                            FakeSourceKind.CD_22K_UPSAMPLE -> DapColors.amber
                            FakeSourceKind.NONE -> DapColors.textPrimary
                        },
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp, fontWeight = FontWeight.SemiBold),
                        maxLines = 1,
                    )
                    if (isLowFreqNarrowband) {
                        Text(
                            text = "（基频或低频信号）",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                Text(
                    text = "0–${maxKhzText} kHz",
                    color = DapColors.textMuted,
                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    maxLines = 1,
                )
            }

            // Real Welch FFT Bar Chart (flattened without nested inner bordered Surface)
            if (bins.isNotEmpty()) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(DapColors.surface)
                        .padding(horizontal = 8.dp, vertical = 7.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(118.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        // Y-Axis dBFS labels
                        Column(
                            modifier = Modifier
                                .width(40.dp)
                                .fillMaxHeight()
                                .padding(vertical = 2.dp),
                            verticalArrangement = Arrangement.SpaceBetween,
                            horizontalAlignment = Alignment.End,
                        ) {
                            Text("0dB", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            Text("-30", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            Text("-60", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            Text("-90", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                        }

                        Spacer(modifier = Modifier.width(6.dp))

                        // Zero-Blur Spectrum Canvas
                        Canvas(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight(),
                        ) {
                            val chartW = size.width
                            val chartH = size.height
                            if (chartW <= 0f || chartH <= 0f) return@Canvas

                            fun dbToY(db: Float): Float {
                                val clamped = db.coerceIn(SPECTRUM_MIN_DB, SPECTRUM_MAX_DB)
                                val norm = (clamped - SPECTRUM_MIN_DB) / (SPECTRUM_MAX_DB - SPECTRUM_MIN_DB)
                                return chartH * (1f - norm)
                            }

                            val guides = floatArrayOf(-30f, -60f, -90f)
                            for (g in guides) {
                                val y = dbToY(g)
                                drawLine(
                                    color = guideColor,
                                    start = Offset(0f, y),
                                    end = Offset(chartW, y),
                                    strokeWidth = 1f,
                                )
                            }

                            drawLine(
                                color = baselineColor,
                                start = Offset(0f, chartH - 0.5f),
                                end = Offset(chartW, chartH - 0.5f),
                                strokeWidth = 1f,
                            )

                            val count = bins.size
                            val slotW = chartW / count.toFloat()
                            val gap = (slotW * 0.24f).coerceIn(0.8f, 2.2f)
                            val barW = (slotW - gap).coerceAtLeast(1.2f)
                            val ultrasonicColor = when {
                                fakeKind == FakeSourceKind.LOSSY_16K_CLIFF -> dangerColor
                                fakeKind == FakeSourceKind.CD_22K_UPSAMPLE -> amberColor
                                spectrum.verdict == "nativeHiRes" || spectrum.verdict == "dsdNative1Bit" -> emeraldColor
                                spectrum.verdict == "redBook44k" -> emeraldColor.copy(alpha = 0.6f)
                                else -> mutedColor
                            }

                            for (i in 0 until count) {
                                val rawDb = bins[i].let { if (it.isFinite()) it.toFloat() else SPECTRUM_MIN_DB }
                                val centerHz = ((i + 0.5f) / count.toFloat()) * maxFreqHz
                                val isUltrasonic = centerHz > REDBOOK_NYQUIST_HZ
                                val topY = dbToY(rawDb)
                                val barH = (chartH - topY).coerceAtLeast(1.5f)
                                val x = i * slotW + gap * 0.5f
                                drawRoundRect(
                                    color = if (isUltrasonic) ultrasonicColor else goldColor,
                                    alpha = if (isUltrasonic) 0.88f else 0.82f,
                                    topLeft = Offset(x, chartH - barH),
                                    size = Size(barW, barH),
                                    cornerRadius = CornerRadius(1.5f, 1.5f),
                                )
                            }

                            // Dashed Red 16 kHz Lossy Cliff Reference Line when relevant
                            if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF && maxFreqHz > 18_000f) {
                                val cliffX = ((LOSSY_CLIFF_HZ / maxFreqHz).coerceIn(0f, 1f)) * chartW
                                drawLine(
                                    color = dangerColor,
                                    start = Offset(cliffX, 0f),
                                    end = Offset(cliffX, chartH),
                                    strokeWidth = 1.6.dp.toPx(),
                                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(6f, 4f), 0f),
                                )
                            }

                            // Dashed Amber 22.05 kHz Nyquist Reference Line
                            if (maxFreqHz > 23_000f) {
                                val rbX = ((REDBOOK_NYQUIST_HZ / maxFreqHz).coerceIn(0f, 1f)) * chartW
                                drawLine(
                                    color = amberColor,
                                    start = Offset(rbX, 0f),
                                    end = Offset(rbX, chartH),
                                    strokeWidth = 1.5.dp.toPx(),
                                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(8f, 5f), 0f),
                                )
                            }

                            // Optional f_cut Marker Dot on Top Edge
                            if (cutoffKhz != null && cutoffKhz > 0.0) {
                                val cutX = (((cutoffKhz * 1000.0).toFloat() / maxFreqHz).coerceIn(0f, 1f)) * chartW
                                val dotColor = when {
                                    fakeKind == FakeSourceKind.LOSSY_16K_CLIFF -> dangerColor
                                    fakeKind == FakeSourceKind.CD_22K_UPSAMPLE -> amberColor
                                    spectrum.verdict == "nativeHiRes" ||
                                        spectrum.verdict == "dsdNative1Bit" ||
                                        spectrum.verdict == "redBook44k" -> emeraldColor
                                    else -> amberColor
                                }
                                drawCircle(
                                    color = markerRingColor,
                                    radius = 3.dp.toPx(),
                                    center = Offset(cutX, 4.dp.toPx()),
                                )
                                drawCircle(
                                    color = dotColor,
                                    radius = 2.dp.toPx(),
                                    center = Offset(cutX, 4.dp.toPx()),
                                )
                            }
                        }
                    }

                    // Dynamic X-Axis Frequency Ticks (0..48 kHz PCM & 0..88.2/96 kHz DSD)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 46.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text("0k", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                        when {
                            maxFreqHz >= 75_000f -> {
                                Text(
                                    text = "16k",
                                    color = if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) DapColors.danger else DapColors.textMuted,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                )
                                Text("22.05k", color = DapColors.amber, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                                val midTick = if (abs(maxFreqHz - 88_200f) < 2_000f) "44.1k" else "48k"
                                Text(midTick, color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            }
                            maxFreqHz > 24_000f -> {
                                Text(
                                    text = if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) "16k" else "12k",
                                    color = if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) DapColors.danger else DapColors.textMuted,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                )
                                Text("22.05k", color = DapColors.amber, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                                Text("36k", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            }
                            else -> {
                                Text("11k", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                            }
                        }
                        Text("${maxKhzText}k", color = DapColors.textMuted, style = DapTypography.tabularSpec.copy(fontSize = 11.sp))
                    }
                }
            } else {
                Text(
                    text = if (isDsd) {
                        "当前 DSD 音轨暂未生成解调频谱数据（上限 ${maxKhzText} kHz）。"
                    } else {
                        "当前音轨暂未生成高频频谱数据。"
                    },
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    lineHeight = 16.sp,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    modifier = Modifier.padding(horizontal = 4.dp, vertical = 6.dp),
                )
            }

            // Mean Energy Row
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "可听(1-18k): $audibleText",
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "$ultrasonicRangeLabel: $ultrasonicText",
                    color = spectrumTone.accentColor,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                )
            }

            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

            // Objective Conclusion (clean unbordered row)
            Text(
                text = resolveObjectiveSpectrumConclusion(
                    verdict = spectrum.verdict,
                    cutoffText = cutoffText,
                    maxKhzText = maxKhzText,
                    isDsd = isDsd,
                    fakeKind = fakeKind,
                    isLowFreqNarrowband = isLowFreqNarrowband,
                ),
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 16.sp,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

private data class PurityVerdictStyle(
    val badgeTone: BadgeTone,
    val badgeFallback: String,
    val bgColor: Color,
    val borderColor: Color,
    val accentColor: Color,
    val icon: ImageVector,
)

private fun isDsdReport(report: MasterPurityReport): Boolean {
    val fmt = report.format.trim().uppercase(Locale.US)
    return report.sampleRate >= 2_800_000 ||
        fmt.contains("DSD") ||
        fmt.contains("DSF") ||
        fmt.contains("DFF") ||
        fmt.contains("ISO") ||
        report.purityVerdict.equals("dsd1Bit", ignoreCase = true) ||
        report.ultrasonicSpectrum?.verdict?.contains("dsd", ignoreCase = true) == true
}

private fun buildFormatTag(report: MasterPurityReport, isDsd: Boolean): String {
    val fmt = report.format.trim().uppercase(Locale.US)
    if (isDsd) {
        val tier = when {
            report.sampleRate >= 22_000_000 -> "DSD512"
            report.sampleRate >= 11_000_000 -> "DSD256"
            report.sampleRate >= 5_600_000 -> "DSD128"
            else -> "DSD64"
        }
        return if (fmt.isNotEmpty() && !fmt.contains(tier)) "$fmt · $tier" else tier
    }
    return fmt
}

private const val RED_BOOK_16_LABEL = "16-bit 标准 CD 无损"

/** Genuine Red Book PCM: 16-bit container (or measured 16-bit) at exactly 44.1 kHz. */
private fun isRedBook16Bit44k(report: MasterPurityReport, isDsd: Boolean): Boolean {
    if (isDsd || report.sampleRate != 44_100) return false
    return report.containerBitDepth == 16 ||
        (report.containerBitDepth <= 0 && report.effectiveBitDepth == 16)
}

/**
 * Fake-source detection.
 *
 * PCM: only explicit `lossyTranscode` / `suspectedUpsample` verdicts (spectrum or purity) raise a
 * warning. Clean spectrum verdicts (`redBook44k`, `nativeHiRes`, `dsdNative1Bit`) always return NONE,
 * and localized/Chinese labels are never substring-matched for PCM ("标准 CD 无损 22.05 kHz" is NOT a fake).
 *
 * DSD: keeps the cutoff-based logic (a 1-bit stream whose demodulated spectrum stops at ~16 kHz or
 * ~22.05 kHz is a re-modulated lossy / CD source), including when the spectrum verdict is `redBook44k`.
 */
private fun detectFakeSourceKind(report: MasterPurityReport, isDsd: Boolean): FakeSourceKind {
    val spec = report.ultrasonicSpectrum
    val spectrumVerdict = spec?.verdict?.trim().orEmpty()
    when (spectrumVerdict) {
        "dsdNative1Bit", "nativeHiRes", "narrowbandSignal" -> return FakeSourceKind.NONE
        "lossyTranscode" -> return FakeSourceKind.LOSSY_16K_CLIFF
        "suspectedUpsample" -> return FakeSourceKind.CD_22K_UPSAMPLE
        "redBook44k" -> if (!isDsd) return FakeSourceKind.NONE
    }
    when (report.purityVerdict.trim()) {
        "lossyTranscode" -> return FakeSourceKind.LOSSY_16K_CLIFF
        "suspectedUpsample" -> return FakeSourceKind.CD_22K_UPSAMPLE
    }

    if (!isDsd) {
        // PCM without an explicit fake verdict: never infer a fake from label text.
        return FakeSourceKind.NONE
    }

    // ---- DSD-only heuristics (unchanged semantics) ----
    val pv = report.purityVerdict.lowercase(Locale.US)
    val pl = report.purityLabel.lowercase(Locale.US)
    val sv = spectrumVerdict.lowercase(Locale.US)
    val sl = spec?.verdictLabel.orEmpty().lowercase(Locale.US)
    val combined = "$pv $pl $sv $sl"
    val cutoffKhz = spec?.resolvedCutoffKhz?.takeIf { it.isFinite() && it > 0.0 }

    val mentionsLossy16k = sv.contains("lossy") ||
        pv.contains("fake") && pv.contains("16") ||
        sv.contains("16k") ||
        sv.contains("mp3") ||
        combined.contains("16k") ||
        combined.contains("mp3") ||
        combined.contains("断崖")

    if (mentionsLossy16k || (cutoffKhz != null && cutoffKhz <= 17.5)) {
        return FakeSourceKind.LOSSY_16K_CLIFF
    }

    val mentionsUpsample22k = sv.contains("upsample") ||
        sv.contains("fake") ||
        pv.contains("upsample") ||
        pv.contains("fake") ||
        sv == "redbook44k" ||
        combined.contains("升频") ||
        combined.contains("假 dsd") ||
        combined.contains("假dsd") ||
        combined.contains("伪 dsd") ||
        combined.contains("伪dsd") ||
        combined.contains("22.05")

    if (mentionsUpsample22k || (cutoffKhz != null && cutoffKhz in 17.5..24.5)) {
        return FakeSourceKind.CD_22K_UPSAMPLE
    }

    return FakeSourceKind.NONE
}

@Composable
private fun resolvePurityVerdictStyle(
    verdict: String,
    fakeKind: FakeSourceKind,
    isDsd: Boolean,
    isRedBook16: Boolean = false,
): PurityVerdictStyle {
    // Hard guard: fake upsampled DSD or lossy brickwall NEVER gets green PASS badge!
    if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) {
        return PurityVerdictStyle(
            badgeTone = BadgeTone.DANGER,
            badgeFallback = if (isDsd) "16kHz MP3 断崖假 DSD" else "疑似有损转码",
            bgColor = DapColors.dangerMuted,
            borderColor = DapColors.danger.copy(alpha = 0.55f),
            accentColor = DapColors.danger,
            icon = Icons.Rounded.ErrorOutline,
        )
    }
    if (fakeKind == FakeSourceKind.CD_22K_UPSAMPLE) {
        return PurityVerdictStyle(
            badgeTone = BadgeTone.AMBER,
            badgeFallback = if (isDsd) "22.05kHz CD 升频假 DSD" else "疑似升频伪高解析",
            bgColor = DapColors.amberMuted,
            borderColor = DapColors.amber.copy(alpha = 0.55f),
            accentColor = DapColors.amber,
            icon = Icons.Rounded.WarningAmber,
        )
    }

    return when (verdict) {
        "trueMaster" -> PurityVerdictStyle(
            badgeTone = BadgeTone.EMERALD,
            badgeFallback = "高解析度无损",
            bgColor = DapColors.emeraldMuted,
            borderColor = DapColors.emerald.copy(alpha = 0.4f),
            accentColor = DapColors.emerald,
            icon = Icons.Rounded.CheckCircle,
        )
        "dsd1Bit" -> PurityVerdictStyle(
            badgeTone = BadgeTone.EMERALD,
            badgeFallback = "1-bit DSD 原生",
            bgColor = DapColors.emeraldMuted,
            borderColor = DapColors.emerald.copy(alpha = 0.4f),
            accentColor = DapColors.emerald,
            icon = Icons.Rounded.CheckCircle,
        )
        "standardLossless" -> if (isRedBook16) {
            PurityVerdictStyle(
                badgeTone = BadgeTone.EMERALD,
                badgeFallback = RED_BOOK_16_LABEL,
                bgColor = DapColors.emeraldMuted,
                borderColor = DapColors.emerald.copy(alpha = 0.4f),
                accentColor = DapColors.emerald,
                icon = Icons.Rounded.CheckCircle,
            )
        } else PurityVerdictStyle(
            badgeTone = BadgeTone.CYAN,
            badgeFallback = "标准无损",
            bgColor = DapColors.cyanMuted,
            borderColor = DapColors.cyan.copy(alpha = 0.35f),
            accentColor = DapColors.cyan,
            icon = Icons.Rounded.CheckCircle,
        )
        "paddedContainer" -> PurityVerdictStyle(
            badgeTone = BadgeTone.AMBER,
            badgeFallback = "低位零填充容器",
            bgColor = DapColors.amberMuted,
            borderColor = DapColors.amber.copy(alpha = 0.45f),
            accentColor = DapColors.amber,
            icon = Icons.Rounded.WarningAmber,
        )
        "suspectedUpsample" -> PurityVerdictStyle(
            badgeTone = BadgeTone.AMBER,
            badgeFallback = if (isDsd) "22.05kHz CD 升频假 DSD" else "疑似升频伪高解析",
            bgColor = DapColors.amberMuted,
            borderColor = DapColors.amber.copy(alpha = 0.55f),
            accentColor = DapColors.amber,
            icon = Icons.Rounded.WarningAmber,
        )
        "corrupted" -> PurityVerdictStyle(
            badgeTone = BadgeTone.DANGER,
            badgeFallback = "无损流损坏",
            bgColor = DapColors.dangerMuted,
            borderColor = DapColors.danger.copy(alpha = 0.45f),
            accentColor = DapColors.danger,
            icon = Icons.Rounded.ErrorOutline,
        )
        else -> PurityVerdictStyle(
            badgeTone = BadgeTone.NEUTRAL,
            badgeFallback = "有损压缩",
            bgColor = DapColors.elevated,
            borderColor = DapColors.border,
            accentColor = DapColors.textSecondary,
            icon = Icons.Rounded.Info,
        )
    }
}

private data class SpectrumToneStyle(
    val badgeTone: BadgeTone,
    val fallbackLabel: String,
    val accentColor: Color,
)

@Composable
private fun resolveSpectrumVerdictTone(
    verdict: String,
    fakeKind: FakeSourceKind,
    isDsd: Boolean,
): SpectrumToneStyle {
    if (fakeKind == FakeSourceKind.LOSSY_16K_CLIFF) {
        return SpectrumToneStyle(
            BadgeTone.DANGER,
            if (isDsd) "16kHz 断崖假 DSD" else "疑似有损截断",
            DapColors.danger,
        )
    }
    if (fakeKind == FakeSourceKind.CD_22K_UPSAMPLE) {
        return SpectrumToneStyle(
            BadgeTone.AMBER,
            if (isDsd) "22.05k 升频假 DSD" else "疑似升频伪高解析",
            DapColors.amber,
        )
    }
    return when (verdict) {
        "nativeHiRes" -> SpectrumToneStyle(BadgeTone.EMERALD, "高解析度超声延伸", DapColors.emerald)
        "dsdNative1Bit" -> SpectrumToneStyle(BadgeTone.EMERALD, "1-bit DSD 原生", DapColors.emerald)
        "suspectedUpsample" -> SpectrumToneStyle(BadgeTone.AMBER, "疑似升频伪高解析", DapColors.amber)
        "lossyTranscode" -> SpectrumToneStyle(BadgeTone.DANGER, "疑似有损截断", DapColors.danger)
        "redBook44k" -> SpectrumToneStyle(BadgeTone.EMERALD, "标准 CD 无损带宽", DapColors.emerald)
        "narrowbandSignal" -> SpectrumToneStyle(BadgeTone.CYAN, "低频窄带信号", DapColors.cyan)
        else -> SpectrumToneStyle(BadgeTone.NEUTRAL, "频谱概览", DapColors.textSecondary)
    }
}

private fun localizePurityLabel(
    rawLabel: String,
    verdict: String,
    isDsd: Boolean,
): String {
    val trimmed = rawLabel.trim()
    when (trimmed.lowercase(Locale.US)) {
        "truemaster" -> return "真母带通过"
        "dsd1bit", "dsdnative1bit" -> return "1-bit DSD 原生母带"
        "standardlossless", "redbook44k" -> return "标准无损"
        "paddedcontainer" -> return "低位零填充容器"
        "suspectedupsample" -> return if (isDsd) "22.05kHz CD 升频假 DSD" else "疑似升频伪高解析"
        "lossytranscode" -> return if (isDsd) "16kHz MP3 断崖假 DSD" else "疑似有损转码"
        "nativehires" -> return "真高解析原生母带"
        "corrupted" -> return "无损流损坏"
        "lossy" -> return "有损压缩音频"
    }
    if (trimmed.startsWith("Scarlet Book", ignoreCase = true) ||
        trimmed.startsWith("Scarlett Book", ignoreCase = true)
    ) {
        val tierMatch = DSD_TIER_RE.find(trimmed)?.value?.uppercase(Locale.US)
        return if (tierMatch != null) "SACD 1-bit $tierMatch 原生母带" else "SACD 1-bit DSD 原生母带"
    }
    val cleaned = trimmed
        .replace(TRAILING_PASS_FAIL_RE, "")
        .replace("RedBook", "标准 CD", ignoreCase = true)
        .trim()
    return cleaned.ifEmpty {
        when (verdict) {
            "trueMaster" -> "高解析度无损"
            "dsd1Bit" -> "1-bit DSD 原生"
            "standardLossless" -> "标准无损"
            else -> "音源分析"
        }
    }
}

private fun localizeIntegrityDetail(rawDetail: String, integrityOk: Boolean): String {
    val trimmed = rawDetail.trim()
    if (trimmed.isEmpty()) {
        return if (integrityOk) "无损流结构完整性校验通过" else "检测到无损流结构异常"
    }
    return trimmed
        .replace("Scarlet Book ", "", ignoreCase = true)
        .replace("Scarlett Book ", "", ignoreCase = true)
        .replace("母盘 TOC", "母盘目录", ignoreCase = true)
        .replace("Master TOC", "母盘目录", ignoreCase = true)
        .replace("STREAMINFO MD5", "头校验 MD5", ignoreCase = true)
        .replace("STREAMINFO", "音频头信息", ignoreCase = true)
        .replace("LSN ", "扇区 ", ignoreCase = true)
        .replace("data 数据区块头", "音频数据头", ignoreCase = true)
        .replace("data 音频数据区块", "音频数据区", ignoreCase = true)
        .replace("data 区块", "音频数据区", ignoreCase = true)
        .replace("SSND 音频数据区块", "音频数据区", ignoreCase = true)
        .replace("SSND 区块", "音频数据区", ignoreCase = true)
        .replace("fmt 区块", "格式头区块", ignoreCase = true)
        .replace("COMM 区块", "格式头区块", ignoreCase = true)
}

private fun localizePurityError(rawError: String): String {
    val cleaned = rawError
        .trim()
        .replace(WIRE_ERROR_PREFIX_RE, "")
    return when {
        cleaned.contains("No such file or directory", ignoreCase = true) -> "未找到目标音频文件，请确认存储卡已挂载"
        cleaned.contains("Permission denied", ignoreCase = true) -> "缺少存储读取权限，请在设置中授权全盘访问"
        cleaned.isBlank() -> "无法读取该音轨文件，请检查文件是否完整"
        else -> cleaned
    }
}

private fun resolveObjectiveSpectrumConclusion(
    verdict: String,
    cutoffText: String,
    maxKhzText: String,
    isDsd: Boolean,
    fakeKind: FakeSourceKind,
    isLowFreqNarrowband: Boolean = false,
): String = when {
    fakeKind == FakeSourceKind.LOSSY_16K_CLIFF && isDsd ->
        "经 DSD 低通解调频谱实测（0–${maxKhzText} kHz），在约 $cutoffText 处出现陡峭截止，疑似有损源重调制假 DSD。"
    fakeKind == FakeSourceKind.CD_22K_UPSAMPLE && isDsd ->
        "经 DSD 低通解调频谱实测（0–${maxKhzText} kHz），在 22.05 kHz 附近（约 $cutoffText）出现高频截止凹陷，疑似标准 CD 升频重调制假 DSD。"
    isLowFreqNarrowband ->
        "当前片段能量集中于低频或基频范围（上限约 $cutoffText），属测试音或低频独奏乐段特征，未见异常编码截断。"
    verdict == "nativeHiRes" ->
        "22.05 kHz 以上保留连续有效高频泛音能量（延伸至约 $cutoffText），符合高解析度音源特征。"
    verdict == "dsdNative1Bit" ->
        "经 0–${maxKhzText} kHz 低通解调频谱检测，可听至超声频段过渡连续且无 16 kHz / 22.05 kHz 人工截止，符合原生 1-bit DSD 调制特征。"
    verdict == "suspectedUpsample" ->
        "22.05 kHz 以上超声能量骤降至本底噪声（上限约 $cutoffText），存在标准 CD 升频重采样特征。"
    verdict == "lossyTranscode" ->
        "可听频段高频在 $cutoffText 处出现陡峭截断，疑似由有损压缩源二次转封装为无损容器。"
    verdict == "redBook44k" ->
        "标准 CD 无损带宽（22.05 kHz 奈奎斯特上限），高频延伸完整，未发现异常有损截断。"
    else ->
        "已完成 0–${maxKhzText} kHz 频谱分布采样。"
}

private fun formatKhzTick(hz: Float): String {
    val khz = hz / 1000f
    return if (abs(khz - khz.roundToInt()) < 0.05f) {
        khz.roundToInt().toString()
    } else {
        String.format(Locale.US, "%.1f", khz)
    }
}

private fun extractPurityFileName(path: String?): String {
    val trimmed = path?.trim().orEmpty()
    if (trimmed.isEmpty()) return ""
    return trimmed.substringAfterLast('/').substringAfterLast('\\')
}
