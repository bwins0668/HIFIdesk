package net.cnhifi.hiresdap.ui.nowplaying

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.PlaylistAdd
import androidx.compose.material.icons.automirrored.rounded.QueueMusic
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteSweep
import androidx.compose.material.icons.rounded.FileDownload
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.MyLocation
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Save
import androidx.compose.material.icons.rounded.SwapVert
import androidx.compose.material.icons.rounded.Timer
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.debounce
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.components.formatGracefulStopLabel
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.abs

private const val QUEUE_WINDOW_LIMIT = 64
private const val QUEUE_WINDOW_PREFETCH_MARGIN = 12

@Immutable
private data class QueueScrollWindowProbe(
    val firstVis: Int,
    val lastVis: Int,
    val winOffset: Int,
    val winSize: Int,
    val loading: Boolean,
)

private data class GracefulStopChoice(
    val mode: String,
    val label: String,
)

private val GRACEFUL_STOP_CHOICES = listOf(
    GracefulStopChoice("off", "关闭"),
    GracefulStopChoice("afterTrack", "播完本曲"),
    GracefulStopChoice("afterAlbum", "播完本专"),
    GracefulStopChoice("timer15", "15m"),
    GracefulStopChoice("timer30", "30m"),
    GracefulStopChoice("timer45", "45m"),
    GracefulStopChoice("timer60", "60m"),
    GracefulStopChoice("timer90", "90m"),
)

private fun computeCenteredWindowOffset(
    anchorIndex: Int,
    totalCount: Int,
    limit: Int = QUEUE_WINDOW_LIMIT,
): Int {
    if (totalCount <= limit) return 0
    return (anchorIndex - limit / 2).coerceIn(0, (totalCount - limit).coerceAtLeast(0))
}

