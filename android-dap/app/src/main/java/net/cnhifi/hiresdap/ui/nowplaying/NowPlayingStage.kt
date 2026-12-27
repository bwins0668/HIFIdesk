package net.cnhifi.hiresdap.ui.nowplaying

import android.graphics.Bitmap
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroidSize
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.collectIsDraggedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.MenuBook
import androidx.compose.material.icons.automirrored.rounded.QueueMusic
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.ChevronLeft
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.Contrast
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Favorite
import androidx.compose.material.icons.rounded.FavoriteBorder
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.GraphicEq
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.MyLocation
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PictureAsPdf
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material.icons.rounded.Repeat
import androidx.compose.material.icons.rounded.RepeatOne
import androidx.compose.material.icons.rounded.Save
import androidx.compose.material.icons.rounded.Shuffle
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material.icons.rounded.Timer
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material.icons.rounded.ZoomIn
import androidx.compose.material.icons.rounded.ZoomOut
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableFloatState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.Stable
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.layout
import androidx.compose.foundation.layout.wrapContentHeight
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.core.PdfBookletController
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import net.cnhifi.hiresdap.state.AbCompareSlot
import net.cnhifi.hiresdap.state.AbCompareState
import net.cnhifi.hiresdap.state.AbLoopUiState
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.BookletImageItem
import net.cnhifi.hiresdap.state.BookletPdfItem
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.state.LyricLine
import net.cnhifi.hiresdap.state.MediaAssetsUiState
import net.cnhifi.hiresdap.state.PlaybackMeta
import net.cnhifi.hiresdap.state.TrackBookmark
import net.cnhifi.hiresdap.state.UsbHardwareVolumeState
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.ui.components.formatBitrateLabel
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.components.isDsdAudio
import net.cnhifi.hiresdap.ui.components.isHiResAudio
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.io.File
import java.util.Locale
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.roundToInt

private enum class StageCenterTab(val label: String) {
    COVER("封面"),
    LYRICS("歌词"),
    BOOKLET("画册"),
}

private enum class DeleteConfirmMode {
    IDLE,
    QUICK_ARMED_SINGLE,
    DOCK_SINGLE,
    DOCK_WHOLE_ALBUM,
    DOCK_VIRTUAL_IMAGE,
}

@Immutable
private data class DeleteTargetFileMeta(
    val displayName: String = "",
    val sizeText: String = "",
)

/**
 * Full-Screen Now Playing Stage for HiResDesk Android DAP (`750x1334` = `375x667dp` @ 2x).
 *
 * v4.0.0 Spatial Breathing Redesign (`~302dp` non-cover, `~317dp` Hero 1:1 Cover):
 * - **V01 Flagship Stage (7 Clean Zones)**:
 *   1. `StageTopBar` (`44dp`): Dismiss, Signal Capsule (`源码直通 · 0.0 dB` / `UAC2 · DoP`), Purity, Pure Black.
 *   2. `StageCenterTabSelector` (`38dp`): Flat minimal pills (`封面 | 歌词 | 画册(N)` — hides `画册` when empty).
 *   3. Hero 1:1 Cover inside `weight(1f)` (`~317x317dp`): Tap toggles lyrics or dBFS hairline; long-press toggles dBFS hairline.
 *   4. Clean 2-Line Title & `Artist · Album` block (`~46dp`) + optional borderless `12dp` L/R dBFS hairline (default off).
 *   5. 128-bar `WaveformScrubberCanvas` (`44dp`) + single authoritative monospace spec/clock row (`16dp`).
 *   6. `FlagshipTransportBar` (`58dp`): Loop / Prev / 58dp Gold Play-Pause / Next / Queue.
 *   7. `BottomThumbUtilityBar` (`48dp`): 5 ergonomic one-hand buttons (`收藏 | 目录 | A/B | 定时 | 删除`) +
 *      zero-travel (`0dp`) in-place bottom thumb delete confirmation dock (no center AlertDialog).
 * - **V02 Pure Black Blind Mode**: `#000000` 1.0x overdraw, decluttered center stage, giant `88dp` pocket buttons,
 *   and bottom utility row with `DeleteOutline` wired to the same in-place thumb confirm dock.
 * - **Zero-Recomposition Telemetry**: reads `playbackProgressRatio`, `playbackPositionSecs`, `liveBitrateKbps`,
 *   `peakLeftDbfs`/`peakRightDbfs`, and `scrubFractionState` solely inside leaf composables and `DrawScope`.
 *
 * Strictly ZERO GPU blur, ZERO EQ/DSP controls, ZERO emojis.
 */
@Composable
fun NowPlayingStage(
    viewModel: AppViewModel,
    onDismiss: () -> Unit = { viewModel.setNowPlayingExpanded(false) },
    modifier: Modifier = Modifier,
) {
    val meta by viewModel.playbackMeta.collectAsStateWithLifecycle()
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val abState by viewModel.abCompareState.collectAsStateWithLifecycle()
    val mediaAssetsState by viewModel.mediaAssetsState.collectAsStateWithLifecycle()
    val waveformPeaks by viewModel.waveformPeaks.collectAsStateWithLifecycle()
    val waveformLoading by viewModel.waveformLoading.collectAsStateWithLifecycle()
    val nowPlayingDeleting by viewModel.nowPlayingDeleting.collectAsStateWithLifecycle()
    val usbHwVol by viewModel.usbHwVolumeState.collectAsStateWithLifecycle()
    val onlineLyricsSearching by viewModel.onlineLyricsSearching.collectAsStateWithLifecycle()
    val trackBookmarks by viewModel.currentTrackBookmarks.collectAsStateWithLifecycle()
    val abLoop by viewModel.abLoopState.collectAsStateWithLifecycle()
    val pcConnected by remember(viewModel) {
        viewModel.pcLibraryState.map { it.connected }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    val pcDeviceName by remember(viewModel) {
        viewModel.pcLibraryState.map { it.deviceName.orEmpty() }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = "")
    val colors = DapColors.current

    var activeCenterTab by remember { mutableStateOf(StageCenterTab.COVER) }
    var showSignalPathSheet by remember { mutableStateOf(false) }
    var showQueueSheet by remember { mutableStateOf(false) }
    var showAbCompareSheet by remember { mutableStateOf(false) }
    var showSleepTimerSheet by remember { mutableStateOf(false) }
    var showUsbVolumeSheet by remember { mutableStateOf(false) }
    var showHandoffSheet by remember { mutableStateOf(false) }
    var showAddBookmarkDialog by remember { mutableStateOf(false) }
    var capturedBookmarkSecs by remember { mutableStateOf(0.0) }
    var deleteConfirmMode by remember { mutableStateOf(DeleteConfirmMode.IDLE) }
    var quickDeleteCountdownSecs by remember { mutableIntStateOf(3) }
    var deleteTargetMeta by remember { mutableStateOf(DeleteTargetFileMeta()) }

    // Isolated scrub preview ratio (`Float.NaN` = not scrubbing).
    // NEVER read `.floatValue` in NowPlayingStage root so 60-120Hz drags cause 0% stage recomposition!
    val scrubFractionState = remember { mutableFloatStateOf(Float.NaN) }

    // Hoisted Digital Booklet 2D pan/zoom state (`1.0f` = unzoomed).
    // Only read inside Booklet graphicsLayer/zoom-chip leaf and BackHandler callback.
    val bookletScaleState = remember { mutableFloatStateOf(1f) }
    val bookletOffsetXState = remember { mutableFloatStateOf(0f) }
    val bookletOffsetYState = remember { mutableFloatStateOf(0f) }

    val resetBookletZoom: () -> Unit = remember {
        {
            bookletScaleState.floatValue = 1f
            bookletOffsetXState.floatValue = 0f
            bookletOffsetYState.floatValue = 0f
        }
    }
    val progressProvider = remember(viewModel) { { viewModel.playbackProgressRatio.floatValue } }

    val currentTrack = meta.currentTrack
    val currentTrackId = currentTrack?.id
    val currentAlbumId = currentTrack?.albumId.orEmpty()
    val currentFilePath = currentTrack?.filePath
    val currentCuePath = currentTrack?.cuePath
    val currentStartSecs = currentTrack?.startSecs
    val currentEndSecs = currentTrack?.endSecs
    val cloudStagedPath = meta.cloudStagedFilePath

    // Sliced album title lookup (0% extra recomposition when unrelated library fields update)
    val currentAlbumTitle by remember(viewModel, currentAlbumId) {
        viewModel.libraryState
            .map { st ->
                if (currentAlbumId.isBlank()) {
                    ""
                } else {
                    st.selectedAlbum?.takeIf { it.id == currentAlbumId }?.title
                        ?: st.albums.firstOrNull { it.id == currentAlbumId }?.title
                        ?: st.folderAlbums.firstOrNull { it.id == currentAlbumId }?.title
                        ?: ""
                }
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = "")

    // Local-only delete eligibility & virtual image classification
    val isCloudOrAudition = meta.isAudition ||
        meta.auditionTrack != null ||
        !cloudStagedPath.isNullOrBlank() ||
        currentTrack == null ||
        currentTrack.filePath.startsWith("baidu://", ignoreCase = true) ||
        currentTrack.filePath.startsWith("dap-pending://", ignoreCase = true) ||
        currentTrack.filePath.startsWith("http://", ignoreCase = true) ||
        currentTrack.filePath.startsWith("https://", ignoreCase = true) ||
        currentTrack.filePath.contains("/cloud_stream/", ignoreCase = true) ||
        currentTrack.filePath.contains("\\cloud_stream\\", ignoreCase = true)

    val isIsoTrack = currentTrack != null && (
        currentTrack.filePath.startsWith("sacd-iso://", ignoreCase = true) ||
            currentTrack.filePath.endsWith(".iso", ignoreCase = true)
        )
    val isCueTrack = currentTrack != null && !isIsoTrack && (
        !currentTrack.cuePath.isNullOrBlank() ||
            currentTrack.filePath.startsWith("embedded-cue://", ignoreCase = true) ||
            currentTrack.filePath.endsWith(".cue", ignoreCase = true)
        )
    val isVirtualCueOrIso = isIsoTrack || isCueTrack

    // Lazily load waveform & media assets ONLY while NowPlayingStage is visible in composition,
    // passing full (filePath, cuePath, startSecs, endSecs) and cloud staged file path when streaming.
    LaunchedEffect(
        currentTrackId,
        currentFilePath,
        currentCuePath,
        currentStartSecs,
        currentEndSecs,
        cloudStagedPath,
    ) {
        scrubFractionState.floatValue = Float.NaN
        resetBookletZoom()
        val effectiveAudioPath = resolveEffectiveAudioPath(currentTrack, meta)
        if (effectiveAudioPath.isNotBlank()) {
            viewModel.loadWaveform(
                filePath = effectiveAudioPath,
                cuePath = currentCuePath,
                startSecs = currentStartSecs,
                endSecs = currentEndSecs,
            )
            if (!currentTrackId.isNullOrBlank()) {
                viewModel.loadTrackMediaAssets(currentTrackId, effectiveAudioPath)
            }
        }
    }

    // Auto-disarm delete confirmation & close track-bound A/B sheet whenever track changes or clears
    LaunchedEffect(currentTrackId, isCloudOrAudition, currentTrack == null) {
        deleteConfirmMode = DeleteConfirmMode.IDLE
        quickDeleteCountdownSecs = 3
        deleteTargetMeta = DeleteTargetFileMeta()
        if (currentTrack == null && showAbCompareSheet) {
            showAbCompareSheet = false
        }
    }

    LaunchedEffect(uiPrefs.pureBlackMode) {
        if (uiPrefs.pureBlackMode && bookletScaleState.floatValue > 1.01f) {
            resetBookletZoom()
        }
    }

    // Resolve physical filename & size off main thread when confirm dock opens
    LaunchedEffect(deleteConfirmMode, currentTrackId, currentFilePath, currentCuePath, isVirtualCueOrIso) {
        val isDockVisible = deleteConfirmMode == DeleteConfirmMode.DOCK_SINGLE ||
            deleteConfirmMode == DeleteConfirmMode.DOCK_WHOLE_ALBUM ||
            deleteConfirmMode == DeleteConfirmMode.DOCK_VIRTUAL_IMAGE
        if (!isDockVisible || currentTrack == null) {
            return@LaunchedEffect
        }
        deleteTargetMeta = withContext(Dispatchers.IO) {
            resolveDeleteTargetFileMeta(currentTrack, isVirtualCueOrIso)
        }
    }

    // Auto-disarm idle timers (paused while deletion is actively executing):
    // - Quick-delete in-place pill: 3s countdown (3s -> 2s -> 1s -> disarm)
    // - Full thumb confirm dock: 5s auto-disarm when idle
    LaunchedEffect(deleteConfirmMode, nowPlayingDeleting) {
        if (nowPlayingDeleting || deleteConfirmMode == DeleteConfirmMode.IDLE) {
            return@LaunchedEffect
        }
        if (deleteConfirmMode == DeleteConfirmMode.QUICK_ARMED_SINGLE) {
            for (sec in 3 downTo 1) {
                quickDeleteCountdownSecs = sec
                delay(1_000L)
            }
            deleteConfirmMode = DeleteConfirmMode.IDLE
            quickDeleteCountdownSecs = 3
        } else {
            delay(5_000L)
            deleteConfirmMode = DeleteConfirmMode.IDLE
        }
    }

    val handleDeleteButtonTap: () -> Unit = {
        if (!isCloudOrAudition && !nowPlayingDeleting) {
            when {
                isVirtualCueOrIso -> {
                    // Case B: Whole-disc .cue / embedded-cue:// / SACD .iso ALWAYS uses explicit dock
                    deleteConfirmMode = DeleteConfirmMode.DOCK_VIRTUAL_IMAGE
                }
                uiPrefs.quickNowPlayingDelete -> {
                    // Case A (Power-User Quick Delete): Tap 1 arms in-place 3s pill; Tap 2 executes delete
                    if (deleteConfirmMode == DeleteConfirmMode.QUICK_ARMED_SINGLE) {
                        viewModel.deleteCurrentPlayingTrack(
                            scope = "singleTrack",
                            onDone = { deleteConfirmMode = DeleteConfirmMode.IDLE },
                        )
                    } else {
                        quickDeleteCountdownSecs = 3
                        deleteConfirmMode = DeleteConfirmMode.QUICK_ARMED_SINGLE
                    }
                }
                else -> {
                    // Case A (Default): Tap 1 swaps bottom thumb zone into explicit confirm dock
                    deleteConfirmMode = DeleteConfirmMode.DOCK_SINGLE
                }
            }
        }
    }

    val isDeleteDockOpen = deleteConfirmMode == DeleteConfirmMode.DOCK_SINGLE ||
        deleteConfirmMode == DeleteConfirmMode.DOCK_WHOLE_ALBUM ||
        deleteConfirmMode == DeleteConfirmMode.DOCK_VIRTUAL_IMAGE

    // Layered BackHandler:
    // (1) Cancel armed in-place delete confirmation (unless deletion is actively mid-flight)
    // (2) Dismiss open AbCompareSheet, QueueSheet, or SignalPathSheet
    // (3) If Booklet is zoomed > 1.01f, reset zoom to 1.0f
    // (4) If center tab is LYRICS or BOOKLET, return to COVER
    // (5) Otherwise dismiss NowPlayingStage
    BackHandler(enabled = true) {
        when {
            deleteConfirmMode != DeleteConfirmMode.IDLE -> {
                if (!nowPlayingDeleting) {
                    deleteConfirmMode = DeleteConfirmMode.IDLE
                }
            }
            showAddBookmarkDialog -> showAddBookmarkDialog = false
            showSleepTimerSheet -> showSleepTimerSheet = false
            showUsbVolumeSheet -> showUsbVolumeSheet = false
            showAbCompareSheet -> showAbCompareSheet = false
            showQueueSheet -> showQueueSheet = false
            showSignalPathSheet -> showSignalPathSheet = false
            !uiPrefs.pureBlackMode &&
                activeCenterTab == StageCenterTab.BOOKLET &&
                bookletScaleState.floatValue > 1.01f -> {
                resetBookletZoom()
            }
            !uiPrefs.pureBlackMode &&
                (activeCenterTab == StageCenterTab.LYRICS || activeCenterTab == StageCenterTab.BOOKLET) -> {
                resetBookletZoom()
                activeCenterTab = StageCenterTab.COVER
            }
            else -> onDismiss()
        }
    }

    val effectiveDuration = meta.durationSecs.takeIf { it > 0.0 }
        ?: currentTrack?.durationSecs?.takeIf { it > 0.0 }
        ?: 0.0
    val bookmarkFractions = remember(trackBookmarks, effectiveDuration) {
        if (trackBookmarks.isEmpty() || effectiveDuration <= 0.0) {
            FloatArray(0)
        } else {
            FloatArray(trackBookmarks.size) { i ->
                (trackBookmarks[i].positionSecs / effectiveDuration).toFloat().coerceIn(0f, 1f)
            }
        }
    }
    val abStartFraction = remember(abLoop, effectiveDuration) {
        val a = abLoop.pointASecs
        if (a != null && effectiveDuration > 0.0 && abLoop.mode != "off") {
            (a / effectiveDuration).toFloat().coerceIn(0f, 1f)
        } else {
            Float.NaN
        }
    }
    val abEndFraction = remember(abLoop, effectiveDuration) {
        val b = abLoop.pointBSecs
        if (b != null && effectiveDuration > 0.0 && abLoop.mode == "looping") {
            (b / effectiveDuration).toFloat().coerceIn(0f, 1f)
        } else {
            Float.NaN
        }
    }
    val showAbStrip = abState.active || abState.slotA != null || abState.slotB != null
    val hasLocalTrack = currentTrack != null && !isCloudOrAudition

    val sourceRate = meta.signalPath.sourceSampleRate.takeIf { it > 0 }
        ?: currentTrack?.sampleRate?.takeIf { it > 0 }
        ?: meta.sampleRate
    val sourceBits = meta.signalPath.sourceBitDepth.takeIf { it > 0 }
        ?: currentTrack?.bitDepth?.takeIf { it > 0 }
        ?: meta.bitDepth
    val sourceFormat = meta.signalPath.sourceCodec.ifBlank {
        currentTrack?.format ?: meta.codecInfo
    }
    val fallbackBitrateKbps = meta.signalPath.sourceBitrateKbps.takeIf { it > 0 }
        ?: currentTrack?.bitrateKbps ?: 0

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(colors.bg)
            .statusBarsPadding()
            .navigationBarsPadding(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 14.dp, vertical = 4.dp),
            verticalArrangement = Arrangement.SpaceBetween,
        ) {
            // Zone 1 (44dp): Dismiss + Center Signal Capsule (+ UAC HW Vol chip) + Handoff + Purity + Pure Black
            StageTopBar(
                meta = meta,
                usbHwVol = usbHwVol,
                pureBlackMode = uiPrefs.pureBlackMode,
                pcConnected = pcConnected,
                onDismiss = onDismiss,
                onOpenSignalPath = { showSignalPathSheet = true },
                onOpenUsbVolume = { showUsbVolumeSheet = true },
                onOpenHandoff = { showHandoffSheet = true },
                onInspectPurity = {
                    val track = meta.currentTrack
                    val targetPath = resolveEffectiveAudioPath(track, meta)
                    if (targetPath.isNotBlank()) {
                        viewModel.inspectPurity(
                            filePath = targetPath,
                            trackTitle = meta.activeTitle,
                            cuePath = track?.cuePath,
                            startSecs = track?.startSecs,
                            endSecs = track?.endSecs,
                        )
                    }
                },
                onTogglePureBlack = { viewModel.setPureBlackMode(!uiPrefs.pureBlackMode) },
            )

            if (uiPrefs.pureBlackMode) {
                // ============================================================
                // V02 PURE BLACK ZERO-POWER BLIND OPERATION MODE (#000000 1.0x)
                // ============================================================
                PureBlackBlindCenterStage(
                    viewModel = viewModel,
                    meta = meta,
                    albumTitle = currentAlbumTitle,
                    waveformPeaks = waveformPeaks,
                    waveformLoading = waveformLoading,
                    durationSecs = effectiveDuration,
                    scrubFractionState = scrubFractionState,
                    onJumpAlbum = if (hasLocalTrack) {
                        { viewModel.jumpToCurrentTrackAlbum() }
                    } else {
                        null
                    },
                    peakMeterEnabled = uiPrefs.peakMeterEnabled,
                    bookmarkFractions = bookmarkFractions,
                    abStartFraction = abStartFraction,
                    abEndFraction = abEndFraction,
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                )

                if (showAbStrip) {
                    PressingAbDockedStrip(
                        viewModel = viewModel,
                        abState = abState,
                        modifier = Modifier.padding(bottom = 4.dp),
                    )
                }

                // Bottom Pocket Transport or In-Place Thumb Delete Confirm Dock
                if (isDeleteDockOpen && currentTrack != null) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 144.dp),
                        contentAlignment = Alignment.BottomCenter,
                    ) {
                        ThumbDeleteConfirmDock(
                            mode = deleteConfirmMode,
                            track = currentTrack,
                            albumTitle = currentAlbumTitle,
                            fileMeta = deleteTargetMeta,
                            queueTotal = meta.queueTotal,
                            deleting = nowPlayingDeleting,
                            canDeleteWholeAlbum = currentTrack.albumId.isNotBlank() &&
                                !currentTrack.id.startsWith("adhoc-"),
                            onCancel = {
                                if (!nowPlayingDeleting) {
                                    deleteConfirmMode = DeleteConfirmMode.IDLE
                                }
                            },
                            onSwitchToWholeAlbum = {
                                if (!nowPlayingDeleting) {
                                    deleteConfirmMode = DeleteConfirmMode.DOCK_WHOLE_ALBUM
                                }
                            },
                            onSwitchToSingleTrack = {
                                if (!nowPlayingDeleting) {
                                    deleteConfirmMode = DeleteConfirmMode.DOCK_SINGLE
                                }
                            },
                            onConfirmDelete = { scope ->
                                viewModel.deleteCurrentPlayingTrack(
                                    scope = scope,
                                    onDone = { deleteConfirmMode = DeleteConfirmMode.IDLE },
                                )
                            },
                        )
                    }
                } else {
                    PureBlackPocketTransport(
                        meta = meta,
                        showDeleteButton = !isCloudOrAudition,
                        quickDeleteArmed = deleteConfirmMode == DeleteConfirmMode.QUICK_ARMED_SINGLE,
                        quickDeleteCountdownSecs = quickDeleteCountdownSecs,
                        deleting = nowPlayingDeleting,
                        onPrev = { viewModel.prevTrack() },
                        onTogglePlayOrCancelBuffer = {
                            if (meta.buffering) {
                                viewModel.cancelCloudStream()
                            } else {
                                viewModel.togglePlay()
                            }
                        },
                        onNext = { viewModel.nextTrack() },
                        onCycleLoop = { viewModel.cycleLoopMode() },
                        onOpenQueue = { showQueueSheet = true },
                        onCycleGracefulStop = { showSleepTimerSheet = true },
                        onDeleteClick = handleDeleteButtonTap,
                    )
                }
            } else {
                // ============================================================
                // V01 FLAGSHIP STAGE (7 Breathable Zones, ~317dp Hero Cover)
                // ============================================================
                val bookletImageCount = mediaAssetsState.assets?.bookletImages?.size ?: 0
                val bookletPdfCount = mediaAssetsState.assets?.bookletPdfs?.size ?: 0
                val bookletCount = bookletImageCount + bookletPdfCount
                val hasLyrics = !mediaAssetsState.assets?.syncedLyrics.isNullOrEmpty() ||
                    !mediaAssetsState.assets?.plainLyrics.isNullOrBlank()

                // Zone 2 (44dp): Slim Flat Minimal Pill Tabs
                StageCenterTabSelector(
                    activeTab = activeCenterTab,
                    bookletCount = bookletCount,
                    onSelectTab = { nextTab ->
                        if (nextTab != StageCenterTab.BOOKLET) {
                            resetBookletZoom()
                        }
                        activeCenterTab = nextTab
                    },
                )

                // Zone 3 + Zone 4 (Cover Tab) or Full-Viewport Lyrics / Digital Booklet
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                ) {
                    when (activeCenterTab) {
                        StageCenterTab.COVER -> {
                            FlagshipCoverTab(
                                viewModel = viewModel,
                                meta = meta,
                                albumTitle = currentAlbumTitle,
                                isIsoTrack = isIsoTrack,
                                isCueTrack = isCueTrack,
                                peakMeterEnabled = uiPrefs.peakMeterEnabled,
                                onTapCover = {
                                    if (hasLyrics) {
                                        activeCenterTab = StageCenterTab.LYRICS
                                    } else {
                                        viewModel.setPeakMeterEnabled(!uiPrefs.peakMeterEnabled)
                                    }
                                },
                                onTogglePeakMeter = {
                                    viewModel.setPeakMeterEnabled(!uiPrefs.peakMeterEnabled)
                                },
                                onJumpAlbum = if (hasLocalTrack) {
                                    { viewModel.jumpToCurrentTrackAlbum() }
                                } else {
                                    null
                                },
                            )
                        }

                        StageCenterTab.LYRICS -> {
                            SyncedLyricsTab(
                                viewModel = viewModel,
                                meta = meta,
                                mediaAssetsState = mediaAssetsState,
                                onlineLyricsSearching = onlineLyricsSearching,
                                bookletCount = bookletCount,
                                onOpenBooklet = { activeCenterTab = StageCenterTab.BOOKLET },
                            )
                        }

                        StageCenterTab.BOOKLET -> {
                            DigitalBookletTab(
                                mediaAssetsState = mediaAssetsState,
                                scaleState = bookletScaleState,
                                offsetXState = bookletOffsetXState,
                                offsetYState = bookletOffsetYState,
                                onResetZoom = resetBookletZoom,
                            )
                        }
                    }
                }

                // Zone 5 (60dp): 128-Bar Waveform (44dp) + Single Authoritative Spec/Clock Row (16dp)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 2.dp),
                ) {
                    WaveformScrubberCanvas(
                        peaks = waveformPeaks,
                        progressProvider = progressProvider,
                        durationSecs = effectiveDuration,
                        enabled = meta.hasActiveTrack && effectiveDuration > 0.0,
                        onSeekFraction = { frac ->
                            if (effectiveDuration > 0.0) {
                                viewModel.seekTo(frac.toDouble() * effectiveDuration)
                            }
                        },
                        targetBarCount = 128,
                        isLoading = waveformLoading,
                        scrubFractionState = scrubFractionState,
                        height = 44.dp,
                        bookmarkFractions = bookmarkFractions,
                        abStartFraction = abStartFraction,
                        abEndFraction = abEndFraction,
                    )

                    PlaybackClockRow(
                        viewModel = viewModel,
                        durationSecs = effectiveDuration,
                        scrubFractionState = scrubFractionState,
                        sourceFormat = sourceFormat,
                        sourceSampleRate = sourceRate,
                        sourceBitDepth = sourceBits,
                        fallbackBitrateKbps = fallbackBitrateKbps,
                        ramPreloadActive = meta.ramPreloadActive,
                        hasActiveTrack = meta.hasActiveTrack,
                    )

                    if (meta.hasActiveTrack) {
                        BookmarkAndAbLoopBar(
                            abLoop = abLoop,
                            bookmarks = trackBookmarks,
                            canAddBookmark = hasLocalTrack,
                            onCycleAbLoop = { viewModel.cycleAbLoop() },
                            onClearAbLoop = { viewModel.clearAbLoop() },
                            onRequestAddBookmark = {
                                capturedBookmarkSecs = viewModel.playbackPositionSecs.doubleValue.coerceAtLeast(0.0)
                                showAddBookmarkDialog = true
                            },
                            onSeekBookmark = { secs -> viewModel.seekTo(secs) },
                            onDeleteBookmark = { id -> viewModel.deleteTrackBookmark(id) },
                        )
                    }
                }

                // Docked V07 Pressing A/B Blind Comparator Strip (only when A/B is active)
                if (showAbStrip) {
                    PressingAbDockedStrip(
                        viewModel = viewModel,
                        abState = abState,
                        modifier = Modifier.padding(top = 2.dp),
                    )
                }

                // Zones 6 + 7 (~106dp): In-Place Swap into ThumbDeleteConfirmDock when armed
                if (isDeleteDockOpen && currentTrack != null) {
                    ThumbDeleteConfirmDock(
                        mode = deleteConfirmMode,
                        track = currentTrack,
                        albumTitle = currentAlbumTitle,
                        fileMeta = deleteTargetMeta,
                        queueTotal = meta.queueTotal,
                        deleting = nowPlayingDeleting,
                        canDeleteWholeAlbum = currentTrack.albumId.isNotBlank() &&
                            !currentTrack.id.startsWith("adhoc-"),
                        onCancel = {
                            if (!nowPlayingDeleting) {
                                deleteConfirmMode = DeleteConfirmMode.IDLE
                            }
                        },
                        onSwitchToWholeAlbum = {
                            if (!nowPlayingDeleting) {
                                deleteConfirmMode = DeleteConfirmMode.DOCK_WHOLE_ALBUM
                            }
                        },
                        onSwitchToSingleTrack = {
                            if (!nowPlayingDeleting) {
                                deleteConfirmMode = DeleteConfirmMode.DOCK_SINGLE
                            }
                        },
                        onConfirmDelete = { scope ->
                            viewModel.deleteCurrentPlayingTrack(
                                scope = scope,
                                onDone = { deleteConfirmMode = DeleteConfirmMode.IDLE },
                            )
                        },
                        modifier = Modifier.padding(top = 2.dp),
                    )
                } else {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 2.dp),
                    ) {
                        // Zone 6 (58dp): Flagship Transport Bar
                        FlagshipTransportBar(
                            meta = meta,
                            onCycleLoop = { viewModel.cycleLoopMode() },
                            onPrev = { viewModel.prevTrack() },
                            onTogglePlayOrCancelBuffer = {
                                if (meta.buffering) {
                                    viewModel.cancelCloudStream()
                                } else {
                                    viewModel.togglePlay()
                                }
                            },
                            onNext = { viewModel.nextTrack() },
                            onOpenQueue = { showQueueSheet = true },
                        )

                        // Zone 7 (48dp): One-Hand Bottom Thumb Utility Bar
                        BottomThumbUtilityBar(
                            isFavorite = currentTrack?.isFavorite == true,
                            canLocalActions = hasLocalTrack,
                            abActive = showAbStrip,
                            gracefulStopMode = meta.gracefulStopMode,
                            gracefulStopTargetAt = meta.gracefulStopTargetAt,
                            showDeleteButton = !isCloudOrAudition,
                            quickDeleteArmed = deleteConfirmMode == DeleteConfirmMode.QUICK_ARMED_SINGLE,
                            quickDeleteCountdownSecs = quickDeleteCountdownSecs,
                            deleting = nowPlayingDeleting,
                            onToggleFavorite = {
                                currentTrack?.id?.takeIf { it.isNotBlank() }?.let { id ->
                                    viewModel.toggleTrackFavorite(id)
                                }
                            },
                            onJumpFolder = { viewModel.jumpToCurrentTrackFolder() },
                            onOpenAbCompare = { showAbCompareSheet = true },
                            onCycleGracefulStop = { showSleepTimerSheet = true },
                            onTogglePeakMeter = {
                                viewModel.setPeakMeterEnabled(!uiPrefs.peakMeterEnabled)
                            },
                            onDeleteClick = handleDeleteButtonTap,
                        )
                    }
                }
            }
        }
    }

    if (showSignalPathSheet) {
        SignalPathSheet(
            viewModel = viewModel,
            onDismiss = { showSignalPathSheet = false },
        )
    }

    if (showQueueSheet) {
        QueueSheet(
            viewModel = viewModel,
            onDismiss = { showQueueSheet = false },
        )
    }

    if (showAbCompareSheet && currentTrack != null) {
        AlternateMasteringsSheet(
            viewModel = viewModel,
            currentTrack = currentTrack,
            onDismiss = { showAbCompareSheet = false },
        )
    }

    if (showSleepTimerSheet) {
        SleepTimerSheet(
            activeMode = meta.gracefulStopMode,
            targetAtEpochSecs = meta.gracefulStopTargetAt,
            onSelectMode = { mode ->
                viewModel.setGracefulStop(mode)
                showSleepTimerSheet = false
            },
            onDismiss = { showSleepTimerSheet = false },
        )
    }

    if (showUsbVolumeSheet && usbHwVol.supported) {
        UsbHardwareVolumeSheet(
            deviceName = meta.activeDeviceName.ifBlank { "外置 USB-C 解码器" },
            vol = usbHwVol,
            onSetDb = { db -> viewModel.setUsbHardwareVolumeDb(db) },
            onStep = { delta -> viewModel.stepUsbHardwareVolume(delta, 1.5f) },
            onToggleMute = { viewModel.toggleUsbHardwareMute() },
            onDismiss = { showUsbVolumeSheet = false },
        )
    }

    if (showHandoffSheet && pcConnected) {
        CrossDeviceHandoffSheet(
            pcDeviceName = pcDeviceName.ifBlank { "已配对电脑" },
            onPushToPc = {
                showHandoffSheet = false
                viewModel.handoffPlaybackToPc()
            },
            onPickupFromPc = {
                showHandoffSheet = false
                viewModel.handoffPlaybackFromPc()
            },
            onDismiss = { showHandoffSheet = false },
        )
    }

    if (showAddBookmarkDialog) {
        AddTrackBookmarkDialog(
            positionSecs = capturedBookmarkSecs,
            onDismiss = { showAddBookmarkDialog = false },
            onConfirm = { label ->
                viewModel.addCurrentTrackBookmark(
                    label = label,
                    positionSecs = capturedBookmarkSecs,
                )
                showAddBookmarkDialog = false
            },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun CrossDeviceHandoffSheet(
    pcDeviceName: String,
    onPushToPc: () -> Unit,
    onPickupFromPc: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = DapColors.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.surface,
        contentColor = colors.textPrimary,
        scrimColor = colors.scrim,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 16.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = "跨端听歌接力 · $pcDeviceName",
                color = colors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Surface(
                onClick = onPushToPc,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp),
                shape = RoundedCornerShape(10.dp),
                color = colors.goldMuted,
                border = BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.55f)),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SwapHoriz,
                        contentDescription = null,
                        tint = colors.gold,
                        modifier = Modifier.size(18.dp),
                    )
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "推送至电脑续播",
                            color = colors.gold,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "将当前曲目与播放进度无缝交接至电脑，并暂停本机",
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                }
            }
            Surface(
                onClick = onPickupFromPc,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp),
                shape = RoundedCornerShape(10.dp),
                color = colors.elevated,
                border = BorderStroke(0.75.dp, colors.border),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.PlayArrow,
                        contentDescription = null,
                        tint = colors.textPrimary,
                        modifier = Modifier.size(18.dp),
                    )
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "接力电脑当前播放",
                            color = colors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "优先匹配本机无损曲库，未下载时自动无线直连续播",
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                }
            }
            Spacer(modifier = Modifier.height(6.dp))
        }
    }
}

