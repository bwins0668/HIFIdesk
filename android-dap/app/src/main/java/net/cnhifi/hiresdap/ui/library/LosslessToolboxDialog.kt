package net.cnhifi.hiresdap.ui.library

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCut
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.withContext
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.CueSplitPreview
import net.cnhifi.hiresdap.state.CueSplitResult
import net.cnhifi.hiresdap.state.CueSplitTrackItem
import net.cnhifi.hiresdap.state.DffRemuxPreview
import net.cnhifi.hiresdap.state.DffRemuxResult
import net.cnhifi.hiresdap.state.DffRemuxTrackItem
import net.cnhifi.hiresdap.state.DualStorageVolume
import net.cnhifi.hiresdap.state.LibraryUiState
import net.cnhifi.hiresdap.state.SacdExportResult
import net.cnhifi.hiresdap.state.SacdIsoInfo
import net.cnhifi.hiresdap.state.SacdIsoTrackInfo
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.components.formatSampleRateLabel
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.io.File
import java.util.Locale
import kotlin.math.roundToInt

@Immutable
private data class PickerRootShortcut(
    val label: String,
    val path: String,
    val isRemovable: Boolean,
)

@Immutable
private data class ToolboxFsEntry(
    val name: String,
    val path: String,
    val isDir: Boolean,
    val extension: String,
    val sizeBytes: Long,
)

/**
 * Progress-free snapshot of [LibraryUiState] for [LosslessToolboxDialog].
 *
 * Excludes high-frequency progress fields (`progress`, `tracksDone`, `tracksTotal`,
 * `currentTrack`, `message`) so active split/extract ticks only recompose the dedicated
 * progress-card leaf composables and NEVER recompose the dialog shell or track preview list.
 */
@Immutable
private data class ToolboxStaticState(
    val toolboxOpen: Boolean = false,
    val toolboxMode: String = "cue",
    val selectedAlbumFolderPath: String = "",
    val detectedCuePath: String = "",
    val detectedIsoPath: String = "",
    val detectedDffPath: String = "",
    val cueSplitPreview: CueSplitPreview? = null,
    val lastCueSplitResult: CueSplitResult? = null,
    val sacdIsoInfo: SacdIsoInfo? = null,
    val lastSacdExportResult: SacdExportResult? = null,
    val dffRemuxPreview: DffRemuxPreview? = null,
    val lastDffRemuxResult: DffRemuxResult? = null,
    val cueRunning: Boolean = false,
    val sacdRunning: Boolean = false,
    val dffRunning: Boolean = false,
)

private fun LibraryUiState.toToolboxStaticState(): ToolboxStaticState {
    val detectedCue = cueSplitPreview?.cuePath?.takeIf { it.isNotBlank() }
        ?: cueSplitProgress.cuePath.takeIf { it.isNotBlank() }
        ?: selectedAlbumTracks
            .firstOrNull { !it.cuePath.isNullOrBlank() && !it.cuePath.startsWith("sacd-iso://") }
            ?.cuePath
            .orEmpty()
    val detectedIso = sacdIsoInfo?.isoPath?.takeIf { it.isNotBlank() }
        ?: sacdExportProgress.isoPath.takeIf { it.isNotBlank() }
        ?: selectedAlbumTracks
            .firstOrNull {
                it.filePath.endsWith(".iso", ignoreCase = true) ||
                    it.filePath.startsWith("sacd-iso://", ignoreCase = true)
            }
            ?.let { track -> normalizeSacdIsoPath(track.filePath) }
            .orEmpty()
    val detectedDff = dffRemuxPreview?.inputPath?.takeIf { it.isNotBlank() }
        ?: dffRemuxProgress.inputPath.takeIf { it.isNotBlank() }
        ?: selectedAlbumTracks
            .firstOrNull { it.filePath.endsWith(".dff", ignoreCase = true) }
            ?.let { selectedAlbum?.folderPath?.takeIf { f -> f.isNotBlank() } ?: it.filePath }
            .orEmpty()
    return ToolboxStaticState(
        toolboxOpen = toolboxOpen,
        toolboxMode = toolboxMode,
        selectedAlbumFolderPath = selectedAlbum?.folderPath.orEmpty(),
        detectedCuePath = detectedCue,
        detectedIsoPath = detectedIso,
        detectedDffPath = detectedDff,
        cueSplitPreview = cueSplitPreview,
        lastCueSplitResult = lastCueSplitResult,
        sacdIsoInfo = sacdIsoInfo,
        lastSacdExportResult = lastSacdExportResult,
        dffRemuxPreview = dffRemuxPreview,
        lastDffRemuxResult = lastDffRemuxResult,
        cueRunning = cueSplitProgress.running,
        sacdRunning = sacdExportProgress.running,
        dffRunning = dffRemuxProgress.running,
    )
}

/**
 * Lossless Toolbox Dialog:
 * - `.cue` CD-DA sector-aligned lossless splitter (original image read-only untouched)
 * - SACD `.iso` Stereo Area `.dsf` lossless extractor
 * - Built-in in-dialog MicroSD / Internal storage `.cue` & `.iso` directory browser so users
 *   never have to type Linux file paths on a 4.7-inch keyboard.
 *
 * Strictly zero-idle CPU when closed (`toolboxOpen` distinct boolean gate), isolated leaf
 * progress collectors (`cueSplitProgress` / `sacdExportProgress`), virtualized track `LazyColumn`,
 * opaque flat neutral graphite surfaces (zero hardware blur passes).
 */