/**
 * V05 Virtualized 50,000-Track Windowed Playback Queue Sheet (`375dp` DAP Ergonomics).
 *
 * CRITICAL SCALING CONTRACT:
 * - Reads `viewModel.queueWindowState` (`total`, `windowOffset`, `items`, `loading`) and invokes
 *   `viewModel.loadQueueWindow(offset, limit = 40)` lazily as the user scrolls.
 * - NEVER reads or subscribes to the full `meta.queue` list.
 * - Anchors initial scroll cleanly to `meta.queueIndex` on open (loading the 40-item window centered
 *   on `queueIndex`).
 * - Crisp `queueTotal` count in header + 1-tap `定位当前` / `存为歌单` / `导出 M3U8` / `清空` / `排序`
 *   actions (all `>= 44dp` touch targets).
 * - Collapsible `44dp` `自然停机` footer bar (expands timer options on demand, saving `48dp` list height).
 * - Collision-safe `LazyColumn` keys (`"${winOffset + localIdx}_${track.id}"`) + explicit `contentType`
 *   so duplicate track IDs in playlists/queues never crash Compose.
 * - Single `navigationBarsPadding()` via `contentWindowInsets = { WindowInsets(0) }`.
 * - Strictly zero GPU blur, zero EQ/DSP controls, zero emojis.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QueueSheet(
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
        QueueSheetContent(
            viewModel = viewModel,
            onDismiss = onDismiss,
        )
    }
}

@OptIn(FlowPreview::class)
@Composable
private fun QueueSheetContent(
    viewModel: AppViewModel,
    onDismiss: () -> Unit,
) {
    val meta by viewModel.playbackMeta.collectAsStateWithLifecycle()
    val queueWindow by viewModel.queueWindowState.collectAsStateWithLifecycle()
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val colors = DapColors.current

    val totalCount = maxOf(meta.queueTotal, queueWindow.total)
    val activeIndex = if (totalCount > 0 && meta.queueIndex in 0 until totalCount) {
        meta.queueIndex
    } else {
        -1
    }

    val listState = rememberLazyListState()
    val coroutineScope = rememberCoroutineScope()

    var saveFormOpen by remember { mutableStateOf(false) }
    var playlistName by remember { mutableStateOf("") }
    var reorderMode by remember { mutableStateOf(false) }
    var gracefulStopExpanded by remember { mutableStateOf(false) }
    var clearConfirmArmed by remember { mutableStateOf(false) }
    var didInitialAnchor by remember { mutableStateOf(false) }
    var lastRequestedOffset by remember { mutableIntStateOf(-1) }
    var lastRevision by remember { mutableStateOf(meta.queueRevision) }

    LaunchedEffect(clearConfirmArmed) {
        if (clearConfirmArmed) {
            delay(3_000L)
            clearConfirmArmed = false
        }
    }

    LaunchedEffect(totalCount) {
        if (totalCount <= 0 && clearConfirmArmed) {
            clearConfirmArmed = false
        }
    }

    // Initial anchor to meta.queueIndex on sheet open: load 40-item window centered on queueIndex.
    LaunchedEffect(totalCount > 0) {
        if (!didInitialAnchor) {
            if (totalCount > 0) {
                didInitialAnchor = true
                val anchor = if (activeIndex >= 0) activeIndex else 0
                val winOffset = computeCenteredWindowOffset(anchor, totalCount, QUEUE_WINDOW_LIMIT)
                lastRequestedOffset = winOffset
                viewModel.loadQueueWindow(winOffset, QUEUE_WINDOW_LIMIT)
                listState.scrollToItem((anchor - 2).coerceAtLeast(0))
            } else {
                // Probe window 0 in case Rust holds items not yet reflected in playbackMeta.queueTotal
                lastRequestedOffset = 0
                viewModel.loadQueueWindow(0, QUEUE_WINDOW_LIMIT)
            }
        }
    }

    // Refresh current visible window whenever Rust mutates queueRevision (move / remove / clear / append).
    LaunchedEffect(meta.queueRevision, totalCount) {
        if (meta.queueRevision != lastRevision) {
            lastRevision = meta.queueRevision
            if (totalCount > 0) {
                val center = (listState.firstVisibleItemIndex + 4).coerceIn(0, totalCount - 1)
                val winOffset = computeCenteredWindowOffset(center, totalCount, QUEUE_WINDOW_LIMIT)
                lastRequestedOffset = winOffset
                viewModel.loadQueueWindow(winOffset, QUEUE_WINDOW_LIMIT)
            }
        }
    }

    // Windowed virtual scroll loader: never fetches the full 50,000-track list, and reconciles
    // automatically once any in-flight window load settles so rapid 7,000+ track flings never leave placeholders.
    LaunchedEffect(listState, totalCount) {
        if (totalCount <= 0) return@LaunchedEffect
        snapshotFlow {
            val layout = listState.layoutInfo
            val visible = layout.visibleItemsInfo
            val (firstVis, lastVis) = if (visible.isEmpty()) {
                val first = listState.firstVisibleItemIndex.coerceIn(0, totalCount - 1)
                first to (first + 10).coerceAtMost(totalCount - 1)
            } else {
                visible.first().index.coerceIn(0, totalCount - 1) to
                    visible.last().index.coerceIn(0, totalCount - 1)
            }
            QueueScrollWindowProbe(
                firstVis = firstVis,
                lastVis = lastVis,
                winOffset = queueWindow.windowOffset,
                winSize = queueWindow.items.size,
                loading = queueWindow.loading,
            )
        }
            .distinctUntilChanged()
            .debounce(70L)
            .collect { probe ->
                val winStart = probe.winOffset
                val winEndExclusive = winStart + probe.winSize
                val coversVisible = probe.winSize > 0 &&
                    probe.firstVis >= winStart &&
                    probe.lastVis < winEndExclusive
                val coversWithPrefetch = coversVisible &&
                    (probe.firstVis - QUEUE_WINDOW_PREFETCH_MARGIN).coerceAtLeast(0) >= winStart &&
                    (probe.lastVis + QUEUE_WINDOW_PREFETCH_MARGIN).coerceAtMost(totalCount - 1) < winEndExclusive
                if (!coversWithPrefetch) {
                    val mid = ((probe.firstVis + probe.lastVis) / 2).coerceIn(0, totalCount - 1)
                    val desiredOffset = computeCenteredWindowOffset(mid, totalCount, QUEUE_WINDOW_LIMIT)
                    if (desiredOffset != lastRequestedOffset || (!probe.loading && !coversVisible)) {
                        lastRequestedOffset = desiredOffset
                        viewModel.loadQueueWindow(desiredOffset, QUEUE_WINDOW_LIMIT)
                    }
                }
            }
    }

    val activeStopMode = meta.gracefulStopMode.ifBlank { "off" }.let {
        if (it == "afterCurrent") "afterTrack" else it
    }
    val gracefulStopLabel = formatGracefulStopLabel(activeStopMode, meta.gracefulStopTargetAt)

    fun submitSavePlaylist() {
        val trimmed = playlistName.trim()
        if (trimmed.isNotEmpty()) {
            viewModel.saveQueueAsPlaylist(trimmed)
            playlistName = ""
            saveFormOpen = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .heightIn(max = 580.dp),
    ) {
        // Header Row 1: Title + Crisp queueTotal Badge + Reorder Toggle + 44dp Close Target
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 14.dp, end = 6.dp, top = 2.dp, bottom = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.weight(1f),
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.QueueMusic,
                    contentDescription = null,
                    tint = colors.gold,
                    modifier = Modifier.size(18.dp),
                )
                Text(
                    text = "播放队列",
                    color = colors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
                val formattedTotal = String.format(Locale.US, "%,d", totalCount)
                val countBadge = if (activeIndex in 0 until totalCount) {
                    val formattedPos = String.format(Locale.US, "%,d", activeIndex + 1)
                    "$formattedPos / $formattedTotal 首"
                } else {
                    "$formattedTotal 首"
                }
                Text(
                    text = countBadge,
                    color = colors.textSecondary,
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                if (queueWindow.loading && totalCount > 0) {
                    CircularProgressIndicator(
                        color = colors.gold,
                        strokeWidth = 1.5.dp,
                        modifier = Modifier.size(12.dp),
                    )
                }
            }

            Row(verticalAlignment = Alignment.CenterVertically) {
                if (totalCount > 1 || reorderMode) {
                    IconButton(
                        onClick = { reorderMode = !reorderMode },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            imageVector = if (reorderMode) Icons.Rounded.Check else Icons.Rounded.SwapVert,
                            contentDescription = if (reorderMode) "完成排序" else "调整顺序",
                            tint = if (reorderMode) colors.gold else colors.textSecondary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭队列",
                        tint = colors.textSecondary,
                        modifier = Modifier.size(19.dp),
                    )
                }
            }
        }

        // Header Row 2: 1-tap >= 44dp Action Chips (定位当前 / 存为歌单 / 导出 M3U8 / 清空)
        if (totalCount > 0) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 14.dp, end = 14.dp, bottom = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                QueueHeaderActionChip(
                    label = "定位当前",
                    icon = Icons.Rounded.MyLocation,
                    active = false,
                    enabled = activeIndex >= 0,
                    onClick = {
                        clearConfirmArmed = false
                        coroutineScope.launch {
                            if (activeIndex in 0 until totalCount) {
                                val winOffset = computeCenteredWindowOffset(activeIndex, totalCount, QUEUE_WINDOW_LIMIT)
                                lastRequestedOffset = winOffset
                                viewModel.loadQueueWindow(winOffset, QUEUE_WINDOW_LIMIT)
                                val target = (activeIndex - 2).coerceAtLeast(0)
                                if (abs(listState.firstVisibleItemIndex - target) > 36) {
                                    listState.scrollToItem(target)
                                } else {
                                    listState.animateScrollToItem(target)
                                }
                            }
                        }
                    },
                    modifier = Modifier.weight(1f),
                )

                QueueHeaderActionChip(
                    label = "存为歌单",
                    icon = Icons.AutoMirrored.Rounded.PlaylistAdd,
                    active = saveFormOpen,
                    enabled = true,
                    onClick = {
                        clearConfirmArmed = false
                        saveFormOpen = !saveFormOpen
                    },
                    modifier = Modifier.weight(1f),
                )

                QueueHeaderActionChip(
                    label = "导出 M3U8",
                    icon = Icons.Rounded.FileDownload,
                    active = false,
                    enabled = true,
                    onClick = {
                        clearConfirmArmed = false
                        viewModel.exportPlaylistM3u8(null)
                    },
                    modifier = Modifier.weight(1.08f),
                )

                QueueHeaderActionChip(
                    label = if (clearConfirmArmed) "确认清空" else "清空",
                    icon = Icons.Rounded.DeleteSweep,
                    active = clearConfirmArmed,
                    danger = clearConfirmArmed,
                    enabled = true,
                    onClick = {
                        if (!clearConfirmArmed) {
                            clearConfirmArmed = true
                        } else {
                            clearConfirmArmed = false
                            reorderMode = false
                            saveFormOpen = false
                            lastRequestedOffset = -1
                            viewModel.clearQueue()
                        }
                    },
                    modifier = Modifier.weight(if (clearConfirmArmed) 1.08f else 0.76f),
                )
            }
        }

        // DAC Crystal Oscillator Clock-Domain Coalescing Bar (reduces external USB DAC relay clicks)
        if (totalCount > 1) {
            val switches = queueWindow.upcomingClockSwitches
            val isZeroSwitch = switches == 0
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 14.dp, end = 14.dp, bottom = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Box(
                        modifier = Modifier
                            .size(7.dp)
                            .background(if (isZeroSwitch) colors.emerald else colors.amber, CircleShape),
                    )
                    Text(
                        text = if (isZeroSwitch) {
                            "同钟域零切换"
                        } else {
                            "预计时钟切换 $switches 次"
                        },
                        color = if (isZeroSwitch) colors.emerald else colors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Surface(
                    onClick = { viewModel.coalesceQueueByClockDomain() },
                    enabled = !isZeroSwitch,
                    modifier = Modifier.heightIn(min = 38.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = if (!isZeroSwitch) colors.goldMuted else colors.elevated,
                    border = BorderStroke(
                        0.75.dp,
                        if (!isZeroSwitch) colors.gold.copy(alpha = 0.55f) else colors.border,
                    ),
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "同钟域归并",
                            color = if (!isZeroSwitch) colors.gold else colors.textMuted,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                        )
                    }
                }
            }
        }

        // Compact Inline "存为歌单" Name Prompt (flattened — zero outer Surface(border) box-in-box)
        if (saveFormOpen && totalCount > 0) {
            val trimmed = playlistName.trim()
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 14.dp, end = 14.dp, bottom = 10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = playlistName,
                    onValueChange = { if (it.length <= 64) playlistName = it },
                    singleLine = true,
                    placeholder = {
                        Text(
                            text = "输入歌单名称 (${String.format(Locale.US, "%,d", totalCount)} 首曲目)...",
                            color = colors.textMuted,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    },
                    textStyle = TextStyle(
                        color = colors.textPrimary,
                        fontSize = 13.sp,
                    ),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { submitSavePlaylist() }),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = colors.gold,
                        unfocusedBorderColor = colors.border,
                        focusedContainerColor = colors.bg,
                        unfocusedContainerColor = colors.bg,
                        cursorColor = colors.gold,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Surface(
                        onClick = {
                            playlistName = ""
                            saveFormOpen = false
                        },
                        shape = RoundedCornerShape(8.dp),
                        color = colors.elevated,
                        border = BorderStroke(0.75.dp, colors.border),
                        modifier = Modifier
                            .weight(0.42f)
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
                        onClick = { submitSavePlaylist() },
                        enabled = trimmed.isNotEmpty(),
                        shape = RoundedCornerShape(8.dp),
                        color = if (trimmed.isNotEmpty()) colors.gold else colors.border,
                        modifier = Modifier
                            .weight(0.58f)
                            .height(44.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.Center,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Save,
                                contentDescription = null,
                                tint = if (trimmed.isNotEmpty()) colors.onGold else colors.textMuted,
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(modifier = Modifier.width(5.dp))
                            Text(
                                text = "保存歌单",
                                color = if (trimmed.isNotEmpty()) colors.onGold else colors.textMuted,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.border)

        // Windowed Virtualized LazyColumn Queue Body (O(1) memory for 50,000+ tracks)
        if (totalCount <= 0) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(220.dp),
                contentAlignment = Alignment.Center,
            ) {
                if (queueWindow.loading) {
                    CircularProgressIndicator(
                        color = colors.gold,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(22.dp),
                    )
                } else {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Album,
                            contentDescription = null,
                            tint = colors.textMuted,
                            modifier = Modifier.size(34.dp),
                        )
                        Text(
                            text = "播放队列为空",
                            color = colors.textSecondary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = "在本地曲库点选专辑或曲目即可加入播放队列",
                            color = colors.textMuted,
                            fontSize = 12.sp,
                        )
                    }
                }
            }
        } else {
            LazyColumn(
                state = listState,
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .heightIn(min = 180.dp, max = 398.dp),
                contentPadding = PaddingValues(vertical = 4.dp),
            ) {
                val winOffset = queueWindow.windowOffset
                val winItems = queueWindow.items
                val winSize = winItems.size
                items(
                    count = totalCount,
                    key = { index -> index },
                    contentType = { index ->
                        val localIdx = index - winOffset
                        if (localIdx in 0 until winSize) "queue_track" else "queue_placeholder"
                    },
                ) { index ->
                    val localIdx = index - winOffset
                    val track = winItems.getOrNull(localIdx)
                    if (track != null) {
                        QueueTrackRow(
                            index = index,
                            totalCount = totalCount,
                            track = track,
                            isActive = index == activeIndex,
                            isPlaying = meta.isPlaying && index == activeIndex,
                            zeroImageMode = uiPrefs.zeroImageTrackMode,
                            reorderMode = reorderMode,
                            onJump = { viewModel.jumpToQueueIndex(index) },
                            onMoveUp = { if (index > 0) viewModel.moveQueueItem(index, index - 1) },
                            onMoveDown = {
                                if (index < totalCount - 1) viewModel.moveQueueItem(index, index + 1)
                            },
                            onRemove = { viewModel.removeQueueIndex(index) },
                        )
                    } else {
                        QueueTrackPlaceholderRow(
                            index = index,
                            totalCount = totalCount,
                            isActive = index == activeIndex,
                            onJump = { viewModel.jumpToQueueIndex(index) },
                        )
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.5.dp, color = colors.border)

        // Collapsible 44dp Graceful Stop Footer (saves 48dp vertical list height when collapsed)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .background(colors.bg),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .clickable { gracefulStopExpanded = !gracefulStopExpanded }
                    .padding(horizontal = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Timer,
                        contentDescription = null,
                        tint = if (activeStopMode != "off") colors.gold else colors.textMuted,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = "自然停机",
                        color = if (activeStopMode != "off") colors.textPrimary else colors.textSecondary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                    if (gracefulStopLabel == null) {
                        Text(
                            text = "· 曲目结束后自动停止",
                            color = colors.textMuted,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                Spacer(modifier = Modifier.width(8.dp))

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (gracefulStopLabel != null) {
                        Text(
                            text = gracefulStopLabel,
                            color = colors.gold,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    } else {
                        Text(
                            text = "已关闭",
                            color = colors.textMuted,
                            fontSize = 11.sp,
                            maxLines = 1,
                        )
                    }
                    Icon(
                        imageVector = if (gracefulStopExpanded) {
                            Icons.Rounded.KeyboardArrowDown
                        } else {
                            Icons.Rounded.KeyboardArrowUp
                        },
                        contentDescription = if (gracefulStopExpanded) "收起自然停机选项" else "展开自然停机选项",
                        tint = if (gracefulStopExpanded || activeStopMode != "off") {
                            colors.gold
                        } else {
                            colors.textSecondary
                        },
                        modifier = Modifier.size(18.dp),
                    )
                }
            }

            if (gracefulStopExpanded) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 14.dp, end = 14.dp, bottom = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    GRACEFUL_STOP_CHOICES.chunked(4).forEach { rowChoices ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            rowChoices.forEach { choice ->
                                val selected = activeStopMode == choice.mode
                                val isGoldSelected = selected && choice.mode != "off"
                                Surface(
                                    onClick = { viewModel.setGracefulStop(choice.mode) },
                                    modifier = Modifier
                                        .weight(1f)
                                        .height(44.dp),
                                    shape = RoundedCornerShape(8.dp),
                                    color = when {
                                        isGoldSelected -> colors.goldMuted
                                        selected -> colors.elevated
                                        else -> colors.surface
                                    },
                                    border = BorderStroke(
                                        width = 0.75.dp,
                                        color = when {
                                            isGoldSelected -> colors.gold.copy(alpha = 0.6f)
                                            selected -> colors.border
                                            else -> colors.borderSubtle
                                        },
                                    ),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        Text(
                                            text = choice.label,
                                            color = when {
                                                isGoldSelected -> colors.gold
                                                selected -> colors.textPrimary
                                                else -> colors.textSecondary
                                            },
                                            fontSize = 11.sp,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            textAlign = TextAlign.Center,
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
private fun QueueHeaderActionChip(
    label: String,
    icon: ImageVector,
    active: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    danger: Boolean = false,
) {
    val colors = DapColors.current
    val fg = when {
        !enabled -> colors.textMuted.copy(alpha = 0.45f)
        danger -> colors.danger
        active -> colors.gold
        else -> colors.textPrimary
    }
    val bg = when {
        danger -> colors.dangerMuted
        active -> colors.goldMuted
        else -> colors.elevated
    }
    val border = when {
        danger -> colors.danger.copy(alpha = 0.65f)
        active -> colors.gold.copy(alpha = 0.55f)
        enabled -> colors.border
        else -> colors.borderSubtle
    }

    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(8.dp),
        color = bg,
        border = BorderStroke(0.75.dp, border),
        modifier = modifier.height(44.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 4.dp),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = label,
                tint = fg,
                modifier = Modifier.size(14.dp),
            )
            Spacer(modifier = Modifier.width(3.dp))
            Text(
                text = label,
                color = fg,
                fontSize = 11.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun QueueTrackPlaceholderRow(
    index: Int,
    totalCount: Int,
    isActive: Boolean,
    onJump: () -> Unit,
) {
    val colors = DapColors.current
    val indexBoxWidth = when {
        totalCount >= 10_000 -> 42.dp
        totalCount >= 1_000 -> 36.dp
        totalCount >= 100 -> 28.dp
        else -> 22.dp
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(60.dp)
            .background(if (isActive) colors.gold.copy(alpha = 0.12f) else Color.Transparent)
            .clickable(onClick = onJump)
            .padding(end = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .width(3.dp)
                .fillMaxHeight()
                .background(if (isActive) colors.gold else Color.Transparent),
        )
        Spacer(modifier = Modifier.width(8.dp))
        Box(
            modifier = Modifier.width(indexBoxWidth),
            contentAlignment = Alignment.CenterEnd,
        ) {
            Text(
                text = (index + 1).toString(),
                color = if (isActive) colors.gold else colors.textMuted,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        Spacer(modifier = Modifier.width(10.dp))
        Box(
            modifier = Modifier
                .size(36.dp)
                .background(colors.elevated, RoundedCornerShape(5.dp)),
        )
        Spacer(modifier = Modifier.width(8.dp))
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth(0.58f)
                    .height(10.dp)
                    .background(colors.elevated, RoundedCornerShape(3.dp)),
            )
            Box(
                modifier = Modifier
                    .fillMaxWidth(0.36f)
                    .height(8.dp)
                    .background(colors.elevated.copy(alpha = 0.7f), RoundedCornerShape(3.dp)),
            )
        }
    }
}

@Composable
private fun QueueTrackRow(
    index: Int,
    totalCount: Int,
    track: LocalTrack,
    isActive: Boolean,
    isPlaying: Boolean,
    zeroImageMode: Boolean,
    reorderMode: Boolean,
    onJump: () -> Unit,
    onMoveUp: () -> Unit,
    onMoveDown: () -> Unit,
    onRemove: () -> Unit,
) {
    val colors = DapColors.current
    val specShort = formatAudioSpecShort(track.sampleRate, track.bitDepth, track.format)
    val indexBoxWidth = when {
        totalCount >= 10_000 -> 42.dp
        totalCount >= 1_000 -> 36.dp
        totalCount >= 100 -> 28.dp
        else -> 22.dp
    }

    val activeIndicatorColor = colors.gold
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 58.dp)
            .background(if (isActive) colors.gold.copy(alpha = 0.12f) else Color.Transparent)
            .drawBehind {
                if (isActive) {
                    drawRect(
                        color = activeIndicatorColor,
                        size = Size(3.dp.toPx(), size.height),
                    )
                }
            }
            .clickable(onClick = onJump)
            .padding(start = 11.dp, end = 4.dp, top = 5.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // Tabular index or playing icon
        Box(
            modifier = Modifier.width(indexBoxWidth),
            contentAlignment = Alignment.CenterEnd,
        ) {
            if (isPlaying) {
                Icon(
                    imageVector = Icons.Rounded.PlayArrow,
                    contentDescription = "播放中",
                    tint = colors.gold,
                    modifier = Modifier.size(16.dp),
                )
            } else {
                val formattedIndex = if (totalCount >= 100) {
                    (index + 1).toString()
                } else {
                    String.format(Locale.US, "%02d", index + 1)
                }
                Text(
                    text = formattedIndex,
                    color = if (isActive) colors.gold else colors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Normal,
                    maxLines = 1,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }

        Spacer(modifier = Modifier.width(8.dp))

        // Hide thumbnail while in reorder mode so 3x 44dp targets never squeeze track title & spec
        if (!zeroImageMode && !reorderMode) {
            AlbumThumbImage(
                pathOrUrl = track.coverPath,
                sizeDp = 36.dp,
                isFullStage = false,
                cornerRadius = 5.dp,
                contentDescription = track.title,
            )
            Spacer(modifier = Modifier.width(8.dp))
        }

        Column(
            modifier = Modifier
                .weight(1f)
                .padding(end = 4.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = track.title,
                color = if (isActive) colors.gold else colors.textPrimary,
                fontSize = 13.sp,
                lineHeight = 17.sp,
                fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Text(
                    text = track.artist.ifBlank { "未知艺术家" },
                    color = if (isActive) colors.textPrimary.copy(alpha = 0.86f) else colors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                Text(
                    text = "· $specShort · ${formatDurationClock(track.durationSecs)}",
                    color = if (isActive) colors.gold.copy(alpha = 0.85f) else colors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }

        // >= 44dp Touch Targets: Single clean 44dp Remove target by default; 44dp Up/Down/Remove in Reorder Mode
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (reorderMode) {
                IconButton(
                    onClick = onMoveUp,
                    enabled = index > 0,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.KeyboardArrowUp,
                        contentDescription = "上移",
                        tint = if (index > 0) colors.textPrimary else colors.textMuted.copy(alpha = 0.3f),
                        modifier = Modifier.size(20.dp),
                    )
                }

                IconButton(
                    onClick = onMoveDown,
                    enabled = index < totalCount - 1,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.KeyboardArrowDown,
                        contentDescription = "下移",
                        tint = if (index < totalCount - 1) {
                            colors.textPrimary
                        } else {
                            colors.textMuted.copy(alpha = 0.3f)
                        },
                        modifier = Modifier.size(20.dp),
                    )
                }
            }

            IconButton(
                onClick = onRemove,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "移出队列",
                    tint = colors.textSecondary,
                    modifier = Modifier.size(17.dp),
                )
            }
        }
    }
}