// ============================================================================
// Zone 1: Top Bar (Dismiss, Signal Capsule, Master Purity, Pure Black Mode)
// ============================================================================

@Composable
private fun StageTopBar(
    meta: PlaybackMeta,
    usbHwVol: UsbHardwareVolumeState,
    pureBlackMode: Boolean,
    pcConnected: Boolean,
    onDismiss: () -> Unit,
    onOpenSignalPath: () -> Unit,
    onOpenUsbVolume: () -> Unit,
    onOpenHandoff: () -> Unit,
    onInspectPurity: () -> Unit,
    onTogglePureBlack: () -> Unit,
) {
    val colors = DapColors.current
    val isMixerFallback = meta.signalPath.quality.equals("osMixerResampled", ignoreCase = true) ||
        meta.activeOutputChannel.contains("fallback", ignoreCase = true) ||
        !meta.deviceFallbackReason.isNullOrBlank()
    val isUac2Exclusive = !isMixerFallback && meta.usbUac2Active
    val isDirectHardware = !isMixerFallback && !isUac2Exclusive && (
        meta.directHardwareActive ||
            meta.exclusiveActive ||
            meta.signalPath.exclusiveActive
        )
    val isBitPerfectBypass = isUac2Exclusive || isDirectHardware
    val effectivePurityPath = resolveEffectiveAudioPath(meta.currentTrack, meta)
    val canInspectPurity = !meta.isAudition && effectivePurityPath.isNotBlank()

    val sourceRate = meta.signalPath.sourceSampleRate.takeIf { it > 0 }
        ?: meta.currentTrack?.sampleRate?.takeIf { it > 0 }
        ?: meta.sampleRate
    val sourceCodec = meta.signalPath.sourceCodec.ifBlank {
        meta.currentTrack?.format ?: meta.codecInfo
    }
    val isNativeDsd = isUac2Exclusive &&
        !meta.dopActive &&
        meta.dsdOutputMode.equals("native", ignoreCase = true) &&
        meta.hasActiveTrack &&
        isDsdAudio(sourceRate, sourceCodec)

    val exclusivePillText = when {
        isUac2Exclusive && meta.dopActive -> "UAC2 独占 · DoP"
        isNativeDsd -> "UAC2 独占 · 原生 DSD"
        isUac2Exclusive -> "UAC2 独占"
        isDirectHardware && meta.dopActive -> "硬件直通 · DoP"
        isDirectHardware -> "硬件直通"
        meta.hasActiveTrack -> "系统混音"
        else -> "待机"
    }
    val pillAccent = if (isBitPerfectBypass) {
        colors.emerald
    } else {
        colors.amber
    }
    val pillBg = if (isBitPerfectBypass) {
        colors.emeraldMuted
    } else {
        colors.amberMuted
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        // Dismiss Chevron (44dp touch target)
        IconButton(
            onClick = onDismiss,
            modifier = Modifier.size(44.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.KeyboardArrowDown,
                contentDescription = "收起播放页",
                tint = colors.textPrimary,
                modifier = Modifier.size(25.dp),
            )
        }

        // Live Signal Capsule (+ compact UAC hardware register dB pill when active)
        Row(
            modifier = Modifier
                .weight(1f, fill = false)
                .padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Box(
                modifier = Modifier
                    .weight(1f, fill = false)
                    .height(44.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .clickable(onClick = onOpenSignalPath),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = pillBg,
                    border = BorderStroke(0.75.dp, pillAccent.copy(alpha = 0.45f)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .background(pillAccent, CircleShape),
                        )
                        Text(
                            text = exclusivePillText,
                            color = pillAccent,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(
                                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                platformStyle = PlatformTextStyle(includeFontPadding = false),
                            ),
                        )
                    }
                }
            }

            if (isUac2Exclusive && usbHwVol.supported) {
                val volText = if (usbHwVol.muted) {
                    "静音"
                } else {
                    String.format(Locale.US, "%.1fdB", usbHwVol.currentDb)
                }
                Box(
                    modifier = Modifier
                        .height(44.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .clickable(onClick = onOpenUsbVolume),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(14.dp),
                        color = if (usbHwVol.muted) colors.amberMuted else colors.goldMuted,
                        border = BorderStroke(
                            0.75.dp,
                            if (usbHwVol.muted) colors.amber.copy(alpha = 0.45f) else colors.gold.copy(alpha = 0.45f),
                        ),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Icon(
                                imageVector = if (usbHwVol.muted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                                contentDescription = "外置解码硬件音量",
                                tint = if (usbHwVol.muted) colors.amber else colors.gold,
                                modifier = Modifier.size(12.dp),
                            )
                            Text(
                                text = volText,
                                color = if (usbHwVol.muted) colors.amber else colors.gold,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                softWrap = false,
                                style = TextStyle(
                                    fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                                ),
                            )
                        }
                    }
                }
            }
        }

        // Right Quick Buttons: Optional Cross-Device Handoff + Audio Source Analysis + Pure Black Toggle
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (pcConnected) {
                IconButton(
                    onClick = onOpenHandoff,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SwapHoriz,
                        contentDescription = "跨端听歌接力",
                        tint = colors.gold,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
            IconButton(
                onClick = onInspectPurity,
                enabled = canInspectPurity,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.GraphicEq,
                    contentDescription = "音源分析",
                    tint = if (canInspectPurity) colors.gold else colors.textMuted.copy(alpha = 0.4f),
                    modifier = Modifier.size(20.dp),
                )
            }

            IconButton(
                onClick = onTogglePureBlack,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Contrast,
                    contentDescription = if (pureBlackMode) "退出纯黑盲操模式" else "进入纯黑盲操模式",
                    tint = if (pureBlackMode) colors.gold else colors.textSecondary,
                    modifier = Modifier.size(20.dp),
                )
            }
        }
    }
}

// ============================================================================
// Zone 2: Slim Flat Minimal Pill Tabs (44dp touch target, ~38dp visual pill, hides 画册 when bookletCount == 0)
// ============================================================================

@Composable
private fun StageCenterTabSelector(
    activeTab: StageCenterTab,
    bookletCount: Int,
    onSelectTab: (StageCenterTab) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val visibleTabs = remember(bookletCount, activeTab) {
        if (bookletCount > 0 || activeTab == StageCenterTab.BOOKLET) {
            listOf(StageCenterTab.COVER, StageCenterTab.LYRICS, StageCenterTab.BOOKLET)
        } else {
            listOf(StageCenterTab.COVER, StageCenterTab.LYRICS)
        }
    }

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(44.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        visibleTabs.forEach { tab ->
            val selected = tab == activeTab
            val isMutedEmptyBooklet = tab == StageCenterTab.BOOKLET && bookletCount == 0
            val label = if (tab == StageCenterTab.BOOKLET && bookletCount > 0) {
                "${tab.label}($bookletCount)"
            } else {
                tab.label
            }

            Box(
                modifier = Modifier
                    .widthIn(min = 68.dp)
                    .fillMaxHeight()
                    .clip(RoundedCornerShape(16.dp))
                    .clickable { onSelectTab(tab) },
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(15.dp),
                    color = if (selected) colors.goldMuted else Color.Transparent,
                    border = if (selected) {
                        BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.45f))
                    } else {
                        null
                    },
                    modifier = Modifier.padding(vertical = 3.dp),
                ) {
                    Text(
                        text = label,
                        color = when {
                            selected -> colors.gold
                            isMutedEmptyBooklet -> colors.textMuted
                            else -> colors.textSecondary
                        },
                        fontSize = 12.sp,
                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(
                            fontFeatureSettings = TABULAR_NUMS_FEATURE,
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 5.dp),
                    )
                }
            }
        }
    }
}