@Composable
fun LosslessToolboxDialog(
    viewModel: AppViewModel,
) {
    val isOpen by remember(viewModel) {
        viewModel.libraryState.map { it.toolboxOpen }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    if (!isOpen) return

    val initialStaticState = remember(viewModel) {
        viewModel.libraryState.value.toToolboxStaticState()
    }
    val staticState by remember(viewModel) {
        viewModel.libraryState
            .map { it.toToolboxStaticState() }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialStaticState)
    if (!staticState.toolboxOpen) return

    val storageVolumes by remember(viewModel) {
        viewModel.storageState.map { it.snapshot.volumes }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = emptyList())

    LosslessToolboxDialogContent(
        state = staticState,
        storageVolumes = storageVolumes,
        onProbeMountedRoots = viewModel::probeMountedStorageRoots,
        onSwitchMode = viewModel::openLosslessToolbox,
        onDismiss = viewModel::closeLosslessToolbox,
        onPreviewCue = viewModel::previewCueSplit,
        onExecuteCueSplit = viewModel::splitCueAlbum,
        onInspectSacdIso = viewModel::inspectSacdIso,
        onExecuteSacdExtract = viewModel::extractSacdIso,
        onInspectDffRemux = viewModel::inspectDffRemux,
        onExecuteDffRemux = viewModel::executeDffToDsfRemux,
        onRefreshLibrary = viewModel::refreshAlbums,
        cueProgressCard = { fallbackTotalTracks ->
            CueSplitProgressLeafCard(
                viewModel = viewModel,
                fallbackTotalTracks = fallbackTotalTracks,
                onCancel = viewModel::cancelCueSplit,
            )
        },
        sacdProgressCard = { fallbackTotalTracks ->
            SacdExportProgressLeafCard(
                viewModel = viewModel,
                fallbackTotalTracks = fallbackTotalTracks,
                onCancel = viewModel::cancelSacdExtract,
            )
        },
        dffProgressCard = { fallbackTotalTracks ->
            DffRemuxProgressLeafCard(
                viewModel = viewModel,
                fallbackTotalTracks = fallbackTotalTracks,
                onCancel = viewModel::cancelDffToDsfRemux,
            )
        },
    )
}

@Composable
private fun DffRemuxProgressLeafCard(
    viewModel: AppViewModel,
    fallbackTotalTracks: Int,
    onCancel: () -> Unit,
) {
    val initialProgress = remember(viewModel) { viewModel.libraryState.value.dffRemuxProgress }
    val progress by remember(viewModel) {
        viewModel.libraryState
            .map { it.dffRemuxProgress }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialProgress)

    if (!progress.running) return

    Column(modifier = Modifier.fillMaxWidth()) {
        ToolboxProgressCard(
            title = progress.message.ifBlank { "正在 1-bit 无损封装 DSF..." },
            currentTrack = progress.currentTrack.ifBlank { "保持 1-bit 采样位精确直通" },
            done = progress.tracksDone,
            total = progress.tracksTotal.takeIf { it > 0 } ?: fallbackTotalTracks,
            ratio = resolveSafeProgress(progress.progress, progress.tracksDone, progress.tracksTotal),
            onCancel = onCancel,
        )
        Spacer(modifier = Modifier.height(8.dp))
    }
}

@Composable
private fun CueSplitProgressLeafCard(
    viewModel: AppViewModel,
    fallbackTotalTracks: Int,
    onCancel: () -> Unit,
) {
    val initialProgress = remember(viewModel) { viewModel.libraryState.value.cueSplitProgress }
    val progress by remember(viewModel) {
        viewModel.libraryState
            .map { it.cueSplitProgress }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialProgress)

    if (!progress.running) return

    Column(modifier = Modifier.fillMaxWidth()) {
        ToolboxProgressCard(
            title = localizeToolboxProgressMessage(
                raw = progress.message,
                fallback = "正在执行 CUE 无损分轨...",
            ),
            currentTrack = progress.currentTrack,
            done = progress.tracksDone,
            total = progress.tracksTotal.takeIf { it > 0 } ?: fallbackTotalTracks,
            ratio = resolveSafeProgress(progress.progress, progress.tracksDone, progress.tracksTotal),
            onCancel = onCancel,
        )
        Spacer(modifier = Modifier.height(8.dp))
    }
}

@Composable
private fun SacdExportProgressLeafCard(
    viewModel: AppViewModel,
    fallbackTotalTracks: Int,
    onCancel: () -> Unit,
) {
    val initialProgress = remember(viewModel) { viewModel.libraryState.value.sacdExportProgress }
    val progress by remember(viewModel) {
        viewModel.libraryState
            .map { it.sacdExportProgress }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = initialProgress)

    if (!progress.running) return

    Column(modifier = Modifier.fillMaxWidth()) {
        ToolboxProgressCard(
            title = localizeToolboxProgressMessage(
                raw = progress.message,
                fallback = "正在提取 SACD 立体声区 1-bit DSF 音轨...",
            ),
            currentTrack = progress.currentTrack,
            done = progress.tracksDone,
            total = progress.tracksTotal.takeIf { it > 0 } ?: fallbackTotalTracks,
            ratio = resolveSafeProgress(progress.progress, progress.tracksDone, progress.tracksTotal),
            onCancel = onCancel,
        )
        Spacer(modifier = Modifier.height(8.dp))
    }
}

@Composable
private fun LosslessToolboxDialogContent(
    state: ToolboxStaticState,
    onSwitchMode: (mode: String) -> Unit,
    onDismiss: () -> Unit,
    onPreviewCue: (cuePath: String) -> Unit,
    onExecuteCueSplit: (cuePath: String, outputDir: String?) -> Unit,
    onInspectSacdIso: (isoPath: String) -> Unit,
    onExecuteSacdExtract: (isoPath: String, outputDir: String?) -> Unit,
    onInspectDffRemux: (inputPath: String) -> Unit,
    onExecuteDffRemux: (inputPath: String, outputDir: String?) -> Unit,
    onRefreshLibrary: () -> Unit,
    cueProgressCard: @Composable (fallbackTotalTracks: Int) -> Unit,
    sacdProgressCard: @Composable (fallbackTotalTracks: Int) -> Unit,
    dffProgressCard: @Composable (fallbackTotalTracks: Int) -> Unit,
    storageVolumes: List<DualStorageVolume> = emptyList(),
    onProbeMountedRoots: () -> List<String> = { emptyList() },
) {
    val isSacdMode = state.toolboxMode.equals("sacd", ignoreCase = true)
    val isDffMode = state.toolboxMode.equals("dff", ignoreCase = true)
    val isBusy = state.cueRunning || state.sacdRunning || state.dffRunning

    var cuePathInput by remember { mutableStateOf(state.detectedCuePath) }
    var cueOutputDir by remember { mutableStateOf(state.cueSplitPreview?.defaultOutputDir.orEmpty()) }
    var cueOutputExpanded by remember { mutableStateOf(false) }
    var isoPathInput by remember { mutableStateOf(state.detectedIsoPath) }
    var isoOutputDir by remember { mutableStateOf("") }
    var isoOutputExpanded by remember { mutableStateOf(false) }
    var dffPathInput by remember { mutableStateOf(state.detectedDffPath) }
    var dffOutputDir by remember { mutableStateOf(state.dffRemuxPreview?.outputDir.orEmpty()) }
    var dffOutputExpanded by remember { mutableStateOf(false) }
    var showFileBrowser by remember { mutableStateOf(false) }

    LaunchedEffect(state.detectedCuePath) {
        if (state.detectedCuePath.isNotBlank() && state.detectedCuePath != cuePathInput) {
            cuePathInput = state.detectedCuePath
        }
    }
    LaunchedEffect(state.detectedIsoPath) {
        if (state.detectedIsoPath.isNotBlank() && state.detectedIsoPath != isoPathInput) {
            isoPathInput = state.detectedIsoPath
        }
    }
    LaunchedEffect(state.detectedDffPath) {
        if (state.detectedDffPath.isNotBlank() && state.detectedDffPath != dffPathInput) {
            dffPathInput = state.detectedDffPath
        }
    }
    LaunchedEffect(state.cueSplitPreview?.cuePath, state.cueSplitPreview?.defaultOutputDir) {
        state.cueSplitPreview?.let { preview ->
            if (preview.cuePath.isNotBlank()) cuePathInput = preview.cuePath
            if (preview.defaultOutputDir.isNotBlank()) cueOutputDir = preview.defaultOutputDir
        }
    }
    LaunchedEffect(state.sacdIsoInfo?.isoPath) {
        state.sacdIsoInfo?.let { info ->
            if (info.isoPath.isNotBlank()) isoPathInput = info.isoPath
        }
    }
    LaunchedEffect(state.dffRemuxPreview?.inputPath, state.dffRemuxPreview?.outputDir) {
        state.dffRemuxPreview?.let { preview ->
            if (preview.inputPath.isNotBlank()) dffPathInput = preview.inputPath
            if (preview.outputDir.isNotBlank()) dffOutputDir = preview.outputDir
        }
    }

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.90f).coerceIn(340.dp, 760.dp)

    Dialog(
        onDismissRequest = {
            if (showFileBrowser) {
                showFileBrowser = false
            } else if (!isBusy) {
                onDismiss()
            }
        },
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.96f)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                // Compact 375dp Header
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.bg)
                        .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(30.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .background(DapColors.goldMuted),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = when {
                                showFileBrowser -> Icons.Rounded.SdCard
                                isSacdMode -> Icons.Rounded.Album
                                else -> Icons.Rounded.ContentCut
                            },
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = if (showFileBrowser) "选择镜像文件" else "分轨与镜像提取",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (showFileBrowser) {
                            Text(
                                text = "点选目录进入 · 点击文件自动解析",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(
                                enabled = showFileBrowser || !isBusy,
                                onClick = {
                                    if (showFileBrowser) {
                                        showFileBrowser = false
                                    } else {
                                        onDismiss()
                                    }
                                },
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭无损工具箱",
                            tint = if (isBusy && !showFileBrowser) DapColors.textMuted else DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                if (!showFileBrowser) {
                    // Segmented Tool Mode Switcher (>= 44dp touch targets)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 5.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .background(DapColors.bg)
                            .border(0.75.dp, DapColors.border, RoundedCornerShape(9.dp))
                            .padding(2.dp),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        ToolboxModePill(
                            label = "CUE 分轨",
                            selected = !isSacdMode && !isDffMode,
                            enabled = !isBusy,
                            onClick = { onSwitchMode("cue") },
                            modifier = Modifier.weight(1f),
                        )
                        ToolboxModePill(
                            label = "SACD 提取 DSF",
                            selected = isSacdMode,
                            enabled = !isBusy,
                            onClick = { onSwitchMode("sacd") },
                            modifier = Modifier.weight(1f),
                        )
                        ToolboxModePill(
                            label = "DFF 转 DSF",
                            selected = isDffMode,
                            enabled = !isBusy,
                            onClick = { onSwitchMode("dff") },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

                if (showFileBrowser) {
                    ToolboxStorageBrowserBody(
                        preferredExt = when {
                            isDffMode -> "dff"
                            isSacdMode -> "iso"
                            else -> "cue"
                        },
                        initialSeedPath = when {
                            isDffMode -> dffPathInput.ifBlank { state.selectedAlbumFolderPath }
                            isSacdMode -> isoPathInput.ifBlank { state.selectedAlbumFolderPath }
                            else -> cuePathInput.ifBlank { state.selectedAlbumFolderPath }
                        },
                        storageVolumes = storageVolumes,
                        onProbeMountedRoots = onProbeMountedRoots,
                        onCloseBrowser = { showFileBrowser = false },
                        onFilePicked = { pickedFile ->
                            showFileBrowser = false
                            when {
                                pickedFile.extension.equals("dff", ignoreCase = true) || pickedFile.isDir -> {
                                    dffPathInput = pickedFile.path
                                    dffOutputDir = ""
                                    if (!isDffMode) onSwitchMode("dff")
                                    onInspectDffRemux(pickedFile.path)
                                }
                                pickedFile.extension.equals("iso", ignoreCase = true) -> {
                                    isoPathInput = pickedFile.path
                                    isoOutputDir = ""
                                    if (!isSacdMode) onSwitchMode("sacd")
                                    onInspectSacdIso(pickedFile.path)
                                }
                                else -> {
                                    cuePathInput = pickedFile.path
                                    cueOutputDir = ""
                                    if (isSacdMode || isDffMode) onSwitchMode("cue")
                                    onPreviewCue(pickedFile.path)
                                }
                            }
                        },
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f, fill = false),
                    )
                } else {
                    // Virtualized Main Tool Body: controls + isolated progress leaf + lazy track preview
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f, fill = false),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        if (!isSacdMode && !isDffMode) {
                            val preview = state.cueSplitPreview
                            item(key = "cue_controls", contentType = "controls") {
                                ToolboxSourceControls(
                                    pathValue = cuePathInput,
                                    onPathChange = { cuePathInput = it },
                                    pathPlaceholder = "请选择或输入 .cue 文件路径",
                                    parseLabel = "解析",
                                    outputDirValue = cueOutputDir,
                                    onOutputDirChange = { cueOutputDir = it },
                                    outputPlaceholder = preview?.defaultOutputDir?.ifBlank { "默认输出至原专辑同级分轨目录" }
                                        ?: "默认输出至原专辑同级分轨目录",
                                    outputExpanded = cueOutputExpanded,
                                    onToggleOutputExpanded = { cueOutputExpanded = !cueOutputExpanded },
                                    enabled = !state.cueRunning,
                                    canParse = !state.cueRunning && cuePathInput.isNotBlank(),
                                    onOpenFileBrowser = { if (!isBusy) showFileBrowser = true },
                                    onParse = {
                                        val trimmed = cuePathInput.trim()
                                        if (trimmed.isNotEmpty()) onPreviewCue(trimmed)
                                    },
                                )
                                Spacer(modifier = Modifier.height(8.dp))
                            }

                            if (state.cueRunning) {
                                item(key = "cue_progress", contentType = "progress_card") {
                                    cueProgressCard(preview?.tracks?.size ?: 0)
                                }
                            }

                            val lastCueResult = state.lastCueSplitResult
                            if (!state.cueRunning && lastCueResult != null && lastCueResult.tracksSplit > 0) {
                                item(key = "cue_done", contentType = "done_card") {
                                    ToolboxDoneCard(
                                        summary = "已完成 ${lastCueResult.tracksSplit} 首无损分轨 (${formatBytesSize(lastCueResult.bytesWritten)})，并自动刷新曲库。",
                                        outputDir = lastCueResult.outputDir,
                                        onRefreshLibrary = onRefreshLibrary,
                                    )
                                    Spacer(modifier = Modifier.height(8.dp))
                                }
                            }

                            if (preview != null) {
                                item(key = "cue_preview_header", contentType = "preview_header") {
                                    CuePreviewHeaderCard(preview = preview)
                                }
                                itemsIndexed(
                                    items = preview.tracks,
                                    key = { idx, track -> "cue_${track.trackNo}_${idx}" },
                                    contentType = { _, _ -> "cue_track" },
                                ) { idx, track ->
                                    CuePreviewTrackRow(
                                        track = track,
                                        isLast = idx == preview.tracks.lastIndex,
                                    )
                                }
                            } else if (!state.cueRunning) {
                                item(key = "cue_empty_hint", contentType = "empty_hint") {
                                    ToolboxEmptyHintCard(
                                        icon = Icons.Rounded.ContentCut,
                                        text = "点击「存储卡」选择 .cue 文件，解析曲目与时间索引后即可无损分轨。",
                                        enabled = !isBusy,
                                        onClick = { if (!isBusy) showFileBrowser = true },
                                    )
                                }
                            }
                        } else if (isSacdMode) {
                            val info = state.sacdIsoInfo
                            item(key = "sacd_controls", contentType = "controls") {
                                ToolboxSourceControls(
                                    pathValue = isoPathInput,
                                    onPathChange = { isoPathInput = it },
                                    pathPlaceholder = "请选择或输入 SACD .iso 镜像路径",
                                    parseLabel = "解析",
                                    outputDirValue = isoOutputDir,
                                    onOutputDirChange = { isoOutputDir = it },
                                    outputPlaceholder = "默认输出至 .iso 同级目录",
                                    outputExpanded = isoOutputExpanded,
                                    onToggleOutputExpanded = { isoOutputExpanded = !isoOutputExpanded },
                                    enabled = !state.sacdRunning,
                                    canParse = !state.sacdRunning && isoPathInput.isNotBlank(),
                                    onOpenFileBrowser = { if (!isBusy) showFileBrowser = true },
                                    onParse = {
                                        val trimmed = isoPathInput.trim()
                                        if (trimmed.isNotEmpty()) onInspectSacdIso(trimmed)
                                    },
                                )
                                Spacer(modifier = Modifier.height(8.dp))
                            }

                            if (state.sacdRunning) {
                                item(key = "sacd_progress", contentType = "progress_card") {
                                    sacdProgressCard(info?.tracks?.size ?: 0)
                                }
                            }

                            val lastSacdResult = state.lastSacdExportResult
                            if (!state.sacdRunning && lastSacdResult != null && lastSacdResult.tracksExported > 0) {
                                item(key = "sacd_done", contentType = "done_card") {
                                    ToolboxDoneCard(
                                        summary = "已无损提取 ${lastSacdResult.tracksExported} 首立体声 .dsf（${formatBytesSize(lastSacdResult.bytesWritten)}），并自动刷新曲库。",
                                        outputDir = lastSacdResult.outputDir,
                                        onRefreshLibrary = onRefreshLibrary,
                                    )
                                    Spacer(modifier = Modifier.height(8.dp))
                                }
                            }

                            if (info != null) {
                                item(key = "sacd_preview_header", contentType = "preview_header") {
                                    SacdPreviewHeaderCard(info = info)
                                }
                                itemsIndexed(
                                    items = info.tracks,
                                    key = { idx, track -> "sacd_${track.trackNo}_${idx}" },
                                    contentType = { _, _ -> "sacd_track" },
                                ) { idx, track ->
                                    SacdPreviewTrackRow(
                                        track = track,
                                        isLast = idx == info.tracks.lastIndex,
                                    )
                                }
                            } else if (!state.sacdRunning) {
                                item(key = "sacd_empty_hint", contentType = "empty_hint") {
                                    ToolboxEmptyHintCard(
                                        icon = Icons.Rounded.Album,
                                        text = "点击「存储卡」选择 SACD .iso 镜像，解析母盘目录后可无损提取立体声 .dsf 分轨。",
                                        enabled = !isBusy,
                                        onClick = { if (!isBusy) showFileBrowser = true },
                                    )
                                }
                            }
                        } else if (isDffMode) {
                            val dffPreview = state.dffRemuxPreview
                            item(key = "dff_controls", contentType = "controls") {
                                ToolboxSourceControls(
                                    pathValue = dffPathInput,
                                    onPathChange = { dffPathInput = it },
                                    pathPlaceholder = "请选择或输入 .dff 文件或专辑目录",
                                    parseLabel = "解析",
                                    outputDirValue = dffOutputDir,
                                    onOutputDirChange = { dffOutputDir = it },
                                    outputPlaceholder = dffPreview?.outputDir?.ifBlank { "默认输出至同级 [DSF] 目录" }
                                        ?: "默认输出至同级 [DSF] 目录",
                                    outputExpanded = dffOutputExpanded,
                                    onToggleOutputExpanded = { dffOutputExpanded = !dffOutputExpanded },
                                    enabled = !state.dffRunning,
                                    canParse = !state.dffRunning && dffPathInput.isNotBlank(),
                                    onOpenFileBrowser = { if (!isBusy) showFileBrowser = true },
                                    onParse = {
                                        val trimmed = dffPathInput.trim()
                                        if (trimmed.isNotEmpty()) onInspectDffRemux(trimmed)
                                    },
                                )
                                Spacer(modifier = Modifier.height(8.dp))
                            }

                            if (state.dffRunning) {
                                item(key = "dff_progress", contentType = "progress_card") {
                                    dffProgressCard(dffPreview?.tracks?.size ?: 0)
                                }
                            }

                            val lastDffResult = state.lastDffRemuxResult
                            if (!state.dffRunning && lastDffResult != null && lastDffResult.tracksConverted > 0) {
                                item(key = "dff_done", contentType = "done_card") {
                                    val verifyTag = if (lastDffResult.allVerifiedBitExact) "1-bit 采样流校验一致" else "封装完成"
                                    val hashTail = lastDffResult.tracks.firstOrNull()?.bitstreamHashHex?.take(12).orEmpty()
                                    val coverTag = if (lastDffResult.coverEmbedded) " · 已内嵌封面" else ""
                                    ToolboxDoneCard(
                                        summary = "已封装 ${lastDffResult.tracksConverted} 首 .dsf（${formatBytesSize(lastDffResult.totalBytesWritten)}）· $verifyTag${if (hashTail.isNotBlank()) " ($hashTail)" else ""}$coverTag",
                                        outputDir = lastDffResult.outputDir,
                                        onRefreshLibrary = onRefreshLibrary,
                                    )
                                    Spacer(modifier = Modifier.height(8.dp))
                                }
                            }

                            if (dffPreview != null) {
                                item(key = "dff_preview_header", contentType = "preview_header") {
                                    DffPreviewHeaderCard(preview = dffPreview)
                                }
                                itemsIndexed(
                                    items = dffPreview.tracks,
                                    key = { idx, tr -> "dff_${tr.trackNo}_$idx" },
                                    contentType = { _, _ -> "dff_track" },
                                ) { idx, tr ->
                                    DffPreviewTrackRow(
                                        track = tr,
                                        isLast = idx == dffPreview.tracks.lastIndex,
                                    )
                                }
                            } else if (!state.dffRunning) {
                                item(key = "dff_empty_hint", contentType = "empty_hint") {
                                    ToolboxEmptyHintCard(
                                        icon = Icons.Rounded.Album,
                                        text = "选择单个 .dff 或整张 .dff 专辑目录，无损重封装为 4096 字节块 Sony .dsf（支持内嵌封面与标签并强制校验 1-bit 采样流一致）。",
                                        enabled = !isBusy,
                                        onClick = { if (!isBusy) showFileBrowser = true },
                                    )
                                }
                            }
                        }
                    }

                    HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

                    // Footer Primary CTA (>= 44dp touch targets)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(DapColors.bg)
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Surface(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 68.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .clickable(enabled = !isBusy, onClick = onDismiss),
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "关闭",
                                    color = if (isBusy) DapColors.textMuted else DapColors.textPrimary,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                )
                            }
                        }

                        val canExecute = when {
                            isDffMode -> !isBusy && dffPathInput.isNotBlank()
                            isSacdMode -> !isBusy && isoPathInput.isNotBlank()
                            else -> !isBusy && cuePathInput.isNotBlank()
                        }
                        Surface(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .clickable(enabled = canExecute) {
                                    when {
                                        isDffMode -> onExecuteDffRemux(
                                            dffPathInput.trim(),
                                            dffOutputDir.trim().ifBlank { null },
                                        )
                                        isSacdMode -> onExecuteSacdExtract(
                                            isoPathInput.trim(),
                                            isoOutputDir.trim().ifBlank { null },
                                        )
                                        else -> onExecuteCueSplit(
                                            cuePathInput.trim(),
                                            cueOutputDir.trim().ifBlank { null },
                                        )
                                    }
                                },
                            shape = RoundedCornerShape(9.dp),
                            color = if (canExecute) DapColors.gold else DapColors.elevated,
                            border = if (canExecute) null else BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = when {
                                        state.cueRunning -> "分轨执行中..."
                                        state.sacdRunning -> "DSF 提取中..."
                                        state.dffRunning -> "1-bit 封装中..."
                                        isDffMode -> "开始封装 DSF"
                                        isSacdMode -> "开始提取 DSF"
                                        else -> "开始分轨"
                                    },
                                    color = if (canExecute) DapColors.bg else DapColors.textMuted,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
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

@Composable
private fun ToolboxStorageBrowserBody(
    preferredExt: String,
    initialSeedPath: String,
    storageVolumes: List<DualStorageVolume>,
    onProbeMountedRoots: () -> List<String>,
    onCloseBrowser: () -> Unit,
    onFilePicked: (ToolboxFsEntry) -> Unit,
    modifier: Modifier = Modifier,
) {
    var rootShortcuts by remember { mutableStateOf<List<PickerRootShortcut>>(emptyList()) }
    var currentDir by remember { mutableStateOf("") }
    var parentDir by remember { mutableStateOf<String?>(null) }
    var filterQuery by remember { mutableStateOf("") }
    var entries by remember { mutableStateOf<List<ToolboxFsEntry>>(emptyList()) }
    var loading by remember { mutableStateOf(true) }
    var readError by remember { mutableStateOf<String?>(null) }

    // Discover MicroSD (/storage/external_sd, UUID volumes) and internal (/storage/emulated/0) on IO
    LaunchedEffect(storageVolumes) {
        val discovered = withContext(Dispatchers.IO) {
            discoverStorageRootShortcuts(storageVolumes, onProbeMountedRoots)
        }
        rootShortcuts = discovered
        if (currentDir.isBlank()) {
            val resolvedSeed = withContext(Dispatchers.IO) {
                resolveInitialBrowseDirectory(initialSeedPath, discovered)
            }
            currentDir = resolvedSeed
        }
    }

    // Walk directory on Dispatchers.IO whenever currentDir changes
    LaunchedEffect(currentDir, rootShortcuts, preferredExt) {
        val targetPath = currentDir.trim()
        if (targetPath.isEmpty()) return@LaunchedEffect
        loading = true
        readError = null
        val result = withContext(Dispatchers.IO) {
            walkDirectoryForCueAndIso(
                dirPath = targetPath,
                roots = rootShortcuts.map { it.path },
                preferredExt = preferredExt,
            )
        }
        parentDir = result.parentPath
        entries = result.entries
        readError = result.errorMessage
        loading = false
    }

    BackHandler(enabled = true) {
        val up = parentDir
        if (up != null) {
            filterQuery = ""
            currentDir = up
        } else {
            onCloseBrowser()
        }
    }

    val filteredEntries = remember(entries, filterQuery) {
        val uniqueEntries = entries.distinctBy { it.path }
        val q = filterQuery.trim().lowercase(Locale.ROOT)
        if (q.isEmpty()) {
            uniqueEntries
        } else {
            uniqueEntries.filter { it.name.lowercase(Locale.ROOT).contains(q) }
        }
    }

    Column(
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            // Storage Root Volume Quick-Switch Chips (MicroSD first, >= 44dp touch targets)
            if (rootShortcuts.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    for (root in rootShortcuts) {
                        val isActiveRoot = isSameOrChildPath(currentDir, root.path)
                        Surface(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .clickable {
                                    filterQuery = ""
                                    currentDir = root.path
                                },
                            shape = RoundedCornerShape(8.dp),
                            color = if (isActiveRoot) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(
                                0.75.dp,
                                if (isActiveRoot) DapColors.gold.copy(alpha = 0.6f) else DapColors.border,
                            ),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp),
                            ) {
                                Icon(
                                    imageVector = if (root.isRemovable) Icons.Rounded.SdCard else Icons.Rounded.FolderOpen,
                                    contentDescription = null,
                                    tint = if (isActiveRoot) DapColors.gold else DapColors.textSecondary,
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = root.label,
                                    color = if (isActiveRoot) DapColors.gold else DapColors.textPrimary,
                                    fontSize = 11.sp,
                                    fontWeight = if (isActiveRoot) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }
            }

            // Current Path Bar + Up Directory Button (>= 44dp touch target)
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    val upTarget = parentDir
                    Surface(
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(enabled = upTarget != null) {
                                if (upTarget != null) {
                                    filterQuery = ""
                                    currentDir = upTarget
                                }
                            },
                        shape = RoundedCornerShape(6.dp),
                        color = if (upTarget != null) DapColors.elevated else DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(
                                imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                                contentDescription = "上一级目录",
                                tint = if (upTarget != null) DapColors.gold else DapColors.textMuted,
                                modifier = Modifier.size(14.dp),
                            )
                            Text(
                                text = "上一级",
                                color = if (upTarget != null) DapColors.textPrimary else DapColors.textMuted,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }

                    Text(
                        text = currentDir.ifBlank { "/storage" },
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            // Quick Filter Box inside current folder
            CompactInputBox(
                value = filterQuery,
                onValueChange = { filterQuery = it },
                placeholder = "过滤当前目录文件夹 / .cue / .iso / .dff",
                leadingIcon = Icons.Rounded.Search,
                imeAction = ImeAction.Search,
            )
            if (preferredExt == "dff" && currentDir.isNotBlank() && entries.any { !it.isDir && it.extension == "dff" }) {
                Surface(
                    onClick = {
                        onFilePicked(
                            ToolboxFsEntry(
                                name = File(currentDir).name.ifBlank { "DFF" },
                                path = currentDir,
                                isDir = true,
                                extension = "dff",
                                sizeBytes = 0L,
                            ),
                        )
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 40.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.goldMuted,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
                ) {
                    Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(vertical = 8.dp)) {
                        Text(
                            text = "整目录封装当前专辑 (${entries.count { !it.isDir && it.extension == "dff" }} 首 .dff)",
                            color = DapColors.gold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

        // File & Directory List (shrinks cleanly down to 96.dp when soft keyboard is open on 375x667dp)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .heightIn(min = 96.dp, max = 360.dp),
        ) {
            when {
                loading -> {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .align(Alignment.Center),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(22.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                        Text(
                            text = "正在读取存储卡目录...",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                }
                !readError.isNullOrBlank() -> {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .align(Alignment.Center)
                            .padding(horizontal = 20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = readError.orEmpty(),
                            color = DapColors.amber,
                            fontSize = 12.sp,
                        )
                        Text(
                            text = "可在上方切换 TF 存储卡 / 内置存储根目录，或确认已开启全盘文件访问权限",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                        )
                    }
                }
                filteredEntries.isEmpty() -> {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .align(Alignment.Center)
                            .padding(horizontal = 20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = if (filterQuery.isNotBlank()) {
                                "未匹配到包含「${filterQuery.trim()}」的目录或镜像"
                            } else {
                                "当前目录下无子文件夹或 .cue / .iso / .dff 文件"
                            },
                            color = DapColors.textMuted,
                            fontSize = 12.sp,
                        )
                    }
                }
                else -> {
                    LazyColumn(
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        items(
                            items = filteredEntries,
                            key = { "tb_fs_${it.path}" },
                            contentType = { if (it.isDir) "dir" else "image_file" },
                        ) { item ->
                            ToolboxBrowserRow(
                                entry = item,
                                isTargetHighlight = item.extension.equals(preferredExt, ignoreCase = true),
                                onClick = {
                                    if (item.isDir) {
                                        filterQuery = ""
                                        currentDir = item.path
                                    } else {
                                        onFilePicked(item)
                                    }
                                },
                            )
                            HorizontalDivider(
                                thickness = 0.5.dp,
                                color = DapColors.borderSubtle,
                                modifier = Modifier.padding(horizontal = 12.dp),
                            )
                        }
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        // Browser Footer (>= 44dp touch target)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.bg)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            val fileCount = remember(entries) { entries.count { !it.isDir } }
            val folderCount = remember(entries) { entries.count { it.isDir } }
            Text(
                text = "$folderCount 个文件夹 · $fileCount 个 .cue/.iso",
                color = DapColors.textMuted,
                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
            )
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .widthIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onCloseBrowser),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "返回分轨面板",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }
            }
        }
    }
}

@Composable
private fun ToolboxBrowserRow(
    entry: ToolboxFsEntry,
    isTargetHighlight: Boolean,
    onClick: () -> Unit,
) {
    val isIso = !entry.isDir && entry.extension.equals("iso", ignoreCase = true)

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(
            modifier = Modifier
                .size(30.dp)
                .clip(RoundedCornerShape(7.dp))
                .background(
                    when {
                        entry.isDir -> DapColors.elevated
                        isTargetHighlight -> DapColors.goldMuted
                        else -> DapColors.cyanMuted
                    },
                ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = when {
                    entry.isDir -> Icons.Rounded.FolderOpen
                    isIso -> Icons.Rounded.Album
                    else -> Icons.Rounded.ContentCut
                },
                contentDescription = null,
                tint = when {
                    entry.isDir -> DapColors.gold
                    isTargetHighlight -> DapColors.gold
                    else -> DapColors.cyan
                },
                modifier = Modifier.size(16.dp),
            )
        }

        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = entry.name,
                color = DapColors.textPrimary,
                fontSize = 12.sp,
                fontWeight = if (entry.isDir) FontWeight.Medium else FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!entry.isDir) {
                Text(
                    text = "${formatBytesSize(entry.sizeBytes)} · 点击立即装入并解析",
                    color = DapColors.textMuted,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                )
            }
        }

        if (!entry.isDir) {
            SpecBadgePill(
                text = if (isIso) "SACD ISO" else "CUE",
                tone = if (isTargetHighlight) BadgeTone.GOLD else BadgeTone.CYAN,
                compact = true,
            )
        }
    }
}

@Composable
private fun ToolboxSourceControls(
    pathValue: String,
    onPathChange: (String) -> Unit,
    pathPlaceholder: String,
    parseLabel: String,
    outputDirValue: String,
    onOutputDirChange: (String) -> Unit,
    outputPlaceholder: String,
    outputExpanded: Boolean,
    onToggleOutputExpanded: () -> Unit,
    enabled: Boolean,
    canParse: Boolean,
    onOpenFileBrowser: () -> Unit,
    onParse: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        // Unified single-row 44dp Source Picker + Path Input + Parse CTA
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .widthIn(min = 72.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(enabled = enabled, onClick = onOpenFileBrowser),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SdCard,
                        contentDescription = "浏览存储卡选择镜像",
                        tint = if (enabled) DapColors.gold else DapColors.textMuted,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "存储卡",
                        color = if (enabled) DapColors.gold else DapColors.textMuted,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }

            CompactInputBox(
                value = pathValue,
                onValueChange = onPathChange,
                placeholder = pathPlaceholder,
                imeAction = ImeAction.Search,
                onImeAction = onParse,
                modifier = Modifier.weight(1f),
                enabled = enabled,
            )

            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .widthIn(min = 54.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(enabled = canParse, onClick = onParse),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(
                    0.75.dp,
                    if (canParse) DapColors.gold.copy(alpha = 0.45f) else DapColors.border,
                ),
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = parseLabel,
                        color = if (canParse) DapColors.gold else DapColors.textMuted,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }
        }

        // Collapsible 44dp Output Directory Override Row (reclaims vertical space for track preview)
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .clip(RoundedCornerShape(8.dp))
                .clickable(enabled = enabled, onClick = onToggleOutputExpanded),
            shape = RoundedCornerShape(8.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, DapColors.border),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = "输出",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                )
                Text(
                    text = outputDirValue.ifBlank { outputPlaceholder },
                    color = if (outputDirValue.isNotBlank()) DapColors.textPrimary else DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = if (outputDirValue.isNotBlank()) FontFamily.Monospace else FontFamily.Default,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Icon(
                    imageVector = if (outputExpanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                    contentDescription = if (outputExpanded) "收起输出目录设置" else "自定义输出目录",
                    tint = if (enabled) DapColors.gold else DapColors.textMuted,
                    modifier = Modifier.size(16.dp),
                )
            }
        }

        if (outputExpanded) {
            CompactInputBox(
                value = outputDirValue,
                onValueChange = onOutputDirChange,
                placeholder = outputPlaceholder,
                enabled = enabled,
            )
        }
    }
}

@Composable
private fun CuePreviewHeaderCard(
    preview: CueSplitPreview,
) {
    val totalSecs = remember(preview.tracks) {
        preview.tracks.sumOf { it.durationSecs.coerceAtLeast(0.0) }
    }
    val hasTracks = preview.tracks.isNotEmpty()
    val headerShape = if (hasTracks) {
        RoundedCornerShape(topStart = 9.dp, topEnd = 9.dp)
    } else {
        RoundedCornerShape(9.dp)
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(headerShape)
            .background(DapColors.bg),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 9.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = preview.albumTitle.ifBlank { "整轨 CUE 镜像" },
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = preview.artist.ifBlank { "未知艺人" },
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(6.dp))
                SpecBadgePill(
                    text = localizeToolboxFormatLabel(preview.sourceFormat),
                    tone = BadgeTone.GOLD,
                    compact = true,
                )
            }

            Text(
                text = "${preview.bitDepth}bit / ${formatSampleRateLabel(preview.sampleRate)} · ${preview.tracks.size} 轨 · ${formatDurationClock(totalSecs)}",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        if (hasTracks) {
            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
        }
    }
}

@Composable
private fun CuePreviewTrackRow(
    track: CueSplitTrackItem,
    isLast: Boolean,
) {
    val rowShape = if (isLast) {
        RoundedCornerShape(bottomStart = 9.dp, bottomEnd = 9.dp)
    } else {
        RoundedCornerShape(0.dp)
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(rowShape)
            .background(DapColors.bg),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Text(
                text = String.format(Locale.US, "%02d", track.trackNo),
                color = DapColors.gold,
                style = DapTypography.tabularClock,
                modifier = Modifier.width(20.dp),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = track.title.ifBlank { "第 ${track.trackNo} 轨" },
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${formatDurationClock(track.startSecs)} - ${formatDurationClock(track.endSecs)}",
                    color = DapColors.textMuted,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )
            }
            Text(
                text = formatDurationClock(track.durationSecs),
                color = DapColors.textSecondary,
                style = DapTypography.tabularClock,
            )
        }
        if (!isLast) {
            HorizontalDivider(
                thickness = 0.5.dp,
                color = DapColors.borderSubtle,
                modifier = Modifier.padding(horizontal = 10.dp),
            )
        }
    }
}

@Composable
private fun DffPreviewHeaderCard(
    preview: DffRemuxPreview,
) {
    val hasTracks = preview.tracks.isNotEmpty()
    val headerShape = if (hasTracks) {
        RoundedCornerShape(topStart = 9.dp, topEnd = 9.dp)
    } else {
        RoundedCornerShape(9.dp)
    }
    val tier = preview.tracks.firstOrNull()?.dsdTier ?: "DSD"
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(headerShape)
            .background(DapColors.bg),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 9.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = preview.albumTitle.ifBlank { "DFF 专辑重封装" },
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = buildString {
                            append("${preview.tracks.size} 首 .dff · ${formatBytesSize(preview.totalSourceBytes)}")
                            append(if (preview.hasCover) " · 自动内嵌封面" else " · 无同目录封面")
                        },
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(6.dp))
                SpecBadgePill(
                    text = tier,
                    tone = BadgeTone.GOLD,
                    compact = true,
                )
            }
        }
        if (hasTracks) {
            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
        }
    }
}

@Composable
private fun DffPreviewTrackRow(
    track: DffRemuxTrackItem,
    isLast: Boolean,
) {
    val rowShape = if (isLast) {
        RoundedCornerShape(bottomStart = 9.dp, bottomEnd = 9.dp)
    } else {
        RoundedCornerShape(0.dp)
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(rowShape)
            .background(DapColors.bg),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Text(
                text = String.format(Locale.US, "%02d", track.trackNo),
                color = DapColors.gold,
                style = DapTypography.tabularClock,
                modifier = Modifier.width(20.dp),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = track.title.ifBlank { track.fileName },
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${track.dsdTier} · ${track.channels}ch · ${formatBytesSize(track.sizeBytes)}",
                    color = DapColors.textMuted,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )
            }
            Text(
                text = formatDurationClock(track.durationSecs),
                color = DapColors.textSecondary,
                style = DapTypography.tabularClock,
            )
        }
        if (!isLast) {
            HorizontalDivider(
                thickness = 0.5.dp,
                color = DapColors.borderSubtle,
                modifier = Modifier.padding(horizontal = 10.dp),
            )
        }
    }
}