// ============================================================================
// Zone 3 + Zone 4: Hero 1:1 Cover (~317dp) + Clean 2-Line Title/Artist Block
// ============================================================================

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FlagshipCoverTab(
    viewModel: AppViewModel,
    meta: PlaybackMeta,
    albumTitle: String,
    isIsoTrack: Boolean,
    isCueTrack: Boolean,
    peakMeterEnabled: Boolean,
    onTapCover: () -> Unit,
    onTogglePeakMeter: () -> Unit,
    onJumpAlbum: (() -> Unit)?,
) {
    val colors = DapColors.current
    val currentTrack = meta.currentTrack

    Column(
        modifier = Modifier.fillMaxSize(),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        // Zone 3: Hero 1:1 Flagship Album Artwork inside weight(1f) (~317x317dp on 375x667dp).
        // Single tap gently switches to lyrics (or toggles dBFS hairline when no lyrics);
        // long-press always toggles the borderless 12dp dBFS hairline meter.
        BoxWithConstraints(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .padding(vertical = 1.dp),
            contentAlignment = Alignment.Center,
        ) {
            val minFloor = minOf(88.dp, maxHeight)
            val side = minOf(maxHeight, maxWidth * 0.94f).coerceAtLeast(minFloor)

            Surface(
                shape = RoundedCornerShape(12.dp),
                color = colors.surface,
                border = BorderStroke(1.dp, colors.border),
                modifier = Modifier
                    .size(side)
                    .clip(RoundedCornerShape(12.dp))
                    .combinedClickable(
                        onClick = onTapCover,
                        onLongClick = onTogglePeakMeter,
                    ),
            ) {
                AlbumThumbImage(
                    pathOrUrl = meta.activeCoverPathOrUrl,
                    sizeDp = androidx.compose.ui.unit.Dp.Unspecified,
                    isFullStage = true,
                    cornerRadius = 12.dp,
                    contentDescription = meta.activeTitle,
                    modifier = Modifier.fillMaxSize(),
                )
            }
        }

        Spacer(modifier = Modifier.height(4.dp))

        // Zone 4 (>=46dp touch target): Clean Full-Width Title (up to 2 lines) & Artist · Album Block
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 46.dp)
                .clip(RoundedCornerShape(6.dp))
                .then(
                    if (onJumpAlbum != null) {
                        Modifier.clickable(onClick = onJumpAlbum)
                    } else {
                        Modifier
                    },
                ),
            verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
        ) {
            val titleText = when {
                meta.hasActiveTrack -> meta.activeTitle
                meta.buffering -> meta.bufferingText?.takeIf { it.isNotBlank() } ?: "正在连接云端音源..."
                else -> "未播放音轨"
            }

            // Line 1: Full-width 18sp SemiBold track title (maxLines = 2 for classical movements) + clean Disc/CUE/ISO text
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 24.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = titleText,
                    color = colors.textPrimary,
                    fontSize = 18.sp,
                    lineHeight = 23.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )

                val containerLabel = buildList {
                    if (currentTrack != null && currentTrack.discNo > 1) add("Disc ${currentTrack.discNo}")
                    if (isIsoTrack) add("ISO") else if (isCueTrack) add("CUE")
                }.joinToString(" · ")
                if (containerLabel.isNotEmpty()) {
                    Text(
                        text = containerLabel,
                        color = if (isIsoTrack) colors.gold else colors.textSecondary,
                        fontSize = 11.sp,
                        lineHeight = 14.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            // Line 2 (20dp): Full-width 13sp Artist · Album (combined Zone 4 container jumps to Album in Library)
            val artistText = meta.activeArtist.trim()
            val cleanAlbumTitle = albumTitle.trim()
            val subtitleText = when {
                meta.buffering && artistText.isBlank() -> "云端直链缓冲中..."
                artistText.isNotBlank() && cleanAlbumTitle.isNotBlank() -> "$artistText · $cleanAlbumTitle"
                artistText.isNotBlank() -> artistText
                cleanAlbumTitle.isNotBlank() -> cleanAlbumTitle
                meta.hasActiveTrack || meta.buffering ->
                    meta.activeFolderFallbackLabel
                        .trim()
                        .takeIf { it.isNotBlank() }
                        ?.let { "未知艺人 · $it" }
                        ?: if (meta.isAudition) "在线试听音轨" else "本地直通音轨"
                else -> "选择本地曲库或云端直链开始播放"
            }

            Text(
                text = subtitleText,
                color = if (meta.buffering) colors.gold else colors.textSecondary,
                fontSize = 13.sp,
                lineHeight = 20.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 20.dp),
            )
        }

        // 60 FPS full-scale reference dBFS meter (default ON, zero DSP, 0% parent recomposition)
        if (peakMeterEnabled) {
            Spacer(modifier = Modifier.height(4.dp))
            ReferenceLevelMeter60Fps(
                viewModel = viewModel,
                isPlaying = meta.isPlaying,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

// ============================================================================
// 60 FPS Full-Scale Reference dBFS Meter (read-only observation, ZERO DSP)
// ============================================================================

private const val REF_METER_FLOOR_DB = -60f
private const val REF_METER_SETTLED_DB = -59.5f
private const val REF_METER_CLIP_DB = -0.02f
private const val REF_METER_PEAK_DECAY_DB_PER_SEC = 38f
private const val REF_METER_RMS_ATTACK_DB_PER_SEC = 96f
private const val REF_METER_RMS_DECAY_DB_PER_SEC = 26f
private const val REF_METER_HOLD_FALL_DB_PER_SEC = 32f
private const val REF_METER_HOLD_NANOS = 600_000_000L
private const val REF_METER_CLIP_HOLD_NANOS = 500_000_000L
private const val REF_METER_READOUT_NANOS = 83_000_000L // ~12 Hz text refresh

/** Piecewise-linear headroom-expanded reference scale: right edge (1.0) == 0.0 dBFS full scale. */
private val REF_METER_SCALE_DB = floatArrayOf(-54f, -48f, -36f, -24f, -12f, -6f, -3f, -1f, 0f)
private val REF_METER_SCALE_POS = floatArrayOf(0f, 0.06f, 0.17f, 0.32f, 0.52f, 0.68f, 0.81f, 0.92f, 1f)
private val REF_METER_TICK_DB = floatArrayOf(-48f, -24f, -12f, -6f, -3f, 0f)
private val REF_METER_TICK_LABELS = arrayOf("-48", "-24", "-12", "-6", "-3", "0")
private val REF_METER_CHANNELS = arrayOf("L", "R")

private fun meterRmsBodyColor(
    db: Float,
    emerald: Color,
    gold: Color,
    amber: Color,
    danger: Color,
): Color = when {
    db < -12f -> emerald
    db < -4f -> gold
    db < -0.5f -> amber
    else -> danger
}

private fun meterPeakColor(
    db: Float,
    emerald: Color,
    gold: Color,
    amber: Color,
    danger: Color,
): Color = when {
    db < -12f -> emerald
    db < -2f -> gold
    db < REF_METER_CLIP_DB -> amber
    else -> danger
}

private fun DrawScope.drawReferenceMeterChannel(
    y: Float,
    usable: Float,
    rowH: Float,
    needleW: Float,
    peakDb: Float,
    rmsDb: Float,
    holdDb: Float,
    trackColor: Color,
    emerald: Color,
    gold: Color,
    amber: Color,
    danger: Color,
) {
    drawRect(color = trackColor, topLeft = Offset(0f, y), size = Size(usable, rowH))

    val rmsW = referenceMeterFraction(rmsDb) * usable
    val peakW = referenceMeterFraction(peakDb) * usable

    // Primary solid body = audible RMS program loudness energy (never pinned by single-sample peaks)
    if (rmsW > 0f) {
        drawRect(
            color = meterRmsBodyColor(rmsDb, emerald, gold, amber, danger),
            topLeft = Offset(0f, y),
            size = Size(rmsW, rowH),
        )
    }

    // Slender transient peak extension from RMS body up to sample peak
    if (peakW > rmsW) {
        val barH = rowH * 0.44f
        drawRect(
            color = meterPeakColor(peakDb, emerald, gold, amber, danger).copy(alpha = 0.58f),
            topLeft = Offset(rmsW, y + (rowH - barH) * 0.5f),
            size = Size(peakW - rmsW, barH),
        )
    }

    if (holdDb > REF_METER_SETTLED_DB) {
        val hx = (referenceMeterFraction(holdDb) * usable - needleW * 0.5f)
            .coerceIn(0f, (usable - needleW).coerceAtLeast(0f))
        drawRect(
            color = meterPeakColor(holdDb, emerald, gold, amber, danger),
            topLeft = Offset(hx, y),
            size = Size(needleW, rowH),
        )
    }
}

private fun referenceMeterFraction(db: Float): Float {
    if (!db.isFinite() || db <= REF_METER_SCALE_DB[0]) return 0f
    if (db >= 0f) return 1f
    for (i in 1 until REF_METER_SCALE_DB.size) {
        val hi = REF_METER_SCALE_DB[i]
        if (db <= hi) {
            val lo = REF_METER_SCALE_DB[i - 1]
            val t = (db - lo) / (hi - lo)
            val p0 = REF_METER_SCALE_POS[i - 1]
            return p0 + t * (REF_METER_SCALE_POS[i] - p0)
        }
    }
    return 1f
}

private fun sanitizeMeterDb(db: Float): Float =
    if (db.isFinite()) db.coerceIn(REF_METER_FLOOR_DB, 0f) else REF_METER_FLOOR_DB

/** Instant attack, linear dB/s release (sample peak). */
private fun meterBallistic(current: Float, target: Float, releaseDb: Float): Float =
    if (target >= current) target else maxOf(target, current - releaseDb)

/** Bounded smooth attack + crisp release (program RMS body) so single-frame spikes never slam full scale. */
private fun meterRmsBallistic(current: Float, target: Float, attackDb: Float, releaseDb: Float): Float =
    if (target >= current) {
        if (current <= REF_METER_SETTLED_DB) target else minOf(target, current + attackDb)
    } else {
        maxOf(target, current - releaseDb)
    }

/** Primitive float states written by the frame loop and read only in DrawScope / tiny leaves. */
@Stable
private class ReferenceMeterAnimState {
    val peakL = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val peakR = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val rmsL = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val rmsR = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val holdL = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val holdR = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val clipLit = mutableStateOf(false)
    val maxReadout = mutableFloatStateOf(REF_METER_FLOOR_DB)
    val phaseReadout = mutableFloatStateOf(0f)
    val crestReadout = mutableFloatStateOf(0f)
    val stereoActive = mutableStateOf(false)

    fun resetToFloor() {
        peakL.floatValue = REF_METER_FLOOR_DB
        peakR.floatValue = REF_METER_FLOOR_DB
        rmsL.floatValue = REF_METER_FLOOR_DB
        rmsR.floatValue = REF_METER_FLOOR_DB
        holdL.floatValue = REF_METER_FLOOR_DB
        holdR.floatValue = REF_METER_FLOOR_DB
        clipLit.value = false
        maxReadout.floatValue = REF_METER_FLOOR_DB
        phaseReadout.floatValue = 0f
        crestReadout.floatValue = 0f
        stereoActive.value = false
    }
}

/**
 * Full-scale L/R reference level meter (peak + RMS + peak-hold + 0 dBFS clip latch).
 *
 * - Data: `NativeBridge.readLiveLevelMeterPackedSafe()` sampled once per vsync via `withFrameNanos`
 *   (falls back to `viewModel.peakLeftDbfs/peakRightDbfs` when the packed word is 0 while playing).
 * - All animated values are primitive float states read only inside `Canvas` DrawScope, so the
 *   parent `NowPlayingStage` never recomposes on meter ticks. The "MAX" readout is a separate leaf
 *   updated at ~12 Hz; the clip latch leaf recomposes only on latch toggles.
 * - The loop exits (0 fps) once playback stops and every value has decayed below -59.5 dBFS.
 * - Strictly observational: no gain, no EQ, no DSP.
 */
@Composable
private fun ReferenceLevelMeter60Fps(
    viewModel: AppViewModel,
    isPlaying: Boolean,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val anim = remember { ReferenceMeterAnimState() }
    val lifecycleOwner = LocalLifecycleOwner.current
    val lifecycleState by lifecycleOwner.lifecycle.currentStateFlow.collectAsStateWithLifecycle()
    val isLifecycleStarted = lifecycleState.isAtLeast(Lifecycle.State.STARTED)

    LaunchedEffect(isPlaying, isLifecycleStarted) {
        if (!isLifecycleStarted) {
            anim.resetToFloor()
            return@LaunchedEffect
        }
        var lastNanos = 0L
        var holdLUntil = 0L
        var holdRUntil = 0L
        var clipUntil = 0L
        var clipFrameStreak = 0
        var lastReadoutNanos = 0L
        var smoothPhase = 0f
        var smoothCrest = 0f
        var hasStereo = false
        while (true) {
            val now = withFrameNanos { it }
            val dt = if (lastNanos == 0L) 0f else ((now - lastNanos) / 1_000_000_000f).coerceIn(0f, 0.1f)
            lastNanos = now

            var inPkL = REF_METER_FLOOR_DB
            var inPkR = REF_METER_FLOOR_DB
            var inRmsL = REF_METER_FLOOR_DB
            var inRmsR = REF_METER_FLOOR_DB
            if (isPlaying) {
                val packed = NativeBridge.readLiveLevelMeterPackedSafe()
                if (packed == 0L) {
                    inPkL = sanitizeMeterDb(viewModel.peakLeftDbfs.floatValue)
                    inPkR = sanitizeMeterDb(viewModel.peakRightDbfs.floatValue)
                    inRmsL = sanitizeMeterDb(inPkL - 9f)
                    inRmsR = sanitizeMeterDb(inPkR - 9f)
                } else if ((packed ushr 63) != 0L) {
                    inPkL = sanitizeMeterDb(-(packed and 0xFFFFL).toFloat() / 100f)
                    inPkR = sanitizeMeterDb(-((packed ushr 16) and 0xFFFFL).toFloat() / 100f)
                    inRmsL = sanitizeMeterDb(-((packed ushr 32) and 0xFFFFL).toFloat() / 100f)
                    inRmsR = sanitizeMeterDb(-((packed ushr 48) and 0x7FFFL).toFloat() / 100f)
                }
                val stereoPacked = NativeBridge.readLiveStereoTelemetryPackedSafe()
                val (stAct, inPhase, inCrest) = net.cnhifi.hiresdap.state.DapJson.unpackLiveStereoTelemetry(stereoPacked)
                if (stAct) {
                    if (!hasStereo) {
                        smoothPhase = inPhase
                        smoothCrest = inCrest
                        hasStereo = true
                    } else {
                        smoothPhase += (inPhase - smoothPhase) * 0.25f
                        smoothCrest += (inCrest - smoothCrest) * 0.25f
                    }
                } else if (maxOf(inPkL, inPkR) > REF_METER_SETTLED_DB) {
                    val estCrest = (maxOf(inPkL, inPkR) - maxOf(inRmsL, inRmsR)).coerceIn(0f, 48f)
                    smoothCrest += (estCrest - smoothCrest) * 0.25f
                }
            } else {
                hasStereo = false
            }

            val pkL = meterBallistic(anim.peakL.floatValue, inPkL, REF_METER_PEAK_DECAY_DB_PER_SEC * dt)
            val pkR = meterBallistic(anim.peakR.floatValue, inPkR, REF_METER_PEAK_DECAY_DB_PER_SEC * dt)
            val rmL = meterRmsBallistic(
                anim.rmsL.floatValue,
                inRmsL,
                REF_METER_RMS_ATTACK_DB_PER_SEC * dt,
                REF_METER_RMS_DECAY_DB_PER_SEC * dt,
            )
            val rmR = meterRmsBallistic(
                anim.rmsR.floatValue,
                inRmsR,
                REF_METER_RMS_ATTACK_DB_PER_SEC * dt,
                REF_METER_RMS_DECAY_DB_PER_SEC * dt,
            )
            anim.peakL.floatValue = pkL
            anim.peakR.floatValue = pkR
            anim.rmsL.floatValue = rmL
            anim.rmsR.floatValue = rmR

            var hL = anim.holdL.floatValue
            if (pkL >= hL) {
                hL = pkL
                holdLUntil = now + REF_METER_HOLD_NANOS
            } else if (now >= holdLUntil) {
                hL = maxOf(pkL, hL - REF_METER_HOLD_FALL_DB_PER_SEC * dt)
            }
            var hR = anim.holdR.floatValue
            if (pkR >= hR) {
                hR = pkR
                holdRUntil = now + REF_METER_HOLD_NANOS
            } else if (now >= holdRUntil) {
                hR = maxOf(pkR, hR - REF_METER_HOLD_FALL_DB_PER_SEC * dt)
            }
            anim.holdL.floatValue = hL
            anim.holdR.floatValue = hR

            // Require sustained true 0.0 dBFS clipping (>= 3 consecutive vsync frames at >= -0.02 dBFS,
            // or heavy RMS saturation >= -3.5 dBFS) so normal -0.1 dBFS brickwall masters never false-clip.
            val hitFullScale = inPkL >= REF_METER_CLIP_DB || inPkR >= REF_METER_CLIP_DB
            if (hitFullScale) {
                clipFrameStreak += 1
                if (clipFrameStreak >= 3 || maxOf(inRmsL, inRmsR) >= -3.5f) {
                    clipUntil = now + REF_METER_CLIP_HOLD_NANOS
                }
            } else {
                clipFrameStreak = 0
            }
            val clip = now < clipUntil
            if (anim.clipLit.value != clip) anim.clipLit.value = clip

            if (now - lastReadoutNanos >= REF_METER_READOUT_NANOS) {
                lastReadoutNanos = now
                val rounded = (maxOf(hL, hR) * 10f).roundToInt() / 10f
                if (anim.maxReadout.floatValue != rounded) anim.maxReadout.floatValue = rounded
                val roundedPhase = (smoothPhase * 100f).roundToInt() / 100f
                val roundedCrest = (smoothCrest * 10f).roundToInt() / 10f
                if (anim.phaseReadout.floatValue != roundedPhase) anim.phaseReadout.floatValue = roundedPhase
                if (anim.crestReadout.floatValue != roundedCrest) anim.crestReadout.floatValue = roundedCrest
                if (anim.stereoActive.value != hasStereo) anim.stereoActive.value = hasStereo
            }

            if (!isPlaying && !clip &&
                maxOf(maxOf(pkL, pkR), maxOf(rmL, rmR)) < REF_METER_SETTLED_DB &&
                maxOf(hL, hR) < REF_METER_SETTLED_DB
            ) {
                anim.resetToFloor()
                break
            }
        }
    }

    val labelWidth = 10.dp
    val endStopWidth = 1.5.dp
    val trackColor = colors.elevated
    val gridColor = colors.border
    val emerald = colors.emerald
    val gold = colors.gold
    val amber = colors.amber
    val danger = colors.danger
    val endStopIdle = colors.textSecondary

    Column(
        modifier = modifier,
        verticalArrangement = Arrangement.spacedBy(1.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            ReferenceMeterMaxReadoutLeaf(anim = anim)
            ReferenceMeterStereoReadoutLeaf(anim = anim, modifier = Modifier.weight(1f))
            ReferenceMeterClipLatchLeaf(anim = anim)
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(
                modifier = Modifier
                    .width(labelWidth)
                    .fillMaxHeight(),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                for (ch in REF_METER_CHANNELS) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f),
                        contentAlignment = Alignment.CenterStart,
                    ) {
                        Text(
                            text = ch,
                            color = colors.textMuted,
                            fontSize = 7.sp,
                            lineHeight = 7.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Medium,
                            style = TextStyle(
                                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                platformStyle = PlatformTextStyle(includeFontPadding = false),
                            ),
                            modifier = Modifier.wrapContentHeight(unbounded = true),
                        )
                    }
                }
            }

            Canvas(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight(),
            ) {
                val endStopPx = endStopWidth.toPx()
                val usable = (size.width - endStopPx).coerceAtLeast(1f)
                val rowGap = 2.dp.toPx()
                val rowH = ((size.height - rowGap) / 2f).coerceAtLeast(1f)
                val needleW = 2.dp.toPx()
                val hairline = 1.dp.toPx().coerceAtLeast(1f)

                // Reference grid at tick positions (excluding 0 dBFS end-stop)
                for (i in 0 until REF_METER_TICK_DB.size - 1) {
                    val x = referenceMeterFraction(REF_METER_TICK_DB[i]) * usable
                    drawRect(
                        color = gridColor,
                        topLeft = Offset(x, 0f),
                        size = Size(hairline, size.height),
                    )
                }

                drawReferenceMeterChannel(
                    y = 0f,
                    usable = usable,
                    rowH = rowH,
                    needleW = needleW,
                    peakDb = anim.peakL.floatValue,
                    rmsDb = anim.rmsL.floatValue,
                    holdDb = anim.holdL.floatValue,
                    trackColor = trackColor,
                    emerald = emerald,
                    gold = gold,
                    amber = amber,
                    danger = danger,
                )
                drawReferenceMeterChannel(
                    y = rowH + rowGap,
                    usable = usable,
                    rowH = rowH,
                    needleW = needleW,
                    peakDb = anim.peakR.floatValue,
                    rmsDb = anim.rmsR.floatValue,
                    holdDb = anim.holdR.floatValue,
                    trackColor = trackColor,
                    emerald = emerald,
                    gold = gold,
                    amber = amber,
                    danger = danger,
                )

                // 0 dBFS full-scale end-stop
                drawRect(
                    color = if (anim.clipLit.value) danger else endStopIdle,
                    topLeft = Offset(usable, 0f),
                    size = Size(endStopPx, size.height),
                )
            }
        }

        // Static tick labels, centered on their scale positions (never recompose on ticks)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = labelWidth)
                .heightIn(min = 9.dp),
        ) {
            for (i in REF_METER_TICK_DB.indices) {
                val frac = referenceMeterFraction(REF_METER_TICK_DB[i])
                Text(
                    text = REF_METER_TICK_LABELS[i],
                    color = colors.textMuted,
                    fontSize = 8.sp,
                    lineHeight = 9.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    softWrap = false,
                    style = TextStyle(
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                        platformStyle = PlatformTextStyle(includeFontPadding = false),
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .layout { measurable, constraints ->
                            val placeable = measurable.measure(constraints.copy(minWidth = 0))
                            val fullW = constraints.maxWidth
                            val usablePx = (fullW - endStopWidth.roundToPx()).coerceAtLeast(1)
                            layout(fullW, placeable.height) {
                                val center = (usablePx * frac).roundToInt()
                                val x = (center - placeable.width / 2)
                                    .coerceIn(0, (fullW - placeable.width).coerceAtLeast(0))
                                placeable.place(x, 0)
                            }
                        },
                )
            }
        }
    }
}