@Composable
private fun SacdPreviewHeaderCard(
    info: SacdIsoInfo,
) {
    val hasTracks = info.tracks.isNotEmpty()
    val headerShape = if (hasTracks) {
        RoundedCornerShape(topStart = 9.dp, topEnd = 9.dp)
    } else {
        RoundedCornerShape(9.dp)
    }
    val subtitle = remember(info.artist, info.catalogNumber, info.year) {
        listOfNotNull(
            info.artist.takeIf { it.isNotBlank() },
            info.catalogNumber.takeIf { it.isNotBlank() },
            info.year?.toString(),
        ).joinToString(" · ").ifBlank { "SACD 母盘目录" }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(headerShape)
            .background(DapColors.bg),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 9.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = info.albumTitle.ifBlank { "SACD 立体声专辑" },
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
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
                Spacer(modifier = Modifier.width(6.dp))
                SpecBadgePill(
                    text = "DSD64",
                    tone = BadgeTone.GOLD,
                    compact = true,
                )
            }

            val sacdSpecSummary = buildList {
                add(formatSampleRateLabel(info.sampleRate))
                add("立体声 2ch · ${info.tracks.size} 轨")
                if (info.isDstCompressed) add("DST")
                if (info.hasMultichannelArea) add("含多声道层")
            }.joinToString(" · ")
            Text(
                text = sacdSpecSummary,
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        if (hasTracks) {
            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
        }
    }
}