@Composable
private fun ReferenceMeterMaxReadoutLeaf(
    anim: ReferenceMeterAnimState,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val maxDb = anim.maxReadout.floatValue
    val text = if (maxDb <= REF_METER_SETTLED_DB) {
        "MAX  --.- dBFS"
    } else {
        String.format(Locale.US, "MAX %5.1f dBFS", maxDb)
    }
    Text(
        text = text,
        color = if (maxDb >= REF_METER_CLIP_DB) colors.danger else colors.textSecondary,
        fontSize = 8.sp,
        lineHeight = 10.sp,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        maxLines = 1,
        softWrap = false,
        overflow = TextOverflow.Ellipsis,
        style = TextStyle(
            fontFeatureSettings = TABULAR_NUMS_FEATURE,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
        ),
        modifier = modifier,
    )
}

@Composable
private fun ReferenceMeterStereoReadoutLeaf(
    anim: ReferenceMeterAnimState,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val active = anim.stereoActive.value
    val maxDb = anim.maxReadout.floatValue
    val phase = anim.phaseReadout.floatValue
    val crest = anim.crestReadout.floatValue
    val text = if (!active || maxDb <= REF_METER_SETTLED_DB) {
        "CREST --.- dB · PHASE  -.--"
    } else {
        val sign = if (phase >= 0f) "+" else ""
        String.format(Locale.US, "CREST %4.1f dB · PHASE %s%.2f", crest, sign, phase)
    }
    Text(
        text = text,
        color = if (active && phase < -0.15f) colors.amber else colors.textMuted,
        fontSize = 8.sp,
        lineHeight = 10.sp,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        maxLines = 1,
        softWrap = false,
        overflow = TextOverflow.Ellipsis,
        style = TextStyle(
            fontFeatureSettings = TABULAR_NUMS_FEATURE,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
        ),
        modifier = modifier,
    )
}

@Composable
private fun ReferenceMeterClipLatchLeaf(anim: ReferenceMeterAnimState) {
    val colors = DapColors.current
    val lit = anim.clipLit.value
    Text(
        text = "0 dBFS 顶满",
        color = if (lit) colors.danger else colors.textMuted.copy(alpha = 0.45f),
        fontSize = 8.sp,
        lineHeight = 10.sp,
        fontFamily = FontFamily.Monospace,
        fontWeight = if (lit) FontWeight.Bold else FontWeight.Medium,
        maxLines = 1,
        softWrap = false,
        style = TextStyle(
            fontFeatureSettings = TABULAR_NUMS_FEATURE,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
        ),
    )
}

// ============================================================================
// V01 Tab 2: Synced .lrc Lyrics Stage (Human-Only Drag Pause, Tap to Seek)
// ============================================================================

private fun findActiveLyricIndex(lines: List<LyricLine>, positionSecs: Double): Int {
    if (lines.isEmpty()) return -1
    val effectivePos = positionSecs + 0.15
    if (effectivePos < lines[0].timeSecs) return -1
    var lo = 0
    var hi = lines.lastIndex
    var ans = 0
    while (lo <= hi) {
        val mid = (lo + hi) ushr 1
        if (lines[mid].timeSecs <= effectivePos) {
            ans = mid
            lo = mid + 1
        } else {
            hi = mid - 1
        }
    }
    return ans
}