@Composable
private fun SacdPreviewTrackRow(
    track: SacdIsoTrackInfo,
    isLast: Boolean,
) {
    val rowShape = if (isLast) {
        RoundedCornerShape(bottomStart = 9.dp, bottomEnd = 9.dp)
    } else {
        RoundedCornerShape(0.dp)
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(rowShape)
            .background(DapColors.bg),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Text(
                text = String.format(Locale.US, "%02d", track.trackNo),
                color = DapColors.gold,
                style = DapTypography.tabularClock,
                modifier = Modifier.width(20.dp),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = track.title.ifBlank { "SACD 第 ${track.trackNo} 轨" },
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = buildString {
                        append("扇区 ${track.startLsn}")
                        if (!track.isrc.isNullOrBlank()) {
                            append(" · ${track.isrc}")
                        }
                    },
                    color = DapColors.textMuted,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Text(
                text = formatDurationClock(track.durationSecs),
                color = DapColors.textSecondary,
                style = DapTypography.tabularClock,
            )
        }
        if (!isLast) {
            HorizontalDivider(
                thickness = 0.5.dp,
                color = DapColors.borderSubtle,
                modifier = Modifier.padding(horizontal = 10.dp),
            )
        }
    }
}

@Composable
private fun ToolboxEmptyHintCard(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    text: String,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clip(RoundedCornerShape(9.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = DapColors.gold,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = text,
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 16.sp,
            )
        }
    }
}

@Composable
private fun ToolboxProgressCard(
    title: String,
    currentTrack: String,
    done: Int,
    total: Int,
    ratio: Float,
    onCancel: () -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.elevated,
        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = title,
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "${(ratio * 100f).roundToInt()}%",
                    color = DapColors.gold,
                    style = DapTypography.tabularClock.copy(fontWeight = FontWeight.Bold),
                )
            }

            // Crisp custom flat progress bar (zero blur / zero Material3 stop-dot artifacts)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(5.dp)
                    .clip(RoundedCornerShape(3.dp))
                    .background(DapColors.bg),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth(ratio.coerceIn(0f, 1f))
                        .fillMaxHeight()
                        .background(DapColors.gold),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = buildString {
                        if (total > 0) append("$done / $total 轨")
                        if (currentTrack.isNotBlank()) {
                            if (isNotEmpty()) append(" · ")
                            append(currentTrack)
                        }
                    }.ifBlank { "处理中..." },
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(modifier = Modifier.width(8.dp))
                Surface(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .widthIn(min = 64.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onCancel),
                    shape = RoundedCornerShape(7.dp),
                    color = DapColors.dangerMuted,
                    border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.45f)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Stop,
                            contentDescription = "取消任务",
                            tint = DapColors.danger,
                            modifier = Modifier.size(13.dp),
                        )
                        Text(
                            text = "取消",
                            color = DapColors.danger,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ToolboxDoneCard(
    summary: String,
    outputDir: String,
    onRefreshLibrary: () -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.emeraldMuted,
        border = BorderStroke(0.75.dp, DapColors.emerald.copy(alpha = 0.45f)),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.CheckCircle,
                    contentDescription = null,
                    tint = DapColors.emerald,
                    modifier = Modifier.size(15.dp),
                )
                Text(
                    text = summary,
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    modifier = Modifier.weight(1f),
                )
            }
            if (outputDir.isNotBlank()) {
                Text(
                    text = outputDir,
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                Surface(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .widthIn(min = 104.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onRefreshLibrary),
                    shape = RoundedCornerShape(7.dp),
                    color = DapColors.bg,
                    border = BorderStroke(0.75.dp, DapColors.emerald.copy(alpha = 0.45f)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = "再次刷新曲库",
                            tint = DapColors.emerald,
                            modifier = Modifier.size(14.dp),
                        )
                        Text(
                            text = "再次刷新曲库",
                            color = DapColors.emerald,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ToolboxModePill(
    label: String,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(7.dp),
        color = if (selected) DapColors.elevated else Color.Transparent,
        border = if (selected) BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)) else null,
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (selected) DapColors.gold else DapColors.textSecondary,
                fontSize = 12.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

private fun resolveSafeProgress(raw: Double, done: Int, total: Int): Float {
    val byCount = if (total > 0) (done.toFloat() / total.toFloat()).coerceIn(0f, 1f) else 0f
    if (!raw.isFinite() || raw <= 0.0) return byCount
    val normalized = if (raw > 1.0) (raw / 100.0).toFloat() else raw.toFloat()
    return normalized.coerceIn(0f, 1f)
}

private fun normalizeSacdIsoPath(rawPath: String): String {
    val trimmed = rawPath.trim()
    return if (trimmed.startsWith("sacd-iso://", ignoreCase = true)) {
        val withoutScheme = trimmed.removePrefix("sacd-iso://").removePrefix("SACD-ISO://")
        val withoutFragment = withoutScheme.substringBefore('#').substringBefore('?')
        if (withoutFragment.startsWith("/")) withoutFragment else "/$withoutFragment"
    } else {
        trimmed
    }
}

private fun isSameOrChildPath(candidate: String, root: String): Boolean {
    val c = candidate.trim().replace('\\', '/').trimEnd('/')
    val r = root.trim().replace('\\', '/').trimEnd('/')
    if (c.isEmpty() || r.isEmpty()) return false
    return c.equals(r, ignoreCase = true) || c.startsWith("$r/", ignoreCase = true)
}

private fun discoverStorageRootShortcuts(
    volumes: List<DualStorageVolume>,
    probeMountedRoots: () -> List<String>,
): List<PickerRootShortcut> {
    val byPath = LinkedHashMap<String, PickerRootShortcut>()

    fun addCandidate(rawPath: String, customLabel: String? = null, removableHint: Boolean? = null) {
        val clean = rawPath.trim().replace('\\', '/').trimEnd('/')
        if (clean.isEmpty() || clean == "/storage" || byPath.containsKey(clean)) return
        val dir = File(clean)
        if (!dir.exists() || !dir.isDirectory) return
        val isInternal = clean.startsWith("/storage/emulated", ignoreCase = true) ||
            clean.equals("/sdcard", ignoreCase = true)
        val removable = removableHint ?: !isInternal
        val label = customLabel?.takeIf { it.isNotBlank() } ?: when {
            clean.equals("/storage/external_sd", ignoreCase = true) -> "TF 存储卡"
            removable -> "TF 存储卡 (${clean.substringAfterLast('/')})"
            else -> "机身内置存储"
        }
        byPath[clean] = PickerRootShortcut(
            label = label,
            path = clean,
            isRemovable = removable,
        )
    }

    // 1. Explicit MicroSD primary mount points first
    addCandidate("/storage/external_sd", "TF 存储卡", removableHint = true)

    // 2. Discovered DualStorageVolumes (removable first)
    for (vol in volumes.sortedByDescending { it.removable }) {
        addCandidate(
            rawPath = vol.rootPath,
            customLabel = if (vol.removable) "TF 存储卡" else "机身内置存储",
            removableHint = vol.removable,
        )
    }

    // 3. Probed StorageManager roots & /storage/<UUID> mounts
    for (root in runCatching { probeMountedRoots() }.getOrDefault(emptyList())) {
        addCandidate(root)
    }
    runCatching {
        File("/storage").listFiles()?.forEach { child ->
            val name = child.name
            if (child.isDirectory &&
                !name.equals("emulated", ignoreCase = true) &&
                !name.equals("self", ignoreCase = true) &&
                !name.startsWith(".")
            ) {
                addCandidate(child.absolutePath, removableHint = true)
            }
        }
    }

    // 4. Internal storage fallback
    addCandidate("/storage/emulated/0", "机身内置存储", removableHint = false)

    // Sort removable MicroSD shortcuts ahead of internal storage, and add /Music quick chips if present
    val baseRoots = byPath.values.sortedByDescending { it.isRemovable }
    val withMusicDirs = ArrayList<PickerRootShortcut>(baseRoots.size * 2)
    for (root in baseRoots) {
        withMusicDirs.add(root)
        val musicSub = File(root.path, "Music")
        if (musicSub.exists() && musicSub.isDirectory) {
            val musicPath = musicSub.absolutePath.replace('\\', '/').trimEnd('/')
            if (baseRoots.none { it.path.equals(musicPath, ignoreCase = true) }) {
                withMusicDirs.add(
                    PickerRootShortcut(
                        label = if (root.isRemovable) "TF 音乐" else "内置音乐",
                        path = musicPath,
                        isRemovable = root.isRemovable,
                    ),
                )
            }
        }
    }

    return withMusicDirs.ifEmpty {
        listOf(
            PickerRootShortcut("TF 存储卡", "/storage/external_sd", isRemovable = true),
            PickerRootShortcut("机身内置存储", "/storage/emulated/0", isRemovable = false),
        )
    }
}

private fun resolveInitialBrowseDirectory(
    seedPath: String,
    roots: List<PickerRootShortcut>,
): String {
    val cleanSeed = normalizeSacdIsoPath(seedPath).trim()
    if (cleanSeed.isNotEmpty()) {
        val f = File(cleanSeed)
        val dirCandidate = when {
            f.isDirectory -> f
            f.parentFile?.isDirectory == true -> f.parentFile
            else -> null
        }
        if (dirCandidate != null && dirCandidate.canRead()) {
            return dirCandidate.absolutePath.replace('\\', '/').trimEnd('/')
        }
    }
    val preferredRemovable = roots.firstOrNull { it.isRemovable && !it.path.endsWith("/Music") }
        ?: roots.firstOrNull()
    return preferredRemovable?.path ?: "/storage/emulated/0"
}

private data class DirectoryWalkResult(
    val parentPath: String?,
    val entries: List<ToolboxFsEntry>,
    val errorMessage: String? = null,
)

private val IGNORED_SYSTEM_DIR_NAMES_LOWER = setOf(
    "android",
    "lost.dir",
    "system volume information",
    "\$recycle.bin",
    "alarms",
    "dcim",
    "movies",
    "notifications",
    "pictures",
    "podcasts",
    "ringtones",
    "__macosx",
)

private val OPTIONAL_EMPTY_BOILERPLATE_DIR_NAMES_LOWER = setOf(
    "audiobooks",
    "documents",
    "recordings",
)

private val MUSIC_FOLDER_KEYWORDS_LOWER = listOf(
    "music",
    "hires",
    "hi-res",
    "dsd",
    "sacd",
    "flac",
    "wav",
    "cue",
    "lossless",
    "master",
    "audio",
    "cd",
    "音乐",
    "曲库",
    "无损",
    "母带",
    "古典",
    "分轨",
    "整轨",
    "抓轨",
    "发烧",
    "专辑",
)

private val AUDIO_OR_IMAGE_EXTENSIONS_LOWER = setOf(
    "cue",
    "iso",
    "flac",
    "wav",
    "aiff",
    "aif",
    "dsf",
    "dff",
    "m4a",
    "alac",
    "ape",
    "wv",
    "mp3",
    "ogg",
    "opus",
)

private const val MAX_SHALLOW_FOLDER_PROBES = 160
private const val MAX_SHALLOW_CHILDREN_SCAN = 64

private data class RankedFolderEntry(
    val entry: ToolboxFsEntry,
    val sortTier: Int,
)

private fun localizeToolboxProgressMessage(raw: String, fallback: String): String {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return fallback
    return trimmed
        .replace("Stereo Area", "立体声区", ignoreCase = true)
        .replace("Stereo 2ch", "立体声 2ch", ignoreCase = true)
        .replace("Scarlett Book", "SACD 母盘", ignoreCase = true)
        .replace("Scarlet Book", "SACD 母盘", ignoreCase = true)
        .replace("Master TOC", "母盘目录", ignoreCase = true)
}

private fun localizeToolboxFormatLabel(raw: String): String {
    val upper = raw.trim().uppercase(Locale.US)
    return when {
        upper.isEmpty() || upper == "LOSSLESS" -> "无损"
        upper == "RF64" -> "WAV RF64"
        else -> upper
    }
}

private fun isLikelyMusicFolderName(nameLower: String): Boolean {
    if (nameLower == "music") return true
    return MUSIC_FOLDER_KEYWORDS_LOWER.any { keyword -> nameLower.contains(keyword) }
}

private data class FolderShallowHint(
    val hasAnyVisibleChild: Boolean,
    val hasAudioOrImageChild: Boolean,
)

private fun probeFolderShallowHint(dir: File): FolderShallowHint {
    val names = runCatching { dir.list() }.getOrNull() ?: return FolderShallowHint(false, false)
    var hasVisible = false
    var hasAudioOrImage = false
    var scanned = 0
    for (childName in names) {
        if (childName.isBlank() || childName.startsWith(".") || childName.startsWith("._")) {
            continue
        }
        hasVisible = true
        val dot = childName.lastIndexOf('.')
        if (dot > 0 && dot < childName.lastIndex) {
            val ext = childName.substring(dot + 1).lowercase(Locale.US)
            if (ext in AUDIO_OR_IMAGE_EXTENSIONS_LOWER) {
                hasAudioOrImage = true
                break
            }
        }
        scanned++
        if (scanned >= MAX_SHALLOW_CHILDREN_SCAN) break
    }
    return FolderShallowHint(
        hasAnyVisibleChild = hasVisible,
        hasAudioOrImageChild = hasAudioOrImage,
    )
}

/**
 * Natural string comparator (`"2.cue" < "10.cue"`, `"CD1" < "CD2" < "CD10"`) matching
 * `DualStorageScreen` / Rust `natural_str_cmp`.
 */
private fun naturalCompareNames(a: String, b: String): Int {
    var ia = 0
    var ib = 0
    val lenA = a.length
    val lenB = b.length
    while (ia < lenA && ib < lenB) {
        val ca = a[ia]
        val cb = b[ib]
        if (ca in '0'..'9' && cb in '0'..'9') {
            val startA = ia
            while (ia < lenA && a[ia] == '0') ia++
            val numStartA = ia
            while (ia < lenA && a[ia] in '0'..'9') ia++
            val digitsLenA = ia - numStartA
            val zerosA = numStartA - startA

            val startB = ib
            while (ib < lenB && b[ib] == '0') ib++
            val numStartB = ib
            while (ib < lenB && b[ib] in '0'..'9') ib++
            val digitsLenB = ib - numStartB
            val zerosB = numStartB - startB

            if (digitsLenA != digitsLenB) {
                return digitsLenA.compareTo(digitsLenB)
            }
            for (k in 0 until digitsLenA) {
                val da = a[numStartA + k]
                val db = b[numStartB + k]
                if (da != db) return da.compareTo(db)
            }
            if (ia == lenA && ib == lenB && zerosA != zerosB) {
                return zerosB.compareTo(zerosA)
            }
        } else {
            val la = ca.lowercaseChar()
            val lb = cb.lowercaseChar()
            if (la != lb) return la.compareTo(lb)
            ia++
            ib++
        }
    }
    if (ia < lenA) return 1
    if (ib < lenB) return -1
    return a.compareTo(b)
}

private fun walkDirectoryForCueAndIso(
    dirPath: String,
    roots: List<String>,
    preferredExt: String,
): DirectoryWalkResult {
    val cleanDir = dirPath.trim().replace('\\', '/').trimEnd('/').ifEmpty { "/" }
    val dir = File(cleanDir)

    val matchingRoot = roots
        .map { it.trim().replace('\\', '/').trimEnd('/') }
        .filter { !it.endsWith("/Music", ignoreCase = true) }
        .filter { isSameOrChildPath(cleanDir, it) }
        .minByOrNull { it.length }

    val isVolumeRoot = matchingRoot != null && cleanDir.equals(matchingRoot, ignoreCase = true)

    val computedParent = when {
        isVolumeRoot -> null
        cleanDir == "/" || cleanDir.equals("/storage", ignoreCase = true) -> null
        else -> dir.parentFile?.absolutePath?.replace('\\', '/')?.trimEnd('/')
            ?.takeIf { it.isNotEmpty() && !it.equals("/storage/emulated", ignoreCase = true) && !it.equals("/storage", ignoreCase = true) }
    }

    if (!dir.exists() || !dir.isDirectory) {
        return DirectoryWalkResult(
            parentPath = computedParent,
            entries = emptyList(),
            errorMessage = "目录不存在: $cleanDir",
        )
    }

    val rawChildren = runCatching { dir.listFiles() }.getOrNull()
        ?: return DirectoryWalkResult(
            parentPath = computedParent,
            entries = emptyList(),
            errorMessage = "无法读取该存储目录",
        )

    val rankedFolders = ArrayList<RankedFolderEntry>()
    val files = ArrayList<ToolboxFsEntry>()
    var probedFolders = 0

    for (child in rawChildren) {
        val name = child.name
        if (name.isBlank() || name.startsWith(".") || name.startsWith("._")) {
            continue
        }
        val nameLower = name.trim().lowercase(Locale.ROOT)
        val childPath = child.absolutePath.replace('\\', '/')
        if (child.isDirectory) {
            if (nameLower in IGNORED_SYSTEM_DIR_NAMES_LOWER) {
                continue
            }
            val shouldProbe = nameLower in OPTIONAL_EMPTY_BOILERPLATE_DIR_NAMES_LOWER ||
                probedFolders < MAX_SHALLOW_FOLDER_PROBES
            val hint = if (shouldProbe) {
                probedFolders++
                probeFolderShallowHint(child)
            } else {
                FolderShallowHint(hasAnyVisibleChild = true, hasAudioOrImageChild = false)
            }
            if (nameLower in OPTIONAL_EMPTY_BOILERPLATE_DIR_NAMES_LOWER && !hint.hasAnyVisibleChild) {
                continue
            }

            val sortTier = if (isVolumeRoot) {
                when {
                    nameLower == "music" -> 0
                    hint.hasAudioOrImageChild || (hint.hasAnyVisibleChild && isLikelyMusicFolderName(nameLower)) -> 1
                    hint.hasAnyVisibleChild -> 2
                    else -> 3
                }
            } else {
                when {
                    hint.hasAnyVisibleChild -> 0
                    else -> 1
                }
            }

            rankedFolders.add(
                RankedFolderEntry(
                    entry = ToolboxFsEntry(
                        name = name,
                        path = childPath,
                        isDir = true,
                        extension = "",
                        sizeBytes = 0L,
                    ),
                    sortTier = sortTier,
                ),
            )
        } else if (child.isFile) {
            val ext = child.extension.lowercase(Locale.US)
            if (ext == "cue" || ext == "iso" || ext == "dff") {
                files.add(
                    ToolboxFsEntry(
                        name = name,
                        path = childPath,
                        isDir = false,
                        extension = ext,
                        sizeBytes = runCatching { child.length() }.getOrDefault(0L),
                    ),
                )
            }
        }
    }

    // Put target image/DSD files (.cue / .iso / .dff) right at top, sorted by active tool preference.
    files.sortWith { a, b ->
        val prefCmp = (b.extension == preferredExt).compareTo(a.extension == preferredExt)
        if (prefCmp != 0) prefCmp else naturalCompareNames(a.name, b.name)
    }
    rankedFolders.sortWith { a, b ->
        val tierCmp = a.sortTier.compareTo(b.sortTier)
        if (tierCmp != 0) tierCmp else naturalCompareNames(a.entry.name, b.entry.name)
    }

    val sortedFolders = rankedFolders.map { it.entry }

    return DirectoryWalkResult(
        parentPath = computedParent,
        entries = files + sortedFolders,
        errorMessage = null,
    )
}