@Composable
private fun SyncedLyricsTab(
    viewModel: AppViewModel,
    meta: PlaybackMeta,
    mediaAssetsState: MediaAssetsUiState,
    onlineLyricsSearching: Boolean,
    bookletCount: Int,
    onOpenBooklet: () -> Unit,
) {
    val colors = DapColors.current
    val assets = mediaAssetsState.assets
    val syncedLines = assets?.syncedLyrics.orEmpty()
    val plainLyrics = assets?.plainLyrics?.trim().orEmpty()
    val offsetMs = assets?.lyricOffsetMs ?: 0L
    val offsetSecs = offsetMs / 1000.0
    val canSaveLrc = assets?.canSaveLrcToAlbum == true

    if (mediaAssetsState.loading) {
        Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                CircularProgressIndicator(
                    color = colors.gold,
                    strokeWidth = 2.dp,
                    modifier = Modifier.size(24.dp),
                )
                Text(
                    text = "正在读取 .lrc 同步歌词与画册资源...",
                    color = colors.textSecondary,
                    fontSize = 12.sp,
                )
            }
        }
        return
    }

    if (syncedLines.isNotEmpty()) {
        // Isolated 4Hz position reader strictly scoped to SyncedLyricsTab (+ per-track timeline offset)
        val activeIndex by remember(syncedLines, offsetSecs) {
            derivedStateOf {
                findActiveLyricIndex(syncedLines, viewModel.playbackPositionSecs.doubleValue + offsetSecs)
            }
        }

        val listState = rememberLazyListState()

        // CRITICAL FIX: Detect strictly human pointer drag via interactionSource.collectIsDraggedAsState().
        // Programmatic listState.animateScrollToItem(...) NEVER emits DragInteraction, so auto-scroll
        // never pauses itself or flashes "回到当前句" on line advances!
        val isUserDragging by listState.interactionSource.collectIsDraggedAsState()
        var manualScrollPaused by remember(meta.currentTrack?.id) { mutableStateOf(false) }
        var hasInitialSnapped by remember(meta.currentTrack?.id, syncedLines) { mutableStateOf(false) }

        LaunchedEffect(isUserDragging) {
            if (isUserDragging) {
                manualScrollPaused = true
            }
        }

        // Wait until user releases finger AND any post-drag fling decelerates to rest,
        // then hold manual reading mode for 4 seconds before resuming auto-follow.
        LaunchedEffect(manualScrollPaused, isUserDragging, listState.isScrollInProgress) {
            if (manualScrollPaused && !isUserDragging && !listState.isScrollInProgress) {
                delay(4_000L)
                manualScrollPaused = false
            }
        }

        Box(modifier = Modifier.fillMaxSize()) {
            Column(modifier = Modifier.fillMaxSize()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 4.dp, vertical = 3.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    val srcLabel = when (assets?.lyricSource) {
                        "lrcFile" -> "外挂 .lrc"
                        "embedded" -> "内嵌标签"
                        "onlineCache", "onlineLrclib" -> "在线歌词"
                        else -> "时间轴歌词"
                    }
                    Text(
                        text = "$srcLabel · ${syncedLines.size} 行",
                        color = colors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    Text(
                        text = "点击任意行立即跳转",
                        color = colors.textMuted,
                        fontSize = 11.sp,
                    )
                }

                BoxWithConstraints(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                ) {
                    val measuredViewportHeightPx = constraints.maxHeight

                    // Snap cleanly on initial tab mount and viewport-center on line changes
                    // so multi-line bilingual lines stay cleanly positioned at 1/3 viewport height.
                    LaunchedEffect(activeIndex, manualScrollPaused, meta.currentTrack?.id, syncedLines) {
                        if (!manualScrollPaused && activeIndex in syncedLines.indices) {
                            val viewportHeight = listState.layoutInfo.viewportSize.height
                                .takeIf { it > 0 }
                                ?: measuredViewportHeightPx
                            val centerOffset = if (viewportHeight > 0) -(viewportHeight / 3) else 0
                            if (!hasInitialSnapped) {
                                hasInitialSnapped = true
                                listState.scrollToItem(activeIndex, centerOffset)
                            } else {
                                listState.animateScrollToItem(activeIndex, centerOffset)
                            }
                        }
                    }

                    LazyColumn(
                        state = listState,
                        modifier = Modifier.fillMaxSize(),
                        contentPadding = PaddingValues(top = 12.dp, bottom = 56.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        itemsIndexed(
                            items = syncedLines,
                            key = { idx, line -> "${line.timeSecs}_$idx" },
                            contentType = { _, _ -> "synced_lyric_line" },
                        ) { idx, line ->
                            val isActive = idx == activeIndex
                            val isPast = activeIndex >= 0 && idx < activeIndex
                            val segments = remember(line.text) {
                                line.text
                                    .split('\n')
                                    .map { it.trim() }
                                    .filter { it.isNotEmpty() }
                            }
                            val primaryText = segments.firstOrNull() ?: "· · ·"
                            val translationLines = if (segments.size > 1) segments.drop(1) else emptyList()

                            Surface(
                                onClick = {
                                    manualScrollPaused = false
                                    viewModel.seekTo((line.timeSecs - offsetSecs).coerceAtLeast(0.0))
                                },
                                shape = RoundedCornerShape(9.dp),
                                color = if (isActive) colors.elevated else Color.Transparent,
                                border = if (isActive) {
                                    BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.42f))
                                } else {
                                    null
                                },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 44.dp),
                            ) {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = 44.dp)
                                        .padding(horizontal = 10.dp, vertical = 8.dp),
                                    verticalAlignment = if (translationLines.isEmpty()) {
                                        Alignment.CenterVertically
                                    } else {
                                        Alignment.Top
                                    },
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    Text(
                                        text = formatDurationClock((line.timeSecs - offsetSecs).coerceAtLeast(0.0)),
                                        color = if (isActive) colors.gold else colors.textMuted,
                                        fontSize = 11.sp,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Normal,
                                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                        modifier = Modifier
                                            .width(44.dp)
                                            .padding(
                                                top = when {
                                                    translationLines.isEmpty() -> 0.dp
                                                    isActive -> 3.dp
                                                    else -> 2.dp
                                                },
                                            ),
                                    )
                                    Column(
                                        modifier = Modifier.weight(1f),
                                        verticalArrangement = Arrangement.spacedBy(3.dp),
                                    ) {
                                        Text(
                                            text = primaryText,
                                            color = when {
                                                isActive -> colors.textPrimary
                                                isPast -> colors.textMuted
                                                else -> colors.textSecondary
                                            },
                                            fontSize = if (isActive) 15.sp else 13.sp,
                                            lineHeight = if (isActive) 22.sp else 19.sp,
                                            fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Normal,
                                        )
                                        translationLines.forEach { transLine ->
                                            Text(
                                                text = transLine,
                                                color = when {
                                                    isActive -> colors.gold
                                                    isPast -> colors.textMuted
                                                    else -> colors.textMuted
                                                },
                                                fontSize = if (isActive) 13.sp else 12.sp,
                                                lineHeight = if (isActive) 19.sp else 17.sp,
                                                fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Normal,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Compact timeline offset calibration bar (-0.5s / reset / +0.5s + optional save .lrc)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(44.dp)
                        .padding(horizontal = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Surface(
                            onClick = { viewModel.adjustLyricOffsetMs(-500L) },
                            shape = RoundedCornerShape(7.dp),
                            color = colors.surface,
                            border = BorderStroke(0.75.dp, colors.border),
                            modifier = Modifier.height(36.dp),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 9.dp),
                            ) {
                                Text(
                                    text = "-0.5s",
                                    color = colors.textPrimary,
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.Medium,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }

                        val offsetLabel = when {
                            offsetMs == 0L -> "0.0s"
                            offsetMs > 0L -> String.format(Locale.US, "+%.1fs", offsetSecs)
                            else -> String.format(Locale.US, "%.1fs", offsetSecs)
                        }
                        Box(
                            modifier = Modifier
                                .height(36.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable(enabled = offsetMs != 0L) { viewModel.resetLyricOffsetMs() }
                                .padding(horizontal = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "偏移 $offsetLabel",
                                color = if (offsetMs != 0L) colors.gold else colors.textMuted,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = if (offsetMs != 0L) FontWeight.SemiBold else FontWeight.Normal,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }

                        Surface(
                            onClick = { viewModel.adjustLyricOffsetMs(500L) },
                            shape = RoundedCornerShape(7.dp),
                            color = colors.surface,
                            border = BorderStroke(0.75.dp, colors.border),
                            modifier = Modifier.height(36.dp),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 9.dp),
                            ) {
                                Text(
                                    text = "+0.5s",
                                    color = colors.textPrimary,
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.Medium,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }
                    }

                    if (canSaveLrc) {
                        Surface(
                            onClick = { viewModel.saveOnlineLrcToAlbumDir() },
                            shape = RoundedCornerShape(7.dp),
                            color = colors.goldMuted,
                            border = BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.45f)),
                            modifier = Modifier.height(36.dp),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 9.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Save,
                                    contentDescription = null,
                                    tint = colors.gold,
                                    modifier = Modifier.size(13.dp),
                                )
                                Text(
                                    text = "存为 LRC",
                                    color = colors.gold,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }
            }

            if (manualScrollPaused && activeIndex in syncedLines.indices) {
                Surface(
                    onClick = { manualScrollPaused = false },
                    shape = RoundedCornerShape(22.dp),
                    color = colors.elevated,
                    border = BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.5f)),
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .padding(end = 8.dp, bottom = 52.dp)
                        .heightIn(min = 44.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.MyLocation,
                            contentDescription = null,
                            tint = colors.gold,
                            modifier = Modifier.size(14.dp),
                        )
                        Text(
                            text = "回到当前句",
                            color = colors.gold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }
        }
        return
    }

    if (plainLyrics.isNotEmpty()) {
        val plainLines = remember(plainLyrics) { plainLyrics.split(Regex("\\r?\\n")) }
        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            item(key = "plain_lyrics_header", contentType = "plain_lyrics_header") {
                Text(
                    text = "静态歌词 · 不含时间轴",
                    color = colors.textMuted,
                    fontSize = 11.sp,
                    modifier = Modifier.padding(bottom = 6.dp),
                )
            }
            itemsIndexed(
                items = plainLines,
                key = { idx, _ -> "plain_line_$idx" },
                contentType = { _, line -> if (line.isBlank()) "plain_spacer" else "plain_text" },
            ) { _, line ->
                if (line.isBlank()) {
                    Spacer(modifier = Modifier.height(8.dp))
                } else {
                    Text(
                        text = line,
                        color = colors.textPrimary,
                        fontSize = 15.sp,
                        lineHeight = 22.sp,
                    )
                }
            }
        }
        return
    }

    // Empty lyrics state
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 20.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = colors.surface,
                border = BorderStroke(0.75.dp, colors.border),
                modifier = Modifier.size(48.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = Icons.Rounded.MusicNote,
                        contentDescription = null,
                        tint = colors.textMuted,
                        modifier = Modifier.size(22.dp),
                    )
                }
            }
            Text(
                text = if (meta.hasActiveTrack) "当前音轨未附带 .lrc 或内嵌歌词" else "当前未播放音轨",
                color = colors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.Medium,
                textAlign = TextAlign.Center,
            )
            Text(
                text = "支持本地同名 .lrc、内嵌标签及按需在线同步歌词匹配",
                color = colors.textMuted,
                fontSize = 12.sp,
                textAlign = TextAlign.Center,
                lineHeight = 17.sp,
            )
            if (meta.hasActiveTrack) {
                Surface(
                    onClick = { viewModel.fetchOnlineLyrics(forceRefresh = true, silent = false) },
                    enabled = !onlineLyricsSearching,
                    shape = RoundedCornerShape(10.dp),
                    color = colors.goldMuted,
                    border = BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.45f)),
                    modifier = Modifier
                        .padding(top = 4.dp)
                        .heightIn(min = 44.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (onlineLyricsSearching) {
                            CircularProgressIndicator(
                                color = colors.gold,
                                strokeWidth = 1.8.dp,
                                modifier = Modifier.size(14.dp),
                            )
                            Text(
                                text = "正在匹配在线歌词...",
                                color = colors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        } else {
                            Icon(
                                imageVector = Icons.Rounded.CloudDownload,
                                contentDescription = null,
                                tint = colors.gold,
                                modifier = Modifier.size(15.dp),
                            )
                            Text(
                                text = "在线匹配歌词",
                                color = colors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                }
            }
            if (bookletCount > 0) {
                Surface(
                    onClick = onOpenBooklet,
                    shape = RoundedCornerShape(10.dp),
                    color = colors.surface,
                    border = BorderStroke(0.75.dp, colors.border),
                    modifier = Modifier
                        .padding(top = 4.dp)
                        .heightIn(min = 44.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.MenuBook,
                            contentDescription = null,
                            tint = colors.textPrimary,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = "查看数字画册 ($bookletCount 项)",
                            color = colors.textPrimary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            }
        }
    }
}

// ============================================================================
// V01 Tab 3: High-Res Digital Booklet Gallery (2D Pan + Pinch Zoom + Double-Tap)
// ============================================================================

@Composable
private fun DigitalBookletTab(
    mediaAssetsState: MediaAssetsUiState,
    scaleState: MutableFloatState,
    offsetXState: MutableFloatState,
    offsetYState: MutableFloatState,
    onResetZoom: () -> Unit,
) {
    val colors = DapColors.current
    val pages: List<BookletImageItem> = mediaAssetsState.assets?.bookletImages.orEmpty()
    val pdfs: List<BookletPdfItem> = mediaAssetsState.assets?.bookletPdfs.orEmpty()

    if (mediaAssetsState.loading) {
        Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator(
                color = colors.gold,
                strokeWidth = 2.dp,
                modifier = Modifier.size(24.dp),
            )
        }
        return
    }

    if (pages.isEmpty() && pdfs.isEmpty()) {
        LaunchedEffect(Unit) { onResetZoom() }
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 20.dp),
            contentAlignment = Alignment.Center,
        ) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = colors.surface,
                    border = BorderStroke(0.75.dp, colors.border),
                    modifier = Modifier.size(48.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.MenuBook,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(22.dp),
                        )
                    }
                }
                Text(
                    text = "当前专辑未附带数字画册",
                    color = colors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.Medium,
                )
                Text(
                    text = "自动识别专辑及 Booklet / Scans / Artwork 子目录下的 PDF 画册与高清扫描图",
                    color = colors.textMuted,
                    fontSize = 12.sp,
                    textAlign = TextAlign.Center,
                    lineHeight = 17.sp,
                )
            }
        }
        return
    }

    var viewPdfMode by remember(mediaAssetsState.trackId, pdfs.size, pages.size) {
        mutableStateOf(pdfs.isNotEmpty() && pages.isEmpty())
    }
    LaunchedEffect(pdfs.isEmpty(), pages.isEmpty()) {
        if (viewPdfMode && pdfs.isEmpty()) viewPdfMode = false
        if (!viewPdfMode && pages.isEmpty() && pdfs.isNotEmpty()) viewPdfMode = true
    }

    Column(
        modifier = Modifier.fillMaxSize(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        if (pdfs.isNotEmpty() && pages.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(40.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Surface(
                    onClick = {
                        onResetZoom()
                        viewPdfMode = true
                    },
                    shape = RoundedCornerShape(8.dp),
                    color = if (viewPdfMode) colors.goldMuted else colors.surface,
                    border = BorderStroke(
                        0.75.dp,
                        if (viewPdfMode) colors.gold.copy(alpha = 0.5f) else colors.border,
                    ),
                    modifier = Modifier.height(34.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.PictureAsPdf,
                            contentDescription = null,
                            tint = if (viewPdfMode) colors.gold else colors.textSecondary,
                            modifier = Modifier.size(14.dp),
                        )
                        Text(
                            text = "PDF 画册 (${pdfs.size})",
                            color = if (viewPdfMode) colors.gold else colors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = if (viewPdfMode) FontWeight.SemiBold else FontWeight.Medium,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
                Surface(
                    onClick = {
                        onResetZoom()
                        viewPdfMode = false
                    },
                    shape = RoundedCornerShape(8.dp),
                    color = if (!viewPdfMode) colors.goldMuted else colors.surface,
                    border = BorderStroke(
                        0.75.dp,
                        if (!viewPdfMode) colors.gold.copy(alpha = 0.5f) else colors.border,
                    ),
                    modifier = Modifier.height(34.dp),
                ) {
                    Box(
                        contentAlignment = Alignment.Center,
                        modifier = Modifier.padding(horizontal = 10.dp),
                    ) {
                        Text(
                            text = "扫描图 (${pages.size})",
                            color = if (!viewPdfMode) colors.gold else colors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = if (!viewPdfMode) FontWeight.SemiBold else FontWeight.Medium,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            }
        }

        if (viewPdfMode && pdfs.isNotEmpty()) {
            PdfBookletViewer(
                pdfs = pdfs,
                scaleState = scaleState,
                offsetXState = offsetXState,
                offsetYState = offsetYState,
                onResetZoom = onResetZoom,
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
            )
            return
        }

        val pagerState = rememberPagerState(initialPage = 0, pageCount = { pages.size })
        val coroutineScope = rememberCoroutineScope()

        // Reset zoom & pan offsets cleanly whenever the active booklet page changes
        LaunchedEffect(pagerState.currentPage, pages.size) {
            onResetZoom()
        }

        // Threshold-derived boolean so HorizontalPager disables swipe while zoomed (> 1.02f)
        // without recomposing DigitalBookletTab on every 60Hz pinch/pan tick.
        val pagerSwipeEnabled by remember(scaleState) {
            derivedStateOf { scaleState.floatValue <= 1.02f }
        }

        val currentItem = pages[pagerState.currentPage.coerceIn(0, pages.lastIndex)]

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
        // Booklet Meta & Zoom Bar (flattened row — zero nested Surface(border) box-in-box)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.weight(1f),
            ) {
                Text(
                    text = currentItem.fileName,
                    color = colors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                if (currentItem.sizeBytes > 0L) {
                    Text(
                        text = formatBytesSize(currentItem.sizeBytes),
                        color = colors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            Spacer(modifier = Modifier.width(6.dp))

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = "${pagerState.currentPage + 1} / ${pages.size}",
                    color = colors.gold,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )

                BookletZoomToggleChip(
                    scaleState = scaleState,
                    onToggleZoom = {
                        if (scaleState.floatValue > 1.01f) {
                            onResetZoom()
                        } else {
                            scaleState.floatValue = 1.8f
                            offsetXState.floatValue = 0f
                            offsetYState.floatValue = 0f
                        }
                    },
                )
            }
        }

        // Horizontal Swipe + Pinch Zoom + 2D Drag Pan High-Res Pager
        Surface(
            shape = RoundedCornerShape(10.dp),
            color = colors.surface,
            border = BorderStroke(0.75.dp, colors.border),
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            HorizontalPager(
                state = pagerState,
                userScrollEnabled = pagerSwipeEnabled,
                key = { pageIndex -> pages[pageIndex].path.ifBlank { "booklet_page_$pageIndex" } },
                modifier = Modifier.fillMaxSize(),
            ) { pageIndex ->
                val page = pages[pageIndex]
                val isCurrentPage = pageIndex == pagerState.currentPage

                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .clip(RoundedCornerShape(10.dp))
                        .pointerInput(pageIndex, isCurrentPage) {
                            if (!isCurrentPage) return@pointerInput
                            detectTapGestures(
                                onDoubleTap = { tapOffset ->
                                    if (scaleState.floatValue > 1.01f) {
                                        onResetZoom()
                                    } else {
                                        val targetScale = 1.8f
                                        val maxX = ((size.width * (targetScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                        val maxY = ((size.height * (targetScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                        val centerX = size.width * 0.5f
                                        val centerY = size.height * 0.5f
                                        scaleState.floatValue = targetScale
                                        offsetXState.floatValue =
                                            ((centerX - tapOffset.x) * (targetScale - 1f)).coerceIn(-maxX, maxX)
                                        offsetYState.floatValue =
                                            ((centerY - tapOffset.y) * (targetScale - 1f)).coerceIn(-maxY, maxY)
                                    }
                                },
                            )
                        }
                        .pointerInput(pageIndex, isCurrentPage) {
                            if (!isCurrentPage) return@pointerInput
                            // Pinch-to-zoom (2+ fingers at any scale) + 2D drag pan when zoomed (scale > 1.01f).
                            // Leaves 1-finger drag completely unconsumed when unzoomed (scale <= 1.01f)
                            // so HorizontalPager swipes smoothly between pages.
                            awaitEachGesture {
                                awaitFirstDown(requireUnconsumed = false)
                                var zoom = 1f
                                var pan = Offset.Zero
                                var pastTouchSlop = false
                                val touchSlop = viewConfiguration.touchSlop

                                do {
                                    val event = awaitPointerEvent()
                                    val canceled = event.changes.any { it.isConsumed }
                                    if (!canceled) {
                                        val pressedCount = event.changes.count { it.pressed }
                                        val zoomChange = event.calculateZoom()
                                        val panChange = event.calculatePan()

                                        if (!pastTouchSlop) {
                                            zoom *= zoomChange
                                            pan += panChange
                                            val centroidSize = event.calculateCentroidSize(useCurrent = false)
                                            val zoomMotion = abs(1f - zoom) * centroidSize
                                            val panMotion = pan.getDistance()
                                            if (zoomMotion > touchSlop ||
                                                (pressedCount >= 2 && panMotion > touchSlop) ||
                                                (scaleState.floatValue > 1.01f && panMotion > touchSlop)
                                            ) {
                                                pastTouchSlop = true
                                            }
                                        }

                                        if (pastTouchSlop) {
                                            val nextScale = (scaleState.floatValue * zoomChange).coerceIn(1f, 3.5f)
                                            val maxX = ((size.width * (nextScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                            val maxY = ((size.height * (nextScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                            scaleState.floatValue = nextScale
                                            if (nextScale <= 1.01f) {
                                                offsetXState.floatValue = 0f
                                                offsetYState.floatValue = 0f
                                            } else {
                                                offsetXState.floatValue =
                                                    (offsetXState.floatValue + panChange.x).coerceIn(-maxX, maxX)
                                                offsetYState.floatValue =
                                                    (offsetYState.floatValue + panChange.y).coerceIn(-maxY, maxY)
                                            }
                                            if (zoomChange != 1f ||
                                                panChange != Offset.Zero ||
                                                pressedCount >= 2 ||
                                                nextScale > 1.01f
                                            ) {
                                                event.changes.forEach { change ->
                                                    if (change.positionChanged()) {
                                                        change.consume()
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } while (event.changes.any { it.pressed })

                                // Snap near-1.0x pinch release cleanly back to 1.0f so pager swipe re-engages
                                if (scaleState.floatValue < 1.025f) {
                                    scaleState.floatValue = 1f
                                    offsetXState.floatValue = 0f
                                    offsetYState.floatValue = 0f
                                }
                            }
                        }
                        .padding(6.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    AlbumThumbImage(
                        pathOrUrl = page.path,
                        sizeDp = androidx.compose.ui.unit.Dp.Unspecified,
                        isFullStage = true,
                        isBookletPage = true,
                        cornerRadius = 6.dp,
                        contentDescription = page.fileName,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer {
                                val s = if (isCurrentPage) scaleState.floatValue else 1f
                                scaleX = s
                                scaleY = s
                                translationX = if (isCurrentPage) offsetXState.floatValue else 0f
                                translationY = if (isCurrentPage) offsetYState.floatValue else 0f
                            },
                    )
                }
            }
        }

        // Compact Bottom Thumbnail Strip
        if (pages.size > 1) {
            LazyRow(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                itemsIndexed(
                    items = pages,
                    key = { idx, item -> item.path.ifBlank { "booklet_thumb_$idx" } },
                    contentType = { _, _ -> "booklet_thumb" },
                ) { idx, item ->
                    val selected = idx == pagerState.currentPage
                    Surface(
                        onClick = {
                            onResetZoom()
                            coroutineScope.launch { pagerState.animateScrollToPage(idx) }
                        },
                        shape = RoundedCornerShape(6.dp),
                        border = BorderStroke(
                            width = if (selected) 1.5.dp else 0.75.dp,
                            color = if (selected) colors.gold else colors.border,
                        ),
                        modifier = Modifier.size(44.dp),
                    ) {
                        Box(modifier = Modifier.fillMaxSize()) {
                            AlbumThumbImage(
                                pathOrUrl = item.path,
                                sizeDp = 44.dp,
                                isFullStage = false,
                                cornerRadius = 5.dp,
                                contentDescription = item.fileName,
                            )
                            Text(
                                text = String.format(Locale.US, "%02d", idx + 1),
                                color = if (selected) colors.onGold else colors.textPrimary,
                                fontSize = 11.sp,
                                lineHeight = 12.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold,
                                style = TextStyle(
                                    fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                                ),
                                modifier = Modifier
                                    .align(Alignment.BottomEnd)
                                    .padding(2.dp)
                                    .background(
                                        color = if (selected) colors.gold else colors.mediaOverlayScrim,
                                        shape = RoundedCornerShape(3.dp),
                                    )
                                    .padding(horizontal = 3.dp, vertical = 0.5.dp),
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
private fun PdfBookletViewer(
    pdfs: List<BookletPdfItem>,
    scaleState: MutableFloatState,
    offsetXState: MutableFloatState,
    offsetYState: MutableFloatState,
    onResetZoom: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    var selectedPdfIndex by remember(pdfs) { mutableIntStateOf(0) }
    val activePdf = pdfs[selectedPdfIndex.coerceIn(0, pdfs.lastIndex)]
    val controller = remember(activePdf.path) { PdfBookletController(File(activePdf.path)) }
    var pageCount by remember(activePdf.path) { mutableIntStateOf(-1) }

    DisposableEffect(controller) {
        onDispose { controller.close() }
    }

    LaunchedEffect(controller) {
        onResetZoom()
        pageCount = controller.open()
    }

    if (pageCount < 0) {
        Box(modifier = modifier, contentAlignment = Alignment.Center) {
            CircularProgressIndicator(
                color = colors.gold,
                strokeWidth = 2.dp,
                modifier = Modifier.size(22.dp),
            )
        }
        return
    }

    if (pageCount == 0) {
        Box(
            modifier = modifier.padding(horizontal = 20.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = "无法解析该 PDF 画册文件：${activePdf.fileName}",
                color = colors.textSecondary,
                fontSize = 12.sp,
                textAlign = TextAlign.Center,
            )
        }
        return
    }

    val pagerState = rememberPagerState(initialPage = 0, pageCount = { pageCount })
    val coroutineScope = rememberCoroutineScope()
    val pagerSwipeEnabled by remember(scaleState) {
        derivedStateOf { scaleState.floatValue <= 1.02f }
    }

    LaunchedEffect(pagerState.currentPage, activePdf.path) {
        onResetZoom()
    }

    Column(
        modifier = modifier,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (pdfs.size > 1) {
            LazyRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                itemsIndexed(
                    items = pdfs,
                    key = { idx, item -> "${item.path}_$idx" },
                    contentType = { _, _ -> "pdf_selector_chip" },
                ) { idx, item ->
                    val selected = idx == selectedPdfIndex
                    Surface(
                        onClick = { selectedPdfIndex = idx },
                        shape = RoundedCornerShape(7.dp),
                        color = if (selected) colors.goldMuted else colors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) colors.gold.copy(alpha = 0.5f) else colors.border,
                        ),
                        modifier = Modifier.height(34.dp),
                    ) {
                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier.padding(horizontal = 9.dp),
                        ) {
                            Text(
                                text = item.fileName,
                                color = if (selected) colors.gold else colors.textSecondary,
                                fontSize = 11.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        // PDF metadata + paging + zoom bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
                modifier = Modifier.weight(1f),
            ) {
                Icon(
                    imageVector = Icons.Rounded.PictureAsPdf,
                    contentDescription = null,
                    tint = colors.gold,
                    modifier = Modifier.size(15.dp),
                )
                Text(
                    text = activePdf.fileName,
                    color = colors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                IconButton(
                    onClick = {
                        if (pagerState.currentPage > 0) {
                            coroutineScope.launch {
                                pagerState.animateScrollToPage(pagerState.currentPage - 1)
                            }
                        }
                    },
                    enabled = pagerState.currentPage > 0,
                    modifier = Modifier.size(40.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.ChevronLeft,
                        contentDescription = "上一页",
                        tint = if (pagerState.currentPage > 0) colors.textPrimary else colors.textMuted,
                        modifier = Modifier.size(20.dp),
                    )
                }

                Text(
                    text = "${pagerState.currentPage + 1} / $pageCount",
                    color = colors.gold,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )

                IconButton(
                    onClick = {
                        if (pagerState.currentPage < pageCount - 1) {
                            coroutineScope.launch {
                                pagerState.animateScrollToPage(pagerState.currentPage + 1)
                            }
                        }
                    },
                    enabled = pagerState.currentPage < pageCount - 1,
                    modifier = Modifier.size(40.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.ChevronRight,
                        contentDescription = "下一页",
                        tint = if (pagerState.currentPage < pageCount - 1) colors.textPrimary else colors.textMuted,
                        modifier = Modifier.size(20.dp),
                    )
                }

                BookletZoomToggleChip(
                    scaleState = scaleState,
                    onToggleZoom = {
                        if (scaleState.floatValue > 1.01f) {
                            onResetZoom()
                        } else {
                            scaleState.floatValue = 1.8f
                            offsetXState.floatValue = 0f
                            offsetYState.floatValue = 0f
                        }
                    },
                )
            }
        }

        // Native PdfRenderer paged canvas with pinch-zoom & double-tap zoom
        Surface(
            shape = RoundedCornerShape(10.dp),
            color = colors.surface,
            border = BorderStroke(0.75.dp, colors.border),
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
                val targetRenderWidthPx = constraints.maxWidth.coerceIn(720, 1440)
                HorizontalPager(
                    state = pagerState,
                    userScrollEnabled = pagerSwipeEnabled,
                    key = { idx -> "${activePdf.path}_p$idx" },
                    modifier = Modifier.fillMaxSize(),
                ) { pageIndex ->
                    val isCurrentPage = pageIndex == pagerState.currentPage
                    var pageBitmap by remember(activePdf.path, pageIndex) { mutableStateOf<Bitmap?>(null) }

                    LaunchedEffect(controller, pageIndex, targetRenderWidthPx) {
                        pageBitmap = controller.renderPage(pageIndex, targetRenderWidthPx)
                    }

                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .clip(RoundedCornerShape(10.dp))
                            .pointerInput(pageIndex, isCurrentPage) {
                                if (!isCurrentPage) return@pointerInput
                                detectTapGestures(
                                    onDoubleTap = { tapOffset ->
                                        if (scaleState.floatValue > 1.01f) {
                                            onResetZoom()
                                        } else {
                                            val targetScale = 1.8f
                                            val maxX = ((size.width * (targetScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                            val maxY = ((size.height * (targetScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                            scaleState.floatValue = targetScale
                                            offsetXState.floatValue =
                                                ((size.width * 0.5f - tapOffset.x) * (targetScale - 1f)).coerceIn(-maxX, maxX)
                                            offsetYState.floatValue =
                                                ((size.height * 0.5f - tapOffset.y) * (targetScale - 1f)).coerceIn(-maxY, maxY)
                                        }
                                    },
                                )
                            }
                            .pointerInput(pageIndex, isCurrentPage) {
                                if (!isCurrentPage) return@pointerInput
                                awaitEachGesture {
                                    awaitFirstDown(requireUnconsumed = false)
                                    var zoom = 1f
                                    var pan = Offset.Zero
                                    var pastTouchSlop = false
                                    val touchSlop = viewConfiguration.touchSlop

                                    do {
                                        val event = awaitPointerEvent()
                                        val canceled = event.changes.any { it.isConsumed }
                                        if (!canceled) {
                                            val pressedCount = event.changes.count { it.pressed }
                                            val zoomChange = event.calculateZoom()
                                            val panChange = event.calculatePan()

                                            if (!pastTouchSlop) {
                                                zoom *= zoomChange
                                                pan += panChange
                                                val centroidSize = event.calculateCentroidSize(useCurrent = false)
                                                val zoomMotion = abs(1f - zoom) * centroidSize
                                                val panMotion = pan.getDistance()
                                                if (zoomMotion > touchSlop ||
                                                    (pressedCount >= 2 && panMotion > touchSlop) ||
                                                    (scaleState.floatValue > 1.01f && panMotion > touchSlop)
                                                ) {
                                                    pastTouchSlop = true
                                                }
                                            }

                                            if (pastTouchSlop) {
                                                val nextScale = (scaleState.floatValue * zoomChange).coerceIn(1f, 3.5f)
                                                val maxX = ((size.width * (nextScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                                val maxY = ((size.height * (nextScale - 1f)) * 0.5f).coerceAtLeast(0f)
                                                scaleState.floatValue = nextScale
                                                if (nextScale <= 1.01f) {
                                                    offsetXState.floatValue = 0f
                                                    offsetYState.floatValue = 0f
                                                } else {
                                                    offsetXState.floatValue =
                                                        (offsetXState.floatValue + panChange.x).coerceIn(-maxX, maxX)
                                                    offsetYState.floatValue =
                                                        (offsetYState.floatValue + panChange.y).coerceIn(-maxY, maxY)
                                                }
                                                if (zoomChange != 1f ||
                                                    panChange != Offset.Zero ||
                                                    pressedCount >= 2 ||
                                                    nextScale > 1.01f
                                                ) {
                                                    event.changes.forEach { change ->
                                                        if (change.positionChanged()) change.consume()
                                                    }
                                                }
                                            }
                                        }
                                    } while (event.changes.any { it.pressed })

                                    if (scaleState.floatValue < 1.025f) {
                                        scaleState.floatValue = 1f
                                        offsetXState.floatValue = 0f
                                        offsetYState.floatValue = 0f
                                    }
                                }
                            }
                            .padding(6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        val bmp = pageBitmap
                        if (bmp != null && !bmp.isRecycled) {
                            Image(
                                bitmap = bmp.asImageBitmap(),
                                contentDescription = "${activePdf.fileName} 第 ${pageIndex + 1} 页",
                                contentScale = ContentScale.Fit,
                                modifier = Modifier
                                    .fillMaxSize()
                                    .graphicsLayer {
                                        val s = if (isCurrentPage) scaleState.floatValue else 1f
                                        scaleX = s
                                        scaleY = s
                                        translationX = if (isCurrentPage) offsetXState.floatValue else 0f
                                        translationY = if (isCurrentPage) offsetYState.floatValue else 0f
                                    },
                            )
                        } else {
                            CircularProgressIndicator(
                                color = colors.gold,
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun BookletZoomToggleChip(
    scaleState: MutableFloatState,
    onToggleZoom: () -> Unit,
) {
    val colors = DapColors.current
    val currentScale = scaleState.floatValue
    val isZoomed = currentScale > 1.01f
    val pctLabel = "${(currentScale * 100f).roundToInt()}%"

    Box(
        modifier = Modifier
            .heightIn(min = 44.dp)
            .widthIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onToggleZoom),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = if (isZoomed) colors.goldMuted else colors.elevated,
            border = BorderStroke(
                0.75.dp,
                if (isZoomed) colors.gold.copy(alpha = 0.45f) else colors.border,
            ),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 7.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Icon(
                    imageVector = if (isZoomed) Icons.Rounded.ZoomOut else Icons.Rounded.ZoomIn,
                    contentDescription = if (isZoomed) "还原 100%" else "放大 180%",
                    tint = if (isZoomed) colors.gold else colors.textSecondary,
                    modifier = Modifier.size(13.dp),
                )
                Text(
                    text = pctLabel,
                    color = if (isZoomed) colors.gold else colors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

// ============================================================================
// V02 Pure Black Zero-Power Blind Operation Mode (#000000 1.0x Overdraw)
// ============================================================================

@Composable
private fun PureBlackBlindCenterStage(
    viewModel: AppViewModel,
    meta: PlaybackMeta,
    albumTitle: String,
    waveformPeaks: List<Float>,
    waveformLoading: Boolean,
    durationSecs: Double,
    scrubFractionState: MutableFloatState,
    onJumpAlbum: (() -> Unit)?,
    peakMeterEnabled: Boolean = false,
    bookmarkFractions: FloatArray = FloatArray(0),
    abStartFraction: Float = Float.NaN,
    abEndFraction: Float = Float.NaN,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val sourceRate = meta.signalPath.sourceSampleRate.takeIf { it > 0 }
        ?: meta.currentTrack?.sampleRate?.takeIf { it > 0 }
        ?: meta.sampleRate
    val sourceBits = meta.signalPath.sourceBitDepth.takeIf { it > 0 }
        ?: meta.currentTrack?.bitDepth?.takeIf { it > 0 }
        ?: meta.bitDepth
    val sourceFormat = meta.signalPath.sourceCodec.ifBlank {
        meta.currentTrack?.format ?: meta.codecInfo
    }

    val heroRateReadout = formatHeroClockSpec(sourceRate, sourceBits, sourceFormat)

    Column(
        modifier = modifier.padding(vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.SpaceEvenly,
    ) {
        // Oversized Tabular Hardware Clock & Bit-Depth Readout (zero duplicate "0.0 dB")
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = "纯黑低功耗盲操",
                color = colors.textMuted,
                fontSize = 11.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = 1.sp,
            )

            Text(
                text = heroRateReadout,
                color = colors.gold,
                fontSize = 28.sp,
                lineHeight = 34.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                textAlign = TextAlign.Center,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )

            // Isolated oversized live position clock (only this leaf recomposes on ticks / drag)
            PureBlackHeroTimerLeaf(
                viewModel = viewModel,
                durationSecs = durationSecs,
                scrubFractionState = scrubFractionState,
            )
        }

        // High-Contrast Track Title & Artist · Album (>=46dp combined clickable container)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 46.dp)
                .clip(RoundedCornerShape(8.dp))
                .then(
                    if (onJumpAlbum != null) {
                        Modifier.clickable(onClick = onJumpAlbum)
                    } else {
                        Modifier
                    },
                )
                .padding(horizontal = 8.dp, vertical = 2.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterVertically),
        ) {
            Text(
                text = if (meta.hasActiveTrack) meta.activeTitle else if (meta.buffering) "正在缓冲云端音源..." else "待机中",
                color = colors.textPrimary,
                fontSize = 18.sp,
                lineHeight = 24.sp,
                fontWeight = FontWeight.SemiBold,
                textAlign = TextAlign.Center,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )

            val artistText = meta.activeArtist.trim()
            val cleanAlbum = albumTitle.trim()
            val blindSubtitle = when {
                meta.buffering && artistText.isBlank() -> "云端直链缓冲中..."
                artistText.isNotBlank() && cleanAlbum.isNotBlank() -> "$artistText · $cleanAlbum"
                artistText.isNotBlank() -> artistText
                cleanAlbum.isNotBlank() -> cleanAlbum
                meta.hasActiveTrack || meta.buffering ->
                    meta.activeFolderFallbackLabel
                        .trim()
                        .takeIf { it.isNotBlank() }
                        ?.let { "未知艺人 · $it" }
                        ?: if (meta.isAudition) "在线试听音轨" else "本地直通音轨"
                else -> "纯黑低功耗盲操模式"
            }
            Text(
                text = blindSubtitle,
                color = if (meta.buffering) colors.gold else colors.textSecondary,
                fontSize = 13.sp,
                textAlign = TextAlign.Center,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        // 60 FPS full-scale reference dBFS meter (read-only, zero DSP, DrawScope-only reads)
        if (peakMeterEnabled) {
            ReferenceLevelMeter60Fps(
                viewModel = viewModel,
                isPlaying = meta.isPlaying,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 4.dp),
            )
        }

        // Crisp 128-bar Waveform Scrubber (0% parent recomposition)
        val progressProvider = remember(viewModel) { { viewModel.playbackProgressRatio.floatValue } }
        WaveformScrubberCanvas(
            peaks = waveformPeaks,
            progressProvider = progressProvider,
            durationSecs = durationSecs,
            enabled = meta.hasActiveTrack && durationSecs > 0.0,
            onSeekFraction = { frac ->
                if (durationSecs > 0.0) {
                    viewModel.seekTo(frac.toDouble() * durationSecs)
                }
            },
            targetBarCount = 128,
            isLoading = waveformLoading,
            scrubFractionState = scrubFractionState,
            height = 44.dp,
            bookmarkFractions = bookmarkFractions,
            abStartFraction = abStartFraction,
            abEndFraction = abEndFraction,
        )
    }
}

@Composable
private fun PureBlackHeroTimerLeaf(
    viewModel: AppViewModel,
    durationSecs: Double,
    scrubFractionState: MutableFloatState,
) {
    val colors = DapColors.current
    val rawScrub = scrubFractionState.floatValue
    val isScrubbing = !rawScrub.isNaN()
    val wholeSecond by remember(viewModel) {
        derivedStateOf { viewModel.playbackPositionSecs.doubleValue.toLong() }
    }
    val posSecs = if (isScrubbing && durationSecs > 0.0) {
        rawScrub.coerceIn(0f, 1f).toDouble() * durationSecs
    } else {
        wholeSecond.toDouble()
    }

    Text(
        text = "${formatDurationClock(posSecs)} / ${formatDurationClock(durationSecs)}",
        color = if (isScrubbing) colors.gold else colors.textPrimary,
        fontSize = 20.sp,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
    )
}

@Composable
private fun PureBlackPocketTransport(
    meta: PlaybackMeta,
    showDeleteButton: Boolean,
    quickDeleteArmed: Boolean,
    quickDeleteCountdownSecs: Int,
    deleting: Boolean,
    onPrev: () -> Unit,
    onTogglePlayOrCancelBuffer: () -> Unit,
    onNext: () -> Unit,
    onCycleLoop: () -> Unit,
    onOpenQueue: () -> Unit,
    onCycleGracefulStop: () -> Unit,
    onDeleteClick: () -> Unit,
) {
    val colors = DapColors.current
    val hasTrack = meta.hasActiveTrack
    val isBuffering = meta.buffering

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 2.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Giant 88dp Prev / Play-Pause / Next Pocket Blind Buttons
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(88.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Surface(
                onClick = onPrev,
                enabled = hasTrack && !isBuffering,
                shape = RoundedCornerShape(16.dp),
                color = colors.surface,
                border = BorderStroke(1.dp, colors.border),
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight(),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = Icons.Rounded.SkipPrevious,
                        contentDescription = "上一曲",
                        tint = if (hasTrack && !isBuffering) colors.textPrimary else colors.textMuted,
                        modifier = Modifier.size(38.dp),
                    )
                }
            }

            Surface(
                onClick = onTogglePlayOrCancelBuffer,
                enabled = isBuffering || hasTrack,
                shape = RoundedCornerShape(18.dp),
                color = when {
                    isBuffering -> colors.goldMuted
                    hasTrack -> colors.gold
                    else -> colors.surface
                },
                border = BorderStroke(
                    1.dp,
                    if (isBuffering || hasTrack) colors.gold else colors.border,
                ),
                modifier = Modifier
                    .weight(1.2f)
                    .fillMaxHeight(),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = when {
                            isBuffering -> Icons.Rounded.Close
                            meta.isPlaying -> Icons.Rounded.Pause
                            else -> Icons.Rounded.PlayArrow
                        },
                        contentDescription = when {
                            isBuffering -> "取消缓冲"
                            meta.isPlaying -> "暂停"
                            else -> "播放"
                        },
                        tint = when {
                            isBuffering -> colors.gold
                            hasTrack -> colors.onGold
                            else -> colors.textMuted
                        },
                        modifier = Modifier.size(44.dp),
                    )
                }
            }

            Surface(
                onClick = onNext,
                enabled = hasTrack && !isBuffering,
                shape = RoundedCornerShape(16.dp),
                color = colors.surface,
                border = BorderStroke(1.dp, colors.border),
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight(),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = Icons.Rounded.SkipNext,
                        contentDescription = "下一曲",
                        tint = if (hasTrack && !isBuffering) colors.textPrimary else colors.textMuted,
                        modifier = Modifier.size(38.dp),
                    )
                }
            }
        }

        // Secondary Blind Mode Utility Row (48dp): [Loop 48dp] | [Timer 44dp] | [Delete 48dp] | [Queue 48dp]
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(48.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            LoopModeButton(
                loopMode = meta.loopMode,
                onClick = onCycleLoop,
            )

            PureBlackTimerChip(
                mode = meta.gracefulStopMode,
                targetAt = meta.gracefulStopTargetAt,
                onClick = onCycleGracefulStop,
            )

            if (showDeleteButton) {
                if (quickDeleteArmed) {
                    QuickDeleteArmedPill(
                        countdownSecs = quickDeleteCountdownSecs,
                        deleting = deleting,
                        onClick = onDeleteClick,
                        modifier = Modifier.height(44.dp),
                    )
                } else {
                    IconButton(
                        onClick = onDeleteClick,
                        enabled = !deleting,
                        modifier = Modifier.size(48.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.DeleteOutline,
                            contentDescription = "删除本地文件",
                            tint = colors.textSecondary,
                            modifier = Modifier.size(22.dp),
                        )
                    }
                }
            }

            QueueLaunchButton(
                queueCount = meta.queueTotal,
                onClick = onOpenQueue,
            )
        }
    }
}

// ============================================================================
// V07 Docked Pressing A/B Blind Comparator Strip (Honest "同秒帧级切源")
// ============================================================================

@Composable
private fun PressingAbDockedStrip(
    viewModel: AppViewModel,
    abState: AbCompareState,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val bothReady = abState.slotA != null && abState.slotB != null
    val isAbxMode = abState.abxMode
    val isBlindMasked = abState.blindMode && !abState.blindRevealed && !isAbxMode
    val currentSlotUpper = abState.currentSlot.uppercase(Locale.US)
    val abxActive = abState.abxActiveSource.uppercase(Locale.US).ifBlank { "X" }
    val activeBlindChannel = when (val ch = abState.displayChannel.uppercase(Locale.US)) {
        "X", "Y" -> ch
        else -> if (abState.blindSwapped) {
            if (currentSlotUpper == "A") "Y" else "X"
        } else {
            if (currentSlotUpper == "A") "X" else "Y"
        }
    }

    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(9.dp),
        color = colors.surface,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 8.dp, end = 2.dp, top = 0.dp, bottom = 6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            // Compact Strip Header (44dp touch height): Title + 盲听 X + 命中率 + 揭晓/复位 + Close
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.SwapHoriz,
                        contentDescription = null,
                        tint = colors.gold,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = if (isAbxMode) "ABX 盲听" else "母带对比",
                        color = colors.textPrimary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (isAbxMode && abState.abxTrials > 0) {
                        Text(
                            text = "命中 ${abState.abxHits} / ${abState.abxTrials}",
                            color = colors.gold,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            maxLines = 1,
                        )
                    }
                }

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    // True double-blind ABX toggle (>= 44dp touch target)
                    Box(
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(
                                enabled = bothReady || isAbxMode,
                                onClick = { viewModel.setAbxMode(!isAbxMode) },
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = if (isAbxMode) colors.goldMuted else colors.elevated,
                            border = BorderStroke(
                                0.75.dp,
                                if (isAbxMode) colors.gold.copy(alpha = 0.55f) else colors.border,
                            ),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 7.dp, vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Icon(
                                    imageVector = if (isAbxMode) {
                                        Icons.Rounded.VisibilityOff
                                    } else {
                                        Icons.Rounded.Visibility
                                    },
                                    contentDescription = "盲听 X",
                                    tint = if (isAbxMode) colors.gold else colors.textSecondary,
                                    modifier = Modifier.size(12.dp),
                                )
                                Text(
                                    text = "盲听 X",
                                    color = if (isAbxMode) colors.gold else colors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }

                    // Reveal button while blind masked or in ABX mode
                    if (isBlindMasked || (isAbxMode && !abState.blindRevealed)) {
                        Box(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = { viewModel.revealAbBlindResult() }),
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = colors.gold,
                            ) {
                                Text(
                                    text = "揭晓",
                                    color = colors.onGold,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Bold,
                                    maxLines = 1,
                                    softWrap = false,
                                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                                )
                            }
                        }
                    }

                    if (isAbxMode && (abState.abxTrials > 0 || abState.blindRevealed)) {
                        Box(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 40.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = { viewModel.resetAbxStats() }),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "复位",
                                color = colors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                modifier = Modifier.padding(horizontal = 4.dp),
                            )
                        }
                    }

                    // Close A/B comparator (44dp touch target)
                    IconButton(
                        onClick = { viewModel.clearAbCompare() },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭 A/B 对比",
                            tint = colors.textMuted,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
            }

            if (isAbxMode) {
                // Row 1: Instant same-second A / B / X monitor switches
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(end = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    AbChannelButton(
                        tag = "A",
                        label = resolveAbSlotLabel(abState.slotA, "母带 A"),
                        spec = null,
                        ramReady = abState.slotA?.ramReady == true,
                        isActive = abxActive == "A",
                        enabled = bothReady,
                        onClick = { viewModel.toggleAbSlot("A") },
                        modifier = Modifier.weight(1f),
                    )
                    AbChannelButton(
                        tag = "B",
                        label = resolveAbSlotLabel(abState.slotB, "母带 B"),
                        spec = null,
                        ramReady = abState.slotB?.ramReady == true,
                        isActive = abxActive == "B",
                        enabled = bothReady,
                        onClick = { viewModel.toggleAbSlot("B") },
                        modifier = Modifier.weight(1f),
                    )
                    AbChannelButton(
                        tag = "X",
                        label = if (abState.blindRevealed && !abState.abxRevealedX.isNullOrBlank()) {
                            "实为 ${abState.abxRevealedX}"
                        } else {
                            "未知源 X"
                        },
                        spec = null,
                        ramReady = false,
                        isActive = abxActive == "X",
                        enabled = bothReady,
                        onClick = { viewModel.toggleAbSlot("X") },
                        modifier = Modifier.weight(1f),
                    )
                }

                // Row 2: Blind guess judgment buttons (`判定 X 为 A` / `判定 X 为 B`)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(end = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        onClick = { viewModel.submitAbxGuess("A") },
                        enabled = bothReady,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 38.dp),
                        shape = RoundedCornerShape(7.dp),
                        color = colors.elevated,
                        border = BorderStroke(0.75.dp, colors.border),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = "判定 X 为 A",
                                color = colors.textPrimary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                    Surface(
                        onClick = { viewModel.submitAbxGuess("B") },
                        enabled = bothReady,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 38.dp),
                        shape = RoundedCornerShape(7.dp),
                        color = colors.elevated,
                        border = BorderStroke(0.75.dp, colors.border),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = "判定 X 为 B",
                                color = colors.textPrimary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                    abState.abxLastGuessCorrect?.let { lastHit ->
                        Text(
                            text = if (lastHit) "上轮命中" else "上轮未中",
                            color = if (lastHit) colors.emerald else colors.amber,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 4.dp),
                        )
                    }
                }
            } else {
                // Standard [A] / [B] or Legacy [X] / [Y] Instant Swap Buttons
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(end = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (isBlindMasked) {
                        AbChannelButton(
                            tag = "X",
                            label = "盲听通道 X",
                            spec = null,
                            ramReady = false,
                            isActive = activeBlindChannel == "X",
                            enabled = bothReady,
                            onClick = { viewModel.toggleAbSlot("X") },
                            modifier = Modifier.weight(1f),
                        )
                        AbChannelButton(
                            tag = "Y",
                            label = "盲听通道 Y",
                            spec = null,
                            ramReady = false,
                            isActive = activeBlindChannel == "Y",
                            enabled = bothReady,
                            onClick = { viewModel.toggleAbSlot("Y") },
                            modifier = Modifier.weight(1f),
                        )
                    } else {
                        val slotA = abState.slotA
                        val slotB = abState.slotB
                        AbChannelButton(
                            tag = "A",
                            label = resolveAbSlotLabel(slotA, "等待指定 A 版"),
                            spec = slotA?.specBadge?.takeIf { it.isNotBlank() },
                            ramReady = slotA?.ramReady == true,
                            isActive = currentSlotUpper == "A" && slotA != null,
                            enabled = bothReady,
                            onClick = { viewModel.toggleAbSlot("A") },
                            modifier = Modifier.weight(1f),
                        )
                        AbChannelButton(
                            tag = "B",
                            label = resolveAbSlotLabel(slotB, "等待指定 B 版"),
                            spec = slotB?.specBadge?.takeIf { it.isNotBlank() },
                            ramReady = slotB?.ramReady == true,
                            isActive = currentSlotUpper == "B" && slotB != null,
                            enabled = bothReady,
                            onClick = { viewModel.toggleAbSlot("B") },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AbChannelButton(
    tag: String,
    label: String,
    spec: String?,
    ramReady: Boolean,
    isActive: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current

    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.height(44.dp),
        shape = RoundedCornerShape(7.dp),
        color = if (isActive) colors.goldMuted else colors.elevated,
        border = BorderStroke(
            width = if (isActive) 1.dp else 0.75.dp,
            color = if (isActive) colors.gold else colors.border,
        ),
    ) {
        Row(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(18.dp)
                    .background(
                        color = if (isActive) colors.gold else colors.border,
                        shape = RoundedCornerShape(4.dp),
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = tag,
                    color = if (isActive) colors.onGold else colors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = label,
                    color = if (isActive) colors.textPrimary else colors.textSecondary,
                    fontSize = 11.sp,
                    lineHeight = 13.sp,
                    fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (!spec.isNullOrBlank()) {
                    Text(
                        text = spec,
                        color = colors.textMuted,
                        fontSize = 11.sp,
                        lineHeight = 13.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            if (ramReady) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .background(colors.emerald, CircleShape),
                )
            }
        }
    }
}

private fun resolveAbSlotLabel(slot: AbCompareSlot?, fallback: String): String {
    if (slot == null) return fallback
    return slot.editionLabel.trim().ifEmpty { slot.track.title.trim().ifEmpty { fallback } }
}

// ============================================================================
// Zone 5 Leaf: Isolated 4Hz Clock & Single Authoritative Spec Readout (16dp)
// ============================================================================

@Composable
private fun PlaybackClockRow(
    viewModel: AppViewModel,
    durationSecs: Double,
    scrubFractionState: MutableFloatState,
    sourceFormat: String,
    sourceSampleRate: Int,
    sourceBitDepth: Int,
    fallbackBitrateKbps: Int,
    ramPreloadActive: Boolean,
    hasActiveTrack: Boolean,
) {
    val colors = DapColors.current
    val rawScrub = scrubFractionState.floatValue
    val isScrubbing = !rawScrub.isNaN()
    val wholeSecond by remember(viewModel) {
        derivedStateOf { viewModel.playbackPositionSecs.doubleValue.toLong() }
    }
    val posSecs = if (isScrubbing && durationSecs > 0.0) {
        rawScrub.coerceIn(0f, 1f).toDouble() * durationSecs
    } else {
        wholeSecond.toDouble()
    }
    val liveKbps = viewModel.liveBitrateKbps.intValue
    val effectiveKbps = if (liveKbps > 0) liveKbps else fallbackBitrateKbps
    val specReadout = if (hasActiveTrack) {
        formatStageAuthoritativeSpec(
            format = sourceFormat,
            sampleRate = sourceSampleRate,
            bitDepth = sourceBitDepth,
            bitrateKbps = effectiveKbps,
        )
    } else {
        ""
    }
    val specColor = when {
        !hasActiveTrack -> colors.textMuted
        isDsdAudio(sourceSampleRate, sourceFormat) ||
            isHiResAudio(sourceSampleRate, sourceBitDepth, sourceFormat) -> colors.gold
        else -> colors.textSecondary
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 16.dp)
            .padding(horizontal = 2.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = formatDurationClock(posSecs),
            color = if (isScrubbing) colors.gold else colors.textSecondary,
            fontSize = 11.sp,
            lineHeight = 14.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
            softWrap = false,
            style = TextStyle(
                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                platformStyle = PlatformTextStyle(includeFontPadding = false),
            ),
        )

        Row(
            modifier = Modifier
                .weight(1f)
                .padding(horizontal = 6.dp),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (ramPreloadActive) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .background(colors.emerald, CircleShape),
                )
                if (specReadout.isNotBlank()) {
                    Spacer(modifier = Modifier.width(5.dp))
                }
            }

            if (specReadout.isNotBlank()) {
                Text(
                    text = specReadout,
                    color = specColor,
                    fontSize = 11.sp,
                    lineHeight = 14.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                    textAlign = TextAlign.Center,
                    style = TextStyle(
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                        platformStyle = PlatformTextStyle(includeFontPadding = false),
                    ),
                )
            }
        }

        Text(
            text = formatDurationClock(durationSecs),
            color = colors.textMuted,
            fontSize = 11.sp,
            lineHeight = 14.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
            softWrap = false,
            style = TextStyle(
                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                platformStyle = PlatformTextStyle(includeFontPadding = false),
            ),
        )
    }
}

// ============================================================================
// Zone 6: Flagship Transport Bar (58dp, >= 48dp Targets, 58dp Gold Play/Pause)
// ============================================================================

@Composable
private fun FlagshipTransportBar(
    meta: PlaybackMeta,
    onCycleLoop: () -> Unit,
    onPrev: () -> Unit,
    onTogglePlayOrCancelBuffer: () -> Unit,
    onNext: () -> Unit,
    onOpenQueue: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val hasTrack = meta.hasActiveTrack
    val isBuffering = meta.buffering

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(58.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        LoopModeButton(
            loopMode = meta.loopMode,
            onClick = onCycleLoop,
        )

        IconButton(
            onClick = onPrev,
            enabled = hasTrack && !isBuffering,
            modifier = Modifier.size(48.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.SkipPrevious,
                contentDescription = "上一曲",
                tint = if (hasTrack && !isBuffering) colors.textPrimary else colors.textMuted,
                modifier = Modifier.size(29.dp),
            )
        }

        // 58dp Champagne Gold Play / Pause (or Cancel Cloud Stream while buffering)
        Surface(
            onClick = onTogglePlayOrCancelBuffer,
            enabled = isBuffering || hasTrack,
            shape = CircleShape,
            color = when {
                isBuffering -> colors.goldMuted
                hasTrack -> colors.gold
                else -> colors.elevated
            },
            border = if (isBuffering) {
                BorderStroke(1.25.dp, colors.gold)
            } else {
                null
            },
            modifier = Modifier.size(58.dp),
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = when {
                        isBuffering -> Icons.Rounded.Close
                        meta.isPlaying -> Icons.Rounded.Pause
                        else -> Icons.Rounded.PlayArrow
                    },
                    contentDescription = when {
                        isBuffering -> "取消缓冲"
                        meta.isPlaying -> "暂停"
                        else -> "播放"
                    },
                    tint = when {
                        isBuffering -> colors.gold
                        hasTrack -> colors.onGold
                        else -> colors.textMuted
                    },
                    modifier = Modifier.size(31.dp),
                )
            }
        }

        IconButton(
            onClick = onNext,
            enabled = hasTrack && !isBuffering,
            modifier = Modifier.size(48.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.SkipNext,
                contentDescription = "下一曲",
                tint = if (hasTrack && !isBuffering) colors.textPrimary else colors.textMuted,
                modifier = Modifier.size(29.dp),
            )
        }

        QueueLaunchButton(
            queueCount = meta.queueTotal,
            onClick = onOpenQueue,
        )
    }
}

// ============================================================================
// Zone 7: 48dp One-Hand Bottom Thumb Utility Bar (收藏 | 目录 | A/B | 定时 | 删除)
// ============================================================================

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun BottomThumbUtilityBar(
    isFavorite: Boolean,
    canLocalActions: Boolean,
    abActive: Boolean,
    gracefulStopMode: String,
    gracefulStopTargetAt: Long?,
    showDeleteButton: Boolean,
    quickDeleteArmed: Boolean,
    quickDeleteCountdownSecs: Int,
    deleting: Boolean,
    onToggleFavorite: () -> Unit,
    onJumpFolder: () -> Unit,
    onOpenAbCompare: () -> Unit,
    onCycleGracefulStop: () -> Unit,
    onTogglePeakMeter: () -> Unit,
    onDeleteClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current

    // Lightweight 30s tick strictly scoped to this leaf only while a minute timer is active
    var timerTick by remember { mutableIntStateOf(0) }
    LaunchedEffect(gracefulStopMode, gracefulStopTargetAt) {
        if (gracefulStopMode.startsWith("timer")) {
            while (true) {
                delay(30_000L)
                timerTick += 1
            }
        }
    }
    val compactStopBadge = remember(gracefulStopMode, gracefulStopTargetAt, timerTick) {
        formatCompactGracefulStopBadge(gracefulStopMode, gracefulStopTargetAt)
    }

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(48.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // 1. 收藏
        ThumbUtilityButton(
            icon = if (isFavorite) Icons.Rounded.Favorite else Icons.Rounded.FavoriteBorder,
            label = if (isFavorite) "已藏" else "收藏",
            contentDescription = if (isFavorite) "取消收藏" else "收藏当前曲目",
            tint = when {
                !canLocalActions -> colors.textMuted.copy(alpha = 0.4f)
                isFavorite -> colors.gold
                else -> colors.textSecondary
            },
            labelColor = when {
                !canLocalActions -> colors.textMuted.copy(alpha = 0.4f)
                isFavorite -> colors.gold
                else -> colors.textMuted
            },
            enabled = canLocalActions,
            onClick = onToggleFavorite,
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight(),
        )

        // 2. 目录
        ThumbUtilityButton(
            icon = Icons.Rounded.FolderOpen,
            label = "目录",
            contentDescription = "跳转所在目录",
            tint = if (canLocalActions) colors.textSecondary else colors.textMuted.copy(alpha = 0.4f),
            labelColor = if (canLocalActions) colors.textMuted else colors.textMuted.copy(alpha = 0.4f),
            enabled = canLocalActions,
            onClick = onJumpFolder,
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight(),
        )

        // 3. A/B (with gold dot when active)
        ThumbUtilityButton(
            icon = Icons.Rounded.SwapHoriz,
            label = "A/B",
            contentDescription = "母带 A/B 对比",
            tint = when {
                !canLocalActions -> colors.textMuted.copy(alpha = 0.4f)
                abActive -> colors.gold
                else -> colors.textSecondary
            },
            labelColor = when {
                !canLocalActions -> colors.textMuted.copy(alpha = 0.4f)
                abActive -> colors.gold
                else -> colors.textMuted
            },
            showGoldDot = abActive,
            enabled = canLocalActions,
            onClick = onOpenAbCompare,
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight(),
        )

        // 4. 定时 (tap cycles graceful stop; long-press toggles borderless dBFS hairline)
        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight()
                .clip(RoundedCornerShape(8.dp))
                .combinedClickable(
                    onClick = onCycleGracefulStop,
                    onLongClick = onTogglePeakMeter,
                ),
            contentAlignment = Alignment.Center,
        ) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Timer,
                    contentDescription = "定时自然停机 (长按切换电平表)",
                    tint = if (compactStopBadge != null) colors.gold else colors.textSecondary,
                    modifier = Modifier.size(19.dp),
                )
                Spacer(modifier = Modifier.height(2.dp))
                if (compactStopBadge != null) {
                    Text(
                        text = compactStopBadge,
                        color = colors.gold,
                        fontSize = 11.sp,
                        lineHeight = 13.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(
                            fontFeatureSettings = TABULAR_NUMS_FEATURE,
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                    )
                } else {
                    Text(
                        text = "定时",
                        color = colors.textMuted,
                        fontSize = 11.sp,
                        lineHeight = 13.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                    )
                }
            }
        }

        // 5. 删除 (right-thumb prime spot; auto-hidden for cloud/audition)
        if (showDeleteButton) {
            if (quickDeleteArmed) {
                Box(
                    modifier = Modifier
                        .weight(1.75f)
                        .fillMaxHeight()
                        .padding(start = 2.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    QuickDeleteArmedPill(
                        countdownSecs = quickDeleteCountdownSecs,
                        deleting = deleting,
                        onClick = onDeleteClick,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(44.dp),
                    )
                }
            } else {
                ThumbUtilityButton(
                    icon = Icons.Rounded.DeleteOutline,
                    label = "删除",
                    contentDescription = "删除本地文件",
                    tint = colors.textSecondary,
                    labelColor = colors.textMuted,
                    enabled = !deleting,
                    onClick = onDeleteClick,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight(),
                )
            }
        }
    }
}

@Composable
private fun ThumbUtilityButton(
    icon: ImageVector,
    label: String,
    contentDescription: String,
    tint: Color,
    labelColor: Color,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    showGoldDot: Boolean = false,
) {
    val colors = DapColors.current

    Box(
        modifier = modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Box(contentAlignment = Alignment.TopEnd) {
                Icon(
                    imageVector = icon,
                    contentDescription = contentDescription,
                    tint = tint,
                    modifier = Modifier.size(19.dp),
                )
                if (showGoldDot) {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .background(colors.gold, CircleShape),
                    )
                }
            }
            Spacer(modifier = Modifier.height(2.dp))
            Text(
                text = label,
                color = labelColor,
                fontSize = 11.sp,
                lineHeight = 13.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(
                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                ),
            )
        }
    }
}

@Composable
private fun QuickDeleteArmedPill(
    countdownSecs: Int,
    deleting: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current

    Surface(
        onClick = onClick,
        enabled = !deleting,
        shape = RoundedCornerShape(10.dp),
        color = if (deleting) colors.danger.copy(alpha = 0.6f) else colors.danger,
        modifier = modifier,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (deleting) {
                CircularProgressIndicator(
                    color = colors.onDanger,
                    strokeWidth = 1.8.dp,
                    modifier = Modifier.size(13.dp),
                )
                Spacer(modifier = Modifier.width(5.dp))
                Text(
                    text = "删盘中",
                    color = colors.onDanger,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            } else {
                Text(
                    text = "再点删盘 ${countdownSecs}s",
                    color = colors.onDanger,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

// ============================================================================
// Zero-Travel (0dp) In-Place Bottom Thumb Delete Confirmation Dock (~106dp)
// ============================================================================

@Composable
private fun ThumbDeleteConfirmDock(
    mode: DeleteConfirmMode,
    track: LocalTrack,
    albumTitle: String,
    fileMeta: DeleteTargetFileMeta,
    queueTotal: Int,
    deleting: Boolean,
    canDeleteWholeAlbum: Boolean,
    onCancel: () -> Unit,
    onSwitchToWholeAlbum: () -> Unit,
    onSwitchToSingleTrack: () -> Unit,
    onConfirmDelete: (scope: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val isVirtual = mode == DeleteConfirmMode.DOCK_VIRTUAL_IMAGE
    val isWholeAlbum = mode == DeleteConfirmMode.DOCK_WHOLE_ALBUM

    val borderAccent = when {
        isVirtual -> colors.amber.copy(alpha = 0.55f)
        isWholeAlbum -> colors.danger.copy(alpha = 0.6f)
        else -> colors.danger.copy(alpha = 0.45f)
    }

    val fileSummary = when {
        fileMeta.displayName.isNotBlank() && fileMeta.sizeText.isNotBlank() ->
            "${fileMeta.displayName} · ${fileMeta.sizeText}"
        fileMeta.displayName.isNotBlank() -> fileMeta.displayName
        else -> track.title
    }

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = 106.dp),
        shape = RoundedCornerShape(12.dp),
        color = colors.surface,
        border = BorderStroke(1.dp, borderAccent),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 5.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            // Top Info Row (~44dp)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (isVirtual) {
                    Icon(
                        imageVector = Icons.Rounded.Warning,
                        contentDescription = null,
                        tint = colors.amber,
                        modifier = Modifier.size(18.dp),
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(1.dp),
                    ) {
                        Text(
                            text = "整轨母带镜像无法物理单删单轨，可删除整张专辑镜像",
                            color = colors.amber,
                            fontSize = 12.sp,
                            lineHeight = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = fileSummary,
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                } else if (isWholeAlbum) {
                    Icon(
                        imageVector = Icons.Rounded.Warning,
                        contentDescription = null,
                        tint = colors.danger,
                        modifier = Modifier.size(17.dp),
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(1.dp),
                    ) {
                        Text(
                            text = "永久删除整张专辑所有音轨及文件？",
                            color = colors.danger,
                            fontSize = 12.sp,
                            lineHeight = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = albumTitle.ifBlank { fileSummary },
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(enabled = !deleting, onClick = onSwitchToSingleTrack),
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            modifier = Modifier
                                .background(colors.elevated, RoundedCornerShape(6.dp))
                                .padding(horizontal = 8.dp, vertical = 5.dp),
                        ) {
                            Text(
                                text = "仅删单曲",
                                color = colors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }
                } else {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(1.dp),
                    ) {
                        Text(
                            text = "永久删除本地源文件及歌词？",
                            color = colors.textPrimary,
                            fontSize = 12.sp,
                            lineHeight = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "($fileSummary)",
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }

                    if (canDeleteWholeAlbum) {
                        Box(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(enabled = !deleting, onClick = onSwitchToWholeAlbum),
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .background(colors.elevated, RoundedCornerShape(6.dp))
                                    .padding(horizontal = 8.dp, vertical = 5.dp),
                            ) {
                                Text(
                                    text = "删除整张专辑",
                                    color = colors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }
            }

            // Bottom 48dp Ergonomic 2-Button Thumb Row: Left (0.42f) Cancel | Right (0.58f) Confirm Danger
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(48.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Surface(
                    onClick = onCancel,
                    enabled = !deleting,
                    shape = RoundedCornerShape(10.dp),
                    color = colors.elevated,
                    modifier = Modifier
                        .weight(0.42f)
                        .fillMaxHeight(),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = "取消",
                            color = if (deleting) colors.textMuted else colors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                        )
                    }
                }

                val targetScope = if (isVirtual || isWholeAlbum) "wholeAlbumImage" else "singleTrack"
                val confirmLabel = when {
                    isVirtual -> "删除整张专辑镜像"
                    isWholeAlbum -> "确认删除整张专辑"
                    queueTotal > 1 -> "彻底删除并切下一曲"
                    else -> "彻底删除文件"
                }

                Surface(
                    onClick = { onConfirmDelete(targetScope) },
                    enabled = !deleting,
                    shape = RoundedCornerShape(10.dp),
                    color = if (deleting) colors.danger.copy(alpha = 0.55f) else colors.danger,
                    modifier = Modifier
                        .weight(0.58f)
                        .fillMaxHeight(),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(horizontal = 10.dp),
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (deleting) {
                            CircularProgressIndicator(
                                color = colors.onDanger,
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(15.dp),
                            )
                            Spacer(modifier = Modifier.width(6.dp))
                            Text(
                                text = "正在删除...",
                                color = colors.onDanger,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                softWrap = false,
                                overflow = TextOverflow.Ellipsis,
                            )
                        } else {
                            Text(
                                text = confirmLabel,
                                color = colors.onDanger,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                softWrap = false,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LoopModeButton(
    loopMode: String,
    onClick: () -> Unit,
) {
    val colors = DapColors.current
    val (icon: ImageVector, desc: String, active: Boolean) = when (loopMode) {
        "one" -> Triple(Icons.Rounded.RepeatOne, "单曲循环", true)
        "shuffle" -> Triple(Icons.Rounded.Shuffle, "随机播放", true)
        else -> Triple(Icons.Rounded.Repeat, "列表循环", false)
    }

    IconButton(
        onClick = onClick,
        modifier = Modifier.size(48.dp),
    ) {
        Icon(
            imageVector = icon,
            contentDescription = desc,
            tint = if (active) colors.gold else colors.textSecondary,
            modifier = Modifier.size(22.dp),
        )
    }
}

@Composable
private fun QueueLaunchButton(
    queueCount: Int,
    onClick: () -> Unit,
) {
    val colors = DapColors.current

    Box(
        modifier = Modifier
            .size(48.dp)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = Icons.AutoMirrored.Rounded.QueueMusic,
            contentDescription = "打开播放队列",
            tint = colors.textSecondary,
            modifier = Modifier.size(23.dp),
        )
        if (queueCount > 0) {
            Text(
                text = if (queueCount > 99) "99+" else queueCount.toString(),
                color = colors.gold,
                fontSize = 11.sp,
                lineHeight = 12.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                style = TextStyle(
                    fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    platformStyle = PlatformTextStyle(includeFontPadding = false),
                ),
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = 4.dp, end = 2.dp)
                    .background(colors.elevated, RoundedCornerShape(4.dp))
                    .padding(horizontal = 3.dp),
            )
        }
    }
}

@Composable
private fun PureBlackTimerChip(
    mode: String,
    targetAt: Long?,
    onClick: () -> Unit,
) {
    val colors = DapColors.current
    var timerTick by remember { mutableIntStateOf(0) }
    LaunchedEffect(mode, targetAt) {
        if (mode.startsWith("timer")) {
            while (true) {
                delay(30_000L)
                timerTick += 1
            }
        }
    }
    val activeLabel = remember(mode, targetAt, timerTick) {
        formatCompactGracefulStopBadge(mode, targetAt)
    }
    val isActive = activeLabel != null

    Box(
        modifier = Modifier
            .heightIn(min = 44.dp)
            .widthIn(min = 44.dp)
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = if (isActive) colors.goldMuted else colors.surface,
            border = BorderStroke(
                0.75.dp,
                if (isActive) colors.gold.copy(alpha = 0.5f) else colors.borderSubtle,
            ),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Timer,
                    contentDescription = "定时自然停机",
                    tint = if (isActive) colors.gold else colors.textSecondary,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = activeLabel ?: "定时",
                    color = if (isActive) colors.gold else colors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = if (isActive) FontFamily.Monospace else FontFamily.Default,
                    fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

/**
 * Cycles through all 5 canonical graceful-stop modes supported by Rust `GracefulStopState`,
 * `QueueSheet`, and `formatCompactGracefulStopBadge`:
 * `"off" -> "afterTrack" -> "afterAlbum" -> "timer30" -> "timer60" -> "off"`
 * (also accepting `"afterCurrent"` alias cleanly).
 */
private fun nextGracefulStopMode(current: String): String = when (current) {
    "off", "" -> "afterTrack"
    "afterTrack", "afterCurrent" -> "afterAlbum"
    "afterAlbum" -> "timer30"
    "timer30" -> "timer60"
    "timer60" -> "off"
    else -> "off"
}

private fun formatCompactGracefulStopBadge(mode: String?, targetAtEpochSecs: Long?): String? {
    val normalized = mode.orEmpty().trim()
    return when (normalized) {
        "", "off" -> null
        "afterTrack", "afterCurrent" -> "本曲"
        "afterAlbum" -> "本专"
        "timer15", "timer30", "timer45", "timer60", "timer90" -> {
            if (targetAtEpochSecs != null && targetAtEpochSecs > 0L) {
                val targetSecs = if (targetAtEpochSecs > 1_000_000_000_000L) {
                    targetAtEpochSecs / 1000.0
                } else {
                    targetAtEpochSecs.toDouble()
                }
                val remSecs = targetSecs - (System.currentTimeMillis() / 1000.0)
                if (remSecs <= 0.0) "到期" else "${ceil(remSecs / 60.0).toInt().coerceAtLeast(1)}m"
            } else {
                "${normalized.removePrefix("timer")}m"
            }
        }
        else -> null
    }
}

/**
 * Formats the ONE authoritative monospace audio specification readout for Zone 5 `PlaybackClockRow`.
 *
 * Examples:
 * - `FLAC · 24-bit / 192 kHz · 4608 kbps`
 * - `FLAC · 16-bit / 44.1 kHz · 940 kbps`
 * - `DSD256 · 11.2 MHz · 22.6 Mbps`
 */
private fun formatStageAuthoritativeSpec(
    format: String?,
    sampleRate: Int,
    bitDepth: Int,
    bitrateKbps: Int,
): String {
    val bitrateText = formatBitrateLabel(bitrateKbps)
    if (isDsdAudio(sampleRate, format)) {
        val fmtUpper = format.orEmpty().trim().uppercase(Locale.US)
        val tier = when {
            sampleRate >= 22_000_000 || fmtUpper.contains("DSD512") -> "DSD512"
            sampleRate >= 11_000_000 || fmtUpper.contains("DSD256") -> "DSD256"
            sampleRate >= 5_600_000 || fmtUpper.contains("DSD128") -> "DSD128"
            else -> "DSD64"
        }
        val mhz = if (sampleRate >= 2_800_000) {
            String.format(Locale.US, "%.1f MHz", sampleRate / 1_000_000.0)
        } else {
            "2.8 MHz"
        }
        return if (!bitrateText.isNullOrBlank()) {
            "$tier · $mhz · $bitrateText"
        } else {
            "$tier · $mhz"
        }
    }

    val parts = ArrayList<String>(3)
    val cleanCodec = format.orEmpty()
        .trim()
        .uppercase(Locale.US)
        .substringBefore(' ')
        .substringBefore('/')
    if (cleanCodec.isNotEmpty()) {
        parts.add(cleanCodec)
    }

    val rateStr = if (sampleRate > 0) {
        if (sampleRate % 1000 == 0) {
            "${sampleRate / 1000} kHz"
        } else {
            String.format(Locale.US, "%.1f kHz", sampleRate / 1000.0)
        }
    } else {
        ""
    }

    when {
        bitDepth > 0 && rateStr.isNotEmpty() -> parts.add("${bitDepth}-bit / $rateStr")
        rateStr.isNotEmpty() -> parts.add(rateStr)
        bitDepth > 0 -> parts.add("${bitDepth}-bit")
    }

    if (!bitrateText.isNullOrBlank()) {
        parts.add(bitrateText)
    }

    return parts.joinToString(" · ")
}

private fun extractPhysicalPathForDisplay(raw: String?): String {
    val trimmed = raw?.trim().orEmpty()
    if (trimmed.isEmpty()) return ""
    val withoutScheme = when {
        trimmed.startsWith("sacd-iso://", ignoreCase = true) -> trimmed.substring("sacd-iso://".length)
        trimmed.startsWith("embedded-cue://", ignoreCase = true) -> trimmed.substring("embedded-cue://".length)
        else -> trimmed
    }
    val cutHash = withoutScheme.indexOf('#')
    val cutQuery = withoutScheme.indexOf('?')
    val cutIdx = when {
        cutHash >= 0 && cutQuery >= 0 -> minOf(cutHash, cutQuery)
        cutHash >= 0 -> cutHash
        cutQuery >= 0 -> cutQuery
        else -> -1
    }
    return if (cutIdx >= 0) withoutScheme.substring(0, cutIdx) else withoutScheme
}

private fun resolveDeleteTargetFileMeta(
    track: LocalTrack,
    isVirtualCueOrIso: Boolean,
): DeleteTargetFileMeta {
    val physAudio = extractPhysicalPathForDisplay(track.filePath)
    val audioFile = if (physAudio.isNotBlank()) File(physAudio) else null
    val physCue = track.cuePath
        ?.trim()
        ?.takeIf { it.isNotEmpty() && !it.startsWith("embedded-cue://", ignoreCase = true) }
    val cueFile = physCue?.let { File(it) }

    val displayName = when {
        isVirtualCueOrIso && cueFile != null && cueFile.name.isNotBlank() -> cueFile.name
        audioFile != null && audioFile.name.isNotBlank() -> audioFile.name
        else -> track.title
    }
    val sizeBytes = when {
        audioFile != null && audioFile.isFile -> audioFile.length()
        cueFile != null && cueFile.isFile -> cueFile.length()
        else -> 0L
    }
    val sizeText = if (sizeBytes > 0L) formatBytesSize(sizeBytes) else ""
    return DeleteTargetFileMeta(displayName = displayName, sizeText = sizeText)
}

private fun formatHeroClockSpec(
    sampleRate: Int,
    bitDepth: Int,
    format: String?,
): String {
    if (isDsdAudio(sampleRate, format)) {
        val mhz = if (sampleRate >= 2_800_000) {
            String.format(Locale.US, "%.1f MHz", sampleRate / 1_000_000.0)
        } else {
            "2.8 MHz"
        }
        val tier = when {
            sampleRate >= 22_000_000 -> "DSD512"
            sampleRate >= 11_000_000 -> "DSD256"
            sampleRate >= 5_600_000 -> "DSD128"
            else -> "DSD64"
        }
        return "$tier · $mhz / 1-bit"
    }
    if (sampleRate > 0) {
        val khz = String.format(Locale.US, "%.1f kHz", sampleRate / 1000.0)
        return if (bitDepth > 0) {
            "$khz / ${bitDepth}-bit"
        } else {
            khz
        }
    }
    return "0.0 kHz / -- bit"
}

private fun resolveEffectiveAudioPath(
    track: LocalTrack?,
    meta: PlaybackMeta,
): String {
    val staged = meta.cloudStagedFilePath?.trim().orEmpty()
    if (staged.isNotEmpty()) return staged
    return track?.filePath?.trim().orEmpty()
}

// ============================================================================
// 1-Tap Alternate Masterings A/B Compare Sheet ("同秒帧级切源")
// ============================================================================

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun AlternateMasteringsSheet(
    viewModel: AppViewModel,
    currentTrack: LocalTrack,
    onDismiss: () -> Unit,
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
    ) {
        AlternateMasteringsSheetContent(
            viewModel = viewModel,
            currentTrack = currentTrack,
            onDismiss = onDismiss,
        )
    }
}

@Composable
private fun AlternateMasteringsSheetContent(
    viewModel: AppViewModel,
    currentTrack: LocalTrack,
    onDismiss: () -> Unit,
) {
    val colors = DapColors.current
    val altState by viewModel.alternateMasteringsState.collectAsStateWithLifecycle()
    val abState by viewModel.abCompareState.collectAsStateWithLifecycle()

    LaunchedEffect(currentTrack.id) {
        viewModel.findAlternateMasterings(currentTrack)
    }

    val currentSpec = formatAudioSpecShort(
        currentTrack.sampleRate,
        currentTrack.bitDepth,
        currentTrack.format,
    )

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(max = 540.dp)
            .navigationBarsPadding()
            .padding(horizontal = 16.dp)
            .padding(bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        // Header Row (>= 44dp close button)
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.weight(1f),
            ) {
                Icon(
                    imageVector = Icons.Rounded.SwapHoriz,
                    contentDescription = null,
                    tint = colors.gold,
                    modifier = Modifier.size(19.dp),
                )
                Text(
                    text = "A/B 母带对比",
                    color = colors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
            }

            IconButton(
                onClick = onDismiss,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "关闭 A/B 对比",
                    tint = colors.textSecondary,
                    modifier = Modifier.size(19.dp),
                )
            }
        }

        // Honest timing note (no claim of zero-sample phase lock across differing sample rates)
        Text(
            text = "按当前播放秒数执行同秒帧级切源；跨采样率或跨 PCM/DSD 切换时硬件时钟将自动重新锁相。",
            color = colors.textSecondary,
            fontSize = 12.sp,
            lineHeight = 16.sp,
        )

        // Current Active Source Card
        Surface(
            shape = RoundedCornerShape(10.dp),
            color = colors.elevated,
            border = BorderStroke(0.75.dp, colors.gold.copy(alpha = 0.45f)),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                AlbumThumbImage(
                    pathOrUrl = currentTrack.coverPath,
                    sizeDp = 40.dp,
                    isFullStage = false,
                    cornerRadius = 6.dp,
                    contentDescription = currentTrack.title,
                )
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = "当前音源",
                            color = colors.gold,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                        )
                        Text(
                            text = "· $currentSpec",
                            color = colors.textSecondary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                    Text(
                        text = currentTrack.title,
                        color = colors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${currentTrack.artist.ifBlank { "未知艺术家" }} · ${formatDurationClock(currentTrack.durationSecs)}",
                        color = colors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.border)

        val slotA = abState.slotA
        val slotB = abState.slotB
        if (slotA != null && slotB != null) {
            val blindLocked = (abState.blindMode || abState.abxMode) && !abState.blindRevealed
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = colors.elevated,
                border = BorderStroke(
                    0.75.dp,
                    if (blindLocked) colors.border else colors.gold.copy(alpha = 0.5f),
                ),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 10.dp, vertical = 9.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = if (blindLocked) {
                                "版本 X vs 版本 Y"
                            } else {
                                "A ${slotA.specBadge.ifBlank { formatAudioSpecShort(slotA.track.sampleRate, slotA.track.bitDepth, slotA.track.format) }} vs B ${slotB.specBadge.ifBlank { formatAudioSpecShort(slotB.track.sampleRate, slotB.track.bitDepth, slotB.track.format) }}"
                            },
                            color = if (blindLocked) colors.textSecondary else colors.gold,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }

                    Surface(
                        onClick = {
                            if (!blindLocked) {
                                viewModel.compareTrackEditions(
                                    trackA = slotA.track,
                                    labelA = slotA.editionLabel.ifBlank { "槽 A · ${slotA.specBadge}" },
                                    trackB = slotB.track,
                                    labelB = slotB.editionLabel.ifBlank { "槽 B · ${slotB.specBadge}" },
                                )
                                onDismiss()
                            }
                        },
                        enabled = !blindLocked,
                        shape = RoundedCornerShape(8.dp),
                        color = if (blindLocked) colors.surface else colors.goldMuted,
                        border = BorderStroke(
                            0.75.dp,
                            if (blindLocked) colors.border else colors.gold.copy(alpha = 0.6f),
                        ),
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(44.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 12.dp),
                            horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.GraphicEq,
                                contentDescription = null,
                                tint = if (blindLocked) colors.textMuted else colors.gold,
                                modifier = Modifier.size(16.dp),
                            )
                            Text(
                                text = if (blindLocked) {
                                    "揭晓盲听后可查看客观母带对比"
                                } else {
                                    "母带声学对比报告 (A vs B)"
                                },
                                color = if (blindLocked) colors.textMuted else colors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        val candidates = altState.items.filterNot { it.id == currentTrack.id }
        when {
            altState.loading -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(160.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(
                            color = colors.gold,
                            strokeWidth = 2.dp,
                            modifier = Modifier.size(22.dp),
                        )
                        Text(
                            text = "正在检索同曲目其他母带版本...",
                            color = colors.textSecondary,
                            fontSize = 12.sp,
                        )
                    }
                }
            }

            !altState.error.isNullOrBlank() -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(160.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text(
                            text = altState.error.orEmpty(),
                            color = colors.amber,
                            fontSize = 12.sp,
                            textAlign = TextAlign.Center,
                        )
                        Surface(
                            onClick = { viewModel.findAlternateMasterings(currentTrack) },
                            shape = RoundedCornerShape(8.dp),
                            color = colors.elevated,
                            border = BorderStroke(0.75.dp, colors.border),
                            modifier = Modifier.height(44.dp),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 18.dp),
                            ) {
                                Text(
                                    text = "重试检索",
                                    color = colors.textPrimary,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                )
                            }
                        }
                    }
                }
            }

            candidates.isEmpty() -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(160.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Album,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(30.dp),
                        )
                        Text(
                            text = "未在本地曲库发现其他母带版本",
                            color = colors.textSecondary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = "同时收录同曲目的 CD (16/44.1)、Hi-Res (24/96+) 或 DSD 版本后可一键切源对比",
                            color = colors.textMuted,
                            fontSize = 11.sp,
                            textAlign = TextAlign.Center,
                            lineHeight = 16.sp,
                        )
                    }
                }
            }

            else -> {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false)
                        .heightIn(max = 280.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    itemsIndexed(
                        items = candidates,
                        key = { idx, item -> "${item.id}_$idx" },
                        contentType = { _, _ -> "alt_mastering_card" },
                    ) { idx, candidate ->
                        val spec = formatAudioSpecShort(
                            candidate.sampleRate,
                            candidate.bitDepth,
                            candidate.format,
                        )
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 4.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                AlbumThumbImage(
                                    pathOrUrl = candidate.coverPath,
                                    sizeDp = 40.dp,
                                    isFullStage = false,
                                    cornerRadius = 6.dp,
                                    contentDescription = candidate.title,
                                )
                                Column(
                                    modifier = Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Text(
                                        text = "$spec · ${formatDurationClock(candidate.durationSecs)}",
                                        color = colors.textSecondary,
                                        fontSize = 11.sp,
                                        fontFamily = FontFamily.Monospace,
                                        maxLines = 1,
                                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                    )
                                    Text(
                                        text = candidate.title,
                                        color = colors.textPrimary,
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.Medium,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    Text(
                                        text = candidate.artist.ifBlank { "未知艺术家" },
                                        color = colors.textSecondary,
                                        fontSize = 11.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Surface(
                                    onClick = {
                                        viewModel.compareTrackEditions(
                                            trackA = currentTrack,
                                            labelA = "当前 · $currentSpec",
                                            trackB = candidate,
                                            labelB = "候选 · $spec",
                                        )
                                        onDismiss()
                                    },
                                    shape = RoundedCornerShape(8.dp),
                                    color = colors.elevated,
                                    border = BorderStroke(0.75.dp, colors.cyan.copy(alpha = 0.45f)),
                                    modifier = Modifier
                                        .weight(0.32f)
                                        .height(44.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text(
                                            text = "对比频谱",
                                            color = colors.cyan,
                                            fontSize = 12.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                        )
                                    }
                                }

                                Surface(
                                    onClick = {
                                        viewModel.setAbTrackA(currentTrack)
                                        viewModel.setAbTrackB(candidate)
                                        onDismiss()
                                    },
                                    shape = RoundedCornerShape(8.dp),
                                    color = colors.elevated,
                                    border = BorderStroke(0.75.dp, colors.border),
                                    modifier = Modifier
                                        .weight(0.30f)
                                        .height(44.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text(
                                            text = "设为 B 槽",
                                            color = colors.textPrimary,
                                            fontSize = 12.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                        )
                                    }
                                }

                                Surface(
                                    onClick = {
                                        val pos = viewModel.playbackPositionSecs.doubleValue
                                        viewModel.switchAlternateMastering(currentTrack, candidate, pos)
                                        onDismiss()
                                    },
                                    shape = RoundedCornerShape(8.dp),
                                    color = colors.gold,
                                    modifier = Modifier
                                        .weight(0.38f)
                                        .height(44.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text(
                                            text = "同秒切源",
                                            color = colors.onGold,
                                            fontSize = 12.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                            }

                            if (idx < candidates.lastIndex) {
                                HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)
                            }
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// v8.0 Sleep Timer Modal Sheet (播完当前曲停止 / 播完本张专辑停止 / 15..90 分钟)
// ============================================================================

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SleepTimerSheet(
    activeMode: String,
    targetAtEpochSecs: Long?,
    onSelectMode: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = DapColors.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val normalized = when (activeMode.trim()) {
        "afterCurrent" -> "afterTrack"
        "" -> "off"
        else -> activeMode.trim()
    }
    val activeCountdown = formatCompactGracefulStopBadge(normalized, targetAtEpochSecs)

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
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 16.dp)
                .padding(bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Timer,
                        contentDescription = null,
                        tint = colors.gold,
                        modifier = Modifier.size(19.dp),
                    )
                    Text(
                        text = "睡眠定时",
                        color = colors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    if (activeCountdown != null) {
                        Text(
                            text = "· $activeCountdown",
                            color = colors.gold,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }

                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭睡眠定时",
                        tint = colors.textSecondary,
                        modifier = Modifier.size(19.dp),
                    )
                }
            }

            // Primary audiophile modes: Off / After Track / After Album
            val primaryOptions = listOf(
                Triple("off", "关闭定时", "保持连续播放"),
                Triple("afterTrack", "播完当前曲停止", "自然排空曲尾后停机并释放音频硬件与唤醒锁"),
                Triple("afterAlbum", "播完本张专辑停止", "播完当前专辑最后一曲后自然停机待机"),
            )

            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                primaryOptions.forEach { (modeKey, title, subtitle) ->
                    val selected = normalized == modeKey
                    Surface(
                        onClick = { onSelectMode(modeKey) },
                        shape = RoundedCornerShape(9.dp),
                        color = if (selected && modeKey != "off") colors.goldMuted else colors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) colors.gold.copy(alpha = 0.6f) else colors.borderSubtle,
                        ),
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 52.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Text(
                                    text = title,
                                    color = if (selected && modeKey != "off") colors.gold else colors.textPrimary,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Text(
                                    text = subtitle,
                                    color = colors.textMuted,
                                    fontSize = 11.sp,
                                    lineHeight = 15.sp,
                                )
                            }
                            if (selected) {
                                Icon(
                                    imageVector = Icons.Rounded.Check,
                                    contentDescription = null,
                                    tint = colors.gold,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)

            Text(
                text = "按分钟倒计时",
                color = colors.textSecondary,
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
            )

            val minuteOptions = listOf(
                "timer15" to "15m",
                "timer30" to "30m",
                "timer45" to "45m",
                "timer60" to "60m",
                "timer90" to "90m",
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                minuteOptions.forEach { (modeKey, label) ->
                    val selected = normalized == modeKey
                    Surface(
                        onClick = { onSelectMode(modeKey) },
                        shape = RoundedCornerShape(8.dp),
                        color = if (selected) colors.gold else colors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) colors.gold else colors.border,
                        ),
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = label,
                                color = if (selected) colors.onGold else colors.textPrimary,
                                fontSize = 12.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// v8.0 External UAC1/UAC2 Hardware Register Volume Drawer
// ============================================================================

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun UsbHardwareVolumeSheet(
    deviceName: String,
    vol: UsbHardwareVolumeState,
    onSetDb: (Float) -> Unit,
    onStep: (Int) -> Unit,
    onToggleMute: () -> Unit,
    onDismiss: () -> Unit,
) {
    val colors = DapColors.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var sliderDb by remember(vol.currentDb, vol.minDb, vol.maxDb) {
        mutableFloatStateOf(vol.currentDb.coerceIn(vol.minDb, vol.maxDb))
    }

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
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 16.dp)
                .padding(bottom = 18.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = deviceName,
                        color = colors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = String.format(
                            Locale.US,
                            "硬件寄存器范围 %.1f .. %.1f dB · 步进 %.2f dB",
                            vol.minDb,
                            vol.maxDb,
                            vol.stepDb,
                        ),
                        color = colors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }

                Text(
                    text = if (vol.muted) "已静音" else String.format(Locale.US, "%.1f dB", sliderDb),
                    color = if (vol.muted) colors.amber else colors.gold,
                    fontSize = 18.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Surface(
                    onClick = { onStep(-1) },
                    shape = RoundedCornerShape(9.dp),
                    color = colors.elevated,
                    border = BorderStroke(0.75.dp, colors.border),
                    modifier = Modifier.size(44.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.Remove,
                            contentDescription = "减小硬件音量",
                            tint = colors.textPrimary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }

                val valueRange = if (vol.maxDb > vol.minDb + 0.01f) vol.minDb..vol.maxDb else -64f..0f
                Slider(
                    value = sliderDb.coerceIn(valueRange.start, valueRange.endInclusive),
                    onValueChange = { sliderDb = it },
                    onValueChangeFinished = { onSetDb(sliderDb) },
                    valueRange = valueRange,
                    colors = SliderDefaults.colors(
                        thumbColor = colors.gold,
                        activeTrackColor = colors.gold,
                        inactiveTrackColor = colors.border,
                    ),
                    modifier = Modifier.weight(1f),
                )

                Surface(
                    onClick = { onStep(1) },
                    shape = RoundedCornerShape(9.dp),
                    color = colors.elevated,
                    border = BorderStroke(0.75.dp, colors.border),
                    modifier = Modifier.size(44.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.Add,
                            contentDescription = "增大硬件音量",
                            tint = colors.textPrimary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }

                if (vol.muteSupported) {
                    Surface(
                        onClick = onToggleMute,
                        shape = RoundedCornerShape(9.dp),
                        color = if (vol.muted) colors.amberMuted else colors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (vol.muted) colors.amber.copy(alpha = 0.55f) else colors.border,
                        ),
                        modifier = Modifier.size(44.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(
                                imageVector = if (vol.muted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                                contentDescription = if (vol.muted) "取消静音" else "静音",
                                tint = if (vol.muted) colors.amber else colors.textSecondary,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                }
            }

            Text(
                text = "通过 USB 控制端点直写解码芯片硬件衰减器，PCM / DSD 采样位流保持 1.0 零改动。",
                color = colors.textMuted,
                fontSize = 11.sp,
                lineHeight = 15.sp,
            )
        }
    }
}

// ============================================================================
// v13.0 Track Anchor Bookmarks & Transport-Only Passage A-B Loop Bar
// ============================================================================

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun BookmarkAndAbLoopBar(
    abLoop: AbLoopUiState,
    bookmarks: List<TrackBookmark>,
    canAddBookmark: Boolean,
    onCycleAbLoop: () -> Unit,
    onClearAbLoop: () -> Unit,
    onRequestAddBookmark: () -> Unit,
    onSeekBookmark: (Double) -> Unit,
    onDeleteBookmark: (String) -> Unit,
) {
    val colors = DapColors.current
    val scrollState = rememberScrollState()
    val abLabel = when (abLoop.mode) {
        "armedA" -> "A ${formatDurationClock(abLoop.pointASecs ?: 0.0)} · 定B"
        "looping" -> "A-B ${formatDurationClock(abLoop.pointASecs ?: 0.0)}-${formatDurationClock(abLoop.pointBSecs ?: 0.0)}"
        else -> "A-B 复读"
    }
    val abActive = abLoop.mode != "off"

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 4.dp)
            .horizontalScroll(scrollState),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Transport-only A-B passage loop pill (tap cycles off -> A -> A-B -> off, long-press clears)
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = when (abLoop.mode) {
                "looping" -> colors.goldMuted
                "armedA" -> colors.amberMuted
                else -> colors.elevated
            },
            border = BorderStroke(
                0.75.dp,
                when (abLoop.mode) {
                    "looping" -> colors.gold.copy(alpha = 0.65f)
                    "armedA" -> colors.amber.copy(alpha = 0.6f)
                    else -> colors.border
                },
            ),
            modifier = Modifier
                .heightIn(min = 28.dp)
                .clip(RoundedCornerShape(12.dp))
                .combinedClickable(
                    onClick = onCycleAbLoop,
                    onLongClick = { if (abActive) onClearAbLoop() },
                ),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Repeat,
                    contentDescription = "A-B 片段复读",
                    tint = when (abLoop.mode) {
                        "looping" -> colors.gold
                        "armedA" -> colors.amber
                        else -> colors.textSecondary
                    },
                    modifier = Modifier.size(13.dp),
                )
                Text(
                    text = abLabel,
                    color = when (abLoop.mode) {
                        "looping" -> colors.gold
                        "armedA" -> colors.amber
                        else -> colors.textSecondary
                    },
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = if (abActive) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    style = TextStyle(
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                        platformStyle = PlatformTextStyle(includeFontPadding = false),
                    ),
                )
            }
        }

        if (canAddBookmark) {
            Surface(
                onClick = onRequestAddBookmark,
                shape = RoundedCornerShape(12.dp),
                color = colors.elevated,
                border = BorderStroke(0.75.dp, colors.border),
                modifier = Modifier.heightIn(min = 28.dp),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Add,
                        contentDescription = "添加乐章锚点",
                        tint = colors.amber,
                        modifier = Modifier.size(13.dp),
                    )
                    Text(
                        text = "锚点",
                        color = colors.textPrimary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                        style = TextStyle(
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                    )
                }
            }
        }

        bookmarks.forEach { bm ->
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = colors.amberMuted,
                border = BorderStroke(0.75.dp, colors.amber.copy(alpha = 0.45f)),
                modifier = Modifier
                    .heightIn(min = 28.dp)
                    .clip(RoundedCornerShape(12.dp))
                    .combinedClickable(
                        onClick = { onSeekBookmark(bm.positionSecs) },
                        onLongClick = { onDeleteBookmark(bm.id) },
                    ),
            ) {
                Row(
                    modifier = Modifier.padding(start = 8.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = formatDurationClock(bm.positionSecs),
                        color = colors.amber,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                        style = TextStyle(
                            fontFeatureSettings = TABULAR_NUMS_FEATURE,
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                    )
                    if (bm.label.isNotBlank()) {
                        Text(
                            text = bm.label,
                            color = colors.textPrimary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.widthIn(max = 88.dp),
                            style = TextStyle(
                                platformStyle = PlatformTextStyle(includeFontPadding = false),
                            ),
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(20.dp)
                            .clip(CircleShape)
                            .clickable { onDeleteBookmark(bm.id) },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "删除锚点",
                            tint = colors.textSecondary,
                            modifier = Modifier.size(12.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AddTrackBookmarkDialog(
    positionSecs: Double,
    onDismiss: () -> Unit,
    onConfirm: (String) -> Unit,
) {
    val colors = DapColors.current
    var label by remember { mutableStateOf("") }
    val presets = remember { listOf("华彩段", "乐章起", "人声段", "声场对比") }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            shape = RoundedCornerShape(14.dp),
            color = colors.surface,
            border = BorderStroke(1.dp, colors.border),
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 20.dp)
                .imePadding(),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "添加乐章锚点",
                        color = colors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = formatDurationClock(positionSecs),
                        color = colors.amber,
                        fontSize = 13.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    presets.forEach { preset ->
                        val selected = label == preset
                        Surface(
                            onClick = { label = preset },
                            shape = RoundedCornerShape(10.dp),
                            color = if (selected) colors.amberMuted else colors.elevated,
                            border = BorderStroke(
                                0.75.dp,
                                if (selected) colors.amber.copy(alpha = 0.6f) else colors.border,
                            ),
                            modifier = Modifier.heightIn(min = 32.dp),
                        ) {
                            Box(
                                contentAlignment = Alignment.Center,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            ) {
                                Text(
                                    text = preset,
                                    color = if (selected) colors.amber else colors.textSecondary,
                                    fontSize = 12.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                )
                            }
                        }
                    }
                }

                OutlinedTextField(
                    value = label,
                    onValueChange = { if (it.length <= 24) label = it },
                    singleLine = true,
                    placeholder = {
                        Text(
                            text = "输入段落备注（如：华彩段 / 第二乐章）",
                            color = colors.textMuted,
                            fontSize = 12.sp,
                        )
                    },
                    textStyle = TextStyle(
                        color = colors.textPrimary,
                        fontSize = 13.sp,
                    ),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = colors.gold,
                        unfocusedBorderColor = colors.border,
                        focusedContainerColor = colors.elevated,
                        unfocusedContainerColor = colors.elevated,
                        cursorColor = colors.gold,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Surface(
                        onClick = onDismiss,
                        shape = RoundedCornerShape(8.dp),
                        color = colors.elevated,
                        border = BorderStroke(0.75.dp, colors.border),
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = "取消",
                                color = colors.textSecondary,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }

                    Surface(
                        onClick = { onConfirm(label.trim().ifBlank { "乐章锚点" }) },
                        shape = RoundedCornerShape(8.dp),
                        color = colors.gold,
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = "保存锚点",
                                color = colors.onGold,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
        }
    }
}
