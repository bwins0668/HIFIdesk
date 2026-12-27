package net.cnhifi.hiresdap.ui.downloads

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
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Cloud
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.DeleteSweep
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Key
import androidx.compose.material.icons.rounded.LibraryMusic
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Replay
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.DownloadTask
import net.cnhifi.hiresdap.state.stripPrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.state.LocalAlbum
import net.cnhifi.hiresdap.state.TaskStage
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.components.formatEtaLabel
import net.cnhifi.hiresdap.ui.components.formatTransferSpeed
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.roundToInt

private enum class DownloadsFilter(val label: String) {
    ALL("全部"),
    ACTIVE("进行中"),
    ATTENTION("待处理"),
    COMPLETED("已完成"),
}

private val PINNED_HEADER_HEIGHT = 44.dp
private val COLLAPSIBLE_FILTER_ROW_HEIGHT = 44.dp
private const val CANCEL_CONFIRM_BYTES_THRESHOLD = 10L * 1024L * 1024L
private val COMPLETED_TRACK_COUNT_RE = Regex("(\\d+)\\s*(?:首|个音频文件|tracks?)", RegexOption.IGNORE_CASE)
private val LEADING_BRACKET_TAG_RE = Regex("^(?:\\s*【[^】]*】\\s*)+")
private val TRAILING_DATE_RE = Regex("\\s+\\d{4}[-./]\\d{1,2}[-./]\\d{1,2}$")
private val TRAILING_SPEC_OR_DISC_TAG_RE = Regex(
    "(?i)\\s*(?:\\[[^]]*]|\\((?:cd\\s*\\d+|disc\\s*\\d+|disk\\s*\\d+|flac[^)]*|wav[^)]*|dsd[^)]*|sacd[^)]*|hi-?res[^)]*|24[-/ ]?\\d+[^)]*|16[-/ ]?\\d+[^)]*)\\)|（(?:cd\\s*\\d+|disc\\s*\\d+|flac[^）]*|wav[^）]*|dsd[^）]*|sacd[^）]*)）|\\b(?:cd|disc|disk)\\s*\\d+)\\s*$",
)
private val TITLE_PUNCT_NORMALIZE_RE = Regex("[\\s·•._\\-—–/\\\\:：]+")
private val PASSWORD_PREFIX_RE = Regex(
    "^\\s*(?:解压密码|解压缩密码|压缩密码|压缩包密码|提取码|解压码|密码|password|pass|pwd)\\s*[:：=]?\\s*",
    RegexOption.IGNORE_CASE,
)
private val LOW_SPACE_ERROR_RE = Regex("空间不足|剩余空间|no space left|enospc|disk full", RegexOption.IGNORE_CASE)
private val RETRYABLE_LINK_ERROR_RE = Regex("403|410|expired|直链过期|链接失效|timeout|超时|reset|eof|网络异常|connection", RegexOption.IGNORE_CASE)

/**
 * Downloads pipeline screen displaying active/completed SVIP 8-thread download tasks,
 * `lib7zz` auto-extraction & cleanup stages, live `tnum` throughput (`28.4 MB/s`) + ETA,
 * batch pause/resume controls, accidental-cancel guard for >10 MB / `NeedPassword` tasks,
 * multi-disc direct playback & library navigation, and manual `NEED_PASSWORD` unzip prompt dialog.
 */
@Composable
fun DownloadsScreen(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
    bottomContentPadding: Dp = 20.dp,
) {
    val downloadsState by viewModel.downloadsState.collectAsStateWithLifecycle()
    val localAlbums by remember(viewModel) {
        viewModel.libraryState.map { it.albums }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.libraryState.value.albums)

    val defaultTargetDir by remember(viewModel) {
        combine(
            viewModel.storageState.map { it.snapshot.defaultMusicDir }.distinctUntilChanged(),
            viewModel.settingsState.map { it.settings.defaultDownloadDir }.distinctUntilChanged(),
        ) { storageDefault, settingsDefault ->
            storageDefault.ifBlank { settingsDefault }
        }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.storageState.value.snapshot.defaultMusicDir
            .ifBlank { viewModel.settingsState.value.settings.defaultDownloadDir },
    )

    var selectedFilter by rememberSaveable { mutableStateOf(DownloadsFilter.ALL) }
    var pendingCancelTaskId by rememberSaveable { mutableStateOf<String?>(null) }

    val tasks = downloadsState.tasks
    val activeRunningCount = remember(tasks) { tasks.count { it.stage.isActive } }
    val downloadingCount = remember(tasks) { tasks.count { it.stage == TaskStage.Downloading } }
    val pausableCount = remember(tasks) { tasks.count { isPausableStage(it.stage) } }
    val pausedCount = remember(tasks) { tasks.count { it.stage == TaskStage.Paused } }
    val activeCount = remember(tasks) { activeRunningCount + pausedCount }
    val attentionCount = remember(tasks) { tasks.count { isAttentionStage(it.stage) } }
    val completedCount = remember(tasks) { tasks.count { it.stage == TaskStage.Completed } }
    val hasNeedBaiduLogin = remember(tasks) { tasks.any { it.stage == TaskStage.NeedBaiduLogin } }
    val totalSpeedBps = remember(tasks) {
        tasks.sumOf { if (it.stage == TaskStage.Downloading) it.speedBytesPerSec.coerceAtLeast(0L) else 0L }
    }

    val targetStorageLabel = remember(defaultTargetDir) {
        formatCompactStorageSummaryText(defaultTargetDir)
    }
    val targetIsRemovableSd = remember(defaultTargetDir) {
        isRemovableSdPath(defaultTargetDir)
    }

    val filteredTasks = remember(tasks, selectedFilter) {
        val unique = tasks.distinctBy { it.id.ifBlank { "${it.albumTitle}|${it.shareUrl}" } }
        when (selectedFilter) {
            DownloadsFilter.ALL -> unique
            DownloadsFilter.ACTIVE -> unique.filter { it.stage.isActive || it.stage == TaskStage.Paused }
            DownloadsFilter.ATTENTION -> unique.filter { isAttentionStage(it.stage) }
            DownloadsFilter.COMPLETED -> unique.filter { it.stage == TaskStage.Completed }
        }
    }

    val pendingCancelTask = remember(pendingCancelTaskId, tasks) {
        pendingCancelTaskId?.let { id -> tasks.firstOrNull { it.id == id } }
    }

    val listState = rememberLazyListState()
    val density = LocalDensity.current
    val collapsibleHeightPx = remember(density) {
        with(density) { COLLAPSIBLE_FILTER_ROW_HEIGHT.toPx() }
    }
    val headerCollapseOffsetPx = remember { mutableFloatStateOf(0f) }

    LaunchedEffect(selectedFilter) {
        headerCollapseOffsetPx.floatValue = 0f
        listState.scrollToItem(0)
    }

    LaunchedEffect(filteredTasks.size) {
        if (filteredTasks.isEmpty() || (!listState.canScrollForward && !listState.canScrollBackward)) {
            headerCollapseOffsetPx.floatValue = 0f
        }
    }

    val headerNestedScrollConnection = remember(collapsibleHeightPx, listState) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                val deltaY = available.y
                if (deltaY == 0f || collapsibleHeightPx <= 0f) return Offset.Zero
                val current = headerCollapseOffsetPx.floatValue
                if (deltaY < 0f && !listState.canScrollForward && !listState.canScrollBackward) {
                    return Offset.Zero
                }
                val next = (current + deltaY).coerceIn(-collapsibleHeightPx, 0f)
                val consumedY = next - current
                if (consumedY == 0f) return Offset.Zero
                headerCollapseOffsetPx.floatValue = next
                return Offset(0f, consumedY)
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(DapColors.bg)
            .nestedScroll(headerNestedScrollConnection),
    ) {
        // 2-row opaque graphite scroll-away header:
        // Pinned 44dp title + bulk-action bar + collapsible 44dp filter/summary row
        Surface(
            color = DapColors.surface,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                // Row 1 (Pinned 44dp): Title + Active Throughput (hidden when idle) + Bulk Actions + Refresh
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(PINNED_HEADER_HEIGHT)
                        .padding(start = 12.dp, end = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        modifier = Modifier.weight(1f, fill = false),
                    ) {
                        Text(
                            text = "下载任务",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            softWrap = false,
                        )
                        if (downloadingCount > 0) {
                            SpecBadgePill(
                                text = if (totalSpeedBps > 0L) {
                                    formatTransferSpeed(totalSpeedBps)
                                } else {
                                    "下载中"
                                },
                                tone = BadgeTone.GOLD,
                                compact = true,
                            )
                        }
                    }

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (pausableCount > 0) {
                            HeaderCompactActionChip(
                                label = "全部暂停",
                                icon = Icons.Rounded.Pause,
                                bg = DapColors.elevated,
                                fg = DapColors.textPrimary,
                                borderColor = DapColors.border,
                                onClick = { viewModel.pauseAllDownloads() },
                            )
                        }
                        if (pausedCount > 0 && (pausableCount == 0 || completedCount == 0)) {
                            HeaderCompactActionChip(
                                label = "全部继续",
                                icon = Icons.Rounded.PlayArrow,
                                bg = DapColors.goldMuted,
                                fg = DapColors.gold,
                                borderColor = DapColors.gold.copy(alpha = 0.48f),
                                onClick = { viewModel.resumeAllDownloads() },
                            )
                        }
                        if (completedCount > 0) {
                            HeaderCompactActionChip(
                                label = "清除记录",
                                icon = Icons.Rounded.DeleteSweep,
                                bg = DapColors.elevated,
                                fg = DapColors.textSecondary,
                                borderColor = DapColors.border,
                                onClick = {
                                    headerCollapseOffsetPx.floatValue = 0f
                                    viewModel.clearCompletedTasks()
                                },
                            )
                        }
                        IconButton(
                            onClick = { viewModel.refreshDownloads() },
                            modifier = Modifier.size(44.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Refresh,
                                contentDescription = "刷新任务列表",
                                tint = DapColors.gold,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }

                // Row 2 (Collapsible 44dp -> 0dp via layout-phase NestedScrollConnection, zero recomposition)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clipToBounds()
                        .layout { measurable, constraints ->
                            val placeable = measurable.measure(constraints.copy(minHeight = 0))
                            val collapsePx = (-headerCollapseOffsetPx.floatValue)
                                .roundToInt()
                                .coerceIn(0, placeable.height)
                            val visibleHeight = (placeable.height - collapsePx).coerceAtLeast(0)
                            layout(placeable.width, visibleHeight) {
                                placeable.placeRelative(0, -collapsePx)
                            }
                        }
                        .graphicsLayer {
                            alpha = if (collapsibleHeightPx > 0f) {
                                (1f + headerCollapseOffsetPx.floatValue / collapsibleHeightPx)
                                    .coerceIn(0f, 1f)
                            } else {
                                1f
                            }
                        },
                ) {
                    LazyRow(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(COLLAPSIBLE_FILTER_ROW_HEIGHT),
                        contentPadding = PaddingValues(horizontal = 12.dp),
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        val chips = listOf(
                            DownloadsFilter.ALL to tasks.size,
                            DownloadsFilter.ACTIVE to activeCount,
                            DownloadsFilter.ATTENTION to attentionCount,
                            DownloadsFilter.COMPLETED to completedCount,
                        )
                        items(
                            items = chips,
                            key = { it.first.name },
                            contentType = { "filter_chip" },
                        ) { (filter, count) ->
                            val selected = selectedFilter == filter
                            Box(
                                modifier = Modifier
                                    .fillMaxHeight()
                                    .defaultMinSize(minWidth = 44.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .clickable(role = Role.Tab) { selectedFilter = filter },
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = if (selected) DapColors.gold else DapColors.elevated,
                                    border = BorderStroke(
                                        0.75.dp,
                                        if (selected) DapColors.gold else DapColors.border,
                                    ),
                                ) {
                                    Row(
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                                    ) {
                                        Text(
                                            text = filter.label,
                                            color = if (selected) DapColors.bg else DapColors.textSecondary,
                                            fontSize = 11.sp,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                        Text(
                                            text = count.toString(),
                                            color = if (selected) {
                                                DapColors.bg.copy(alpha = 0.72f)
                                            } else {
                                                DapColors.textMuted
                                            },
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                    }
                                }
                            }
                        }

                        item(
                            key = "target_storage_summary",
                            contentType = "storage_summary",
                        ) {
                            Box(
                                modifier = Modifier
                                    .fillMaxHeight()
                                    .defaultMinSize(minWidth = 44.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .clickable(role = Role.Button) { viewModel.selectTab(DapTab.STORAGE) },
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = if (targetIsRemovableSd) DapColors.emeraldMuted else DapColors.elevated,
                                    border = BorderStroke(
                                        0.75.dp,
                                        if (targetIsRemovableSd) {
                                            DapColors.emerald.copy(alpha = 0.42f)
                                        } else {
                                            DapColors.border
                                        },
                                    ),
                                ) {
                                    Row(
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                                    ) {
                                        Icon(
                                            imageVector = if (targetIsRemovableSd) {
                                                Icons.Rounded.SdCard
                                            } else {
                                                Icons.Rounded.Folder
                                            },
                                            contentDescription = null,
                                            tint = if (targetIsRemovableSd) DapColors.emerald else DapColors.gold,
                                            modifier = Modifier.size(12.dp),
                                        )
                                        Text(
                                            text = targetStorageLabel,
                                            color = if (targetIsRemovableSd) {
                                                DapColors.emerald
                                            } else {
                                                DapColors.textSecondary
                                            },
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = FontWeight.Medium,
                                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                // Compact Baidu web-cookie prompt banner when needed
                if (hasNeedBaiduLogin) {
                    Surface(
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.amberMuted,
                        border = BorderStroke(0.75.dp, DapColors.amber.copy(alpha = 0.45f)),
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 12.dp, end = 12.dp, top = 4.dp, bottom = 6.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 10.dp, end = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "有任务等待百度网盘凭证同步",
                                color = DapColors.amber,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Box(
                                modifier = Modifier
                                    .height(44.dp)
                                    .defaultMinSize(minWidth = 44.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .clickable(role = Role.Button) {
                                        viewModel.openAuthWebView(AuthWebViewMode.BAIDU)
                                    }
                                    .padding(horizontal = 4.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = DapColors.gold,
                                ) {
                                    Text(
                                        text = "立即同步",
                                        color = DapColors.bg,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                                    )
                                }
                            }
                        }
                    }
                }

                HorizontalDivider(thickness = 1.dp, color = DapColors.border)
            }
        }

        // Task list
        if (filteredTasks.isEmpty()) {
            DownloadsEmptyState(
                filter = selectedFilter,
                onBrowseCatalog = { viewModel.selectTab(DapTab.CATALOG) },
                onShowAll = { selectedFilter = DownloadsFilter.ALL },
            )
        } else {
            LazyColumn(
                state = listState,
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 8.dp, bottom = bottomContentPadding),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(
                    items = filteredTasks,
                    key = { "dl_task_${it.id.ifBlank { "${it.albumTitle}|${it.shareUrl}" }}" },
                    contentType = { if (it.stage == TaskStage.Completed) "completed_task" else "active_task" },
                ) { task ->
                    if (task.stage == TaskStage.Completed) {
                        val matchedAlbums = remember(
                            task.id,
                            task.outputDir,
                            task.targetDir,
                            task.importedAlbumIds,
                            localAlbums,
                        ) {
                            matchAllLocalAlbumsForTask(task, localAlbums)
                        }
                        val matchedAlbum = remember(matchedAlbums) { matchedAlbums.firstOrNull() }
                        val matchedTrackCount = remember(matchedAlbums) {
                            matchedAlbums.sumOf { it.trackCount.coerceAtLeast(0) }
                        }

                        CompletedDownloadTaskCard(
                            task = task,
                            matchedLocalAlbum = matchedAlbum,
                            matchedAlbumCount = matchedAlbums.size,
                            matchedTrackCount = matchedTrackCount,
                            onOpenAlbum = { viewModel.viewCompletedDownloadInLibrary(task) },
                            onDeleteRecord = { viewModel.cancelTask(task.id) },
                        )
                    } else {
                        ActiveDownloadTaskCard(
                            task = task,
                            onPause = { viewModel.pauseTask(task.id) },
                            onResume = { viewModel.resumeTask(task.id) },
                            onRetry = { viewModel.retryTask(task.id) },
                            onCancel = {
                                if (requiresCancelConfirmation(task)) {
                                    pendingCancelTaskId = task.id
                                } else {
                                    viewModel.cancelTask(task.id)
                                }
                            },
                            onOpenPassword = { viewModel.openPasswordPrompt(task) },
                            onSyncBaiduAndResume = {
                                viewModel.openAuthWebView(AuthWebViewMode.BAIDU)
                            },
                        )
                    }
                }
            }
        }
    }

    // Accidental-cancel guard dialog for >10 MB partial archives or `NeedPassword` kept archives
    if (pendingCancelTask != null) {
        CancelDownloadConfirmDialog(
            task = pendingCancelTask,
            onDismiss = { pendingCancelTaskId = null },
            onConfirmCancel = {
                val targetId = pendingCancelTask.id
                pendingCancelTaskId = null
                viewModel.cancelTask(targetId)
            },
        )
    }

    // Manual unzip password prompt dialog (`NEED_PASSWORD`)
    val passwordTask = downloadsState.passwordPromptTask
    if (passwordTask != null) {
        UnzipPasswordPromptDialog(
            task = passwordTask,
            onDismiss = { viewModel.dismissPasswordPrompt() },
            onSubmit = { pwd -> viewModel.submitPassword(passwordTask.id, pwd) },
        )
    }
}

@Composable
private fun HeaderCompactActionChip(
    label: String,
    icon: ImageVector,
    bg: Color,
    fg: Color,
    borderColor: Color,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .height(44.dp)
            .defaultMinSize(minWidth = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 2.dp),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = bg,
            border = BorderStroke(0.75.dp, borderColor),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp),
                modifier = Modifier.padding(horizontal = 6.dp, vertical = 5.dp),
            ) {
                Icon(
                    imageVector = icon,
                    contentDescription = null,
                    tint = fg,
                    modifier = Modifier.size(13.dp),
                )
                Text(
                    text = label,
                    color = fg,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    softWrap = false,
                )
            }
        }
    }
}

// ============================================================================
// Compact Completed Task Card (~72dp Single-Row History Item)
// ============================================================================

@Composable
private fun CompletedDownloadTaskCard(
    task: DownloadTask,
    matchedLocalAlbum: LocalAlbum?,
    matchedAlbumCount: Int,
    matchedTrackCount: Int,
    onOpenAlbum: () -> Unit,
    onDeleteRecord: () -> Unit,
) {
    val completedStatusLabel = remember(task.id, task.message, matchedTrackCount) {
        resolveCompletedCompactStatusLabel(
            task = task,
            matchedTrackCount = matchedTrackCount,
        )
    }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.emerald.copy(alpha = 0.28f)),
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onOpenAlbum),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 10.dp, end = 4.dp, top = 12.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            AlbumThumbImage(
                pathOrUrl = task.coverUrl.ifBlank { matchedLocalAlbum?.coverPath.orEmpty() },
                sizeDp = 48.dp,
                cornerRadius = 6.dp,
                contentDescription = task.albumTitle,
            )

            Spacer(modifier = Modifier.width(10.dp))

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Text(
                    text = task.albumTitle,
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    val specMeta = buildList {
                        if (task.formatBadge.isNotBlank()) add(task.formatBadge)
                        if (matchedAlbumCount > 1) add("${matchedAlbumCount}CD")
                    }.joinToString(" · ")
                    if (specMeta.isNotEmpty()) {
                        Text(
                            text = specMeta,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            modifier = Modifier.weight(1f, fill = false),
                        )
                    }
                    Text(
                        text = completedStatusLabel,
                        color = DapColors.emerald,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            Spacer(modifier = Modifier.width(4.dp))

            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(role = Role.Button, onClick = onOpenAlbum),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(7.dp),
                    color = DapColors.goldMuted,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                    modifier = Modifier.size(34.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.LibraryMusic,
                            contentDescription = "打开专辑",
                            tint = DapColors.gold,
                            modifier = Modifier.size(17.dp),
                        )
                    }
                }
            }

            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(role = Role.Button, onClick = onDeleteRecord),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(7.dp),
                    color = DapColors.elevated,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    modifier = Modifier.size(34.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.DeleteOutline,
                            contentDescription = "删除下载记录",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(17.dp),
                        )
                    }
                }
            }
        }
    }
}

// ============================================================================
// Active / In-Progress Task Card (Clean Stage + Progress + Live Telemetry)
// ============================================================================

@Composable
private fun ActiveDownloadTaskCard(
    task: DownloadTask,
    onPause: () -> Unit,
    onResume: () -> Unit,
    onRetry: () -> Unit,
    onCancel: () -> Unit,
    onOpenPassword: () -> Unit,
    onSyncBaiduAndResume: () -> Unit,
) {
    val stageBadge = remember(task.stage, task.message) { resolveStageBadge(task.stage, task.message) }
    val cleanHint = remember(task.stage, task.message, task.errorDetail, task.unzipPassword) {
        resolveSanitizedTaskHint(task)
    }
    val pctInt = remember(task.stage, task.progress, task.downloadedBytes, task.totalBytes) {
        normalizeProgressPercent(task)
    }
    val progressFraction = (pctInt / 100f).coerceIn(0f, 1f)
    val partialCount = (task.selectedFsIds?.size ?: 0).coerceAtLeast(task.selectedTrackNames?.size ?: 0)
    val isPausable = isPausableStage(task.stage)

    val cardBorder = when (stageBadge.second) {
        BadgeTone.AMBER -> DapColors.amber.copy(alpha = 0.45f)
        BadgeTone.DANGER -> DapColors.danger.copy(alpha = 0.45f)
        BadgeTone.EMERALD -> DapColors.emerald.copy(alpha = 0.35f)
        else -> DapColors.border
    }

    val barColor = when (task.stage) {
        TaskStage.Failed -> DapColors.danger
        TaskStage.NeedPassword, TaskStage.NeedBaiduLogin -> DapColors.amber
        TaskStage.Extracting, TaskStage.Verifying, TaskStage.Importing, TaskStage.Cleaning -> DapColors.cyan
        else -> DapColors.gold
    }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, cardBorder),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Top Row: Cover + Album Info + Live Stage Badge
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(9.dp),
            ) {
                AlbumThumbImage(
                    pathOrUrl = task.coverUrl,
                    sizeDp = 46.dp,
                    cornerRadius = 6.dp,
                    contentDescription = task.albumTitle,
                )

                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Text(
                        text = task.albumTitle,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Text(
                            text = task.artist.ifBlank { "未知艺人" },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        val specSummary = buildList {
                            if (task.formatBadge.isNotBlank()) add(task.formatBadge)
                            if (partialCount > 0) add("分曲 ${partialCount}首")
                        }.joinToString(" · ")
                        if (specSummary.isNotEmpty()) {
                            Text(
                                text = specSummary,
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                    }
                }

                SpecBadgePill(
                    text = stageBadge.first,
                    tone = stageBadge.second,
                )
            }

            // Progress Bar
            LinearProgressIndicator(
                progress = { progressFraction },
                color = barColor,
                trackColor = DapColors.elevated,
                modifier = Modifier
                    .fillMaxWidth()
                    .height(5.dp)
                    .clip(RoundedCornerShape(3.dp)),
            )

            // Live Telemetry Row: Speed (`28.4 MB/s` tnum), Bytes, Percentage & ETA
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    val leftText = when {
                        task.stage == TaskStage.Downloading && task.speedBytesPerSec > 0L ->
                            formatTransferSpeed(task.speedBytesPerSec)
                        task.stage == TaskStage.NeedPassword ->
                            task.errorDetail ?: task.message.ifBlank { "压缩包加密，等待输入解压密码" }
                        task.stage == TaskStage.Failed ->
                            task.errorDetail ?: task.message.ifBlank { "任务异常中断，可点击重试" }
                        task.message.isNotBlank() ->
                            task.message
                        else -> stageBadge.first
                    }
                    val leftColor = when {
                        task.stage == TaskStage.Downloading && task.speedBytesPerSec > 0L -> DapColors.gold
                        task.stage == TaskStage.NeedPassword || task.stage == TaskStage.NeedBaiduLogin -> DapColors.amber
                        task.stage == TaskStage.Failed -> DapColors.danger
                        else -> DapColors.textSecondary
                    }

                    Text(
                        text = leftText,
                        color = leftColor,
                        fontSize = 11.sp,
                        fontFamily = if (task.stage == TaskStage.Downloading) FontFamily.Monospace else FontFamily.Default,
                        fontWeight = if (task.stage == TaskStage.Downloading) {
                            FontWeight.SemiBold
                        } else {
                            FontWeight.Normal
                        },
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )

                    Spacer(modifier = Modifier.width(8.dp))

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (task.totalBytes > 0L) {
                            Text(
                                text = "${formatBytesSize(task.downloadedBytes)} / ${formatBytesSize(task.totalBytes)}",
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                        Text(
                            text = "$pctInt%",
                            color = DapColors.textPrimary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                        if (task.stage == TaskStage.Downloading && task.etaSeconds != null) {
                            Text(
                                text = "ETA ${formatEtaLabel(task.etaSeconds)}",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                        }
                    }
                }

                // Clean disk-space / retry / password-sanitized hint banner (crisp for 750px)
                if (cleanHint != null) {
                    val (hintText, hintTone) = cleanHint
                    val hintColor = when (hintTone) {
                        BadgeTone.DANGER -> DapColors.danger
                        BadgeTone.AMBER -> DapColors.amber
                        BadgeTone.CYAN -> DapColors.cyan
                        BadgeTone.EMERALD -> DapColors.emerald
                        else -> DapColors.textSecondary
                    }
                    val hintBg = when (hintTone) {
                        BadgeTone.DANGER -> DapColors.dangerMuted
                        BadgeTone.AMBER -> DapColors.amberMuted
                        BadgeTone.CYAN -> DapColors.cyanMuted
                        BadgeTone.EMERALD -> DapColors.emeraldMuted
                        else -> DapColors.elevated
                    }
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = hintBg,
                        border = BorderStroke(0.75.dp, hintColor.copy(alpha = 0.35f)),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text(
                            text = hintText,
                            color = hintColor,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                        )
                    }
                }
            }

            // Contextual Action Buttons Row (>= 44dp touch targets)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.End,
            ) {
                if (task.stage == TaskStage.NeedPassword) {
                    TaskPrimaryChipButton(
                        label = "输入解压密码",
                        icon = Icons.Rounded.Key,
                        bg = DapColors.gold,
                        fg = DapColors.bg,
                        onClick = onOpenPassword,
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                }

                if (task.stage == TaskStage.NeedBaiduLogin) {
                    TaskPrimaryChipButton(
                        label = "同步网盘凭证",
                        icon = Icons.Rounded.Cloud,
                        bg = DapColors.gold,
                        fg = DapColors.bg,
                        onClick = onSyncBaiduAndResume,
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                }

                if (isPausable) {
                    TaskOutlineChipButton(
                        label = "暂停",
                        icon = Icons.Rounded.Pause,
                        tint = DapColors.textPrimary,
                        onClick = onPause,
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                }

                if (task.stage == TaskStage.Paused) {
                    TaskPrimaryChipButton(
                        label = "继续",
                        icon = Icons.Rounded.PlayArrow,
                        bg = DapColors.goldMuted,
                        fg = DapColors.gold,
                        borderColor = DapColors.gold.copy(alpha = 0.5f),
                        onClick = onResume,
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                }

                if (task.stage == TaskStage.Failed) {
                    TaskPrimaryChipButton(
                        label = "重试",
                        icon = Icons.Rounded.Replay,
                        bg = DapColors.goldMuted,
                        fg = DapColors.gold,
                        borderColor = DapColors.gold.copy(alpha = 0.5f),
                        onClick = onRetry,
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                }

                TaskOutlineChipButton(
                    label = "取消",
                    icon = Icons.Rounded.Close,
                    tint = DapColors.danger,
                    borderColor = DapColors.danger.copy(alpha = 0.35f),
                    onClick = onCancel,
                )
            }
        }
    }
}

@Composable
private fun TaskPrimaryChipButton(
    label: String,
    icon: ImageVector,
    bg: Color,
    fg: Color,
    borderColor: Color = bg,
    onClick: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(7.dp),
        color = bg,
        border = BorderStroke(0.75.dp, borderColor),
        modifier = Modifier
            .defaultMinSize(minWidth = 44.dp, minHeight = 44.dp)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(role = Role.Button, onClick = onClick),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            modifier = Modifier.padding(horizontal = 11.dp, vertical = 8.dp),
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = fg,
                modifier = Modifier.size(14.dp),
            )
            Text(
                text = label,
                color = fg,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
private fun TaskOutlineChipButton(
    label: String,
    icon: ImageVector,
    tint: Color,
    borderColor: Color = DapColors.border,
    onClick: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(7.dp),
        color = DapColors.elevated,
        border = BorderStroke(0.75.dp, borderColor),
        modifier = Modifier
            .defaultMinSize(minWidth = 44.dp, minHeight = 44.dp)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(role = Role.Button, onClick = onClick),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(14.dp),
            )
            Text(
                text = label,
                color = tint,
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
            )
        }
    }
}

// ============================================================================
// Accidental-Cancel Confirmation Dialog (>10 MB Downloaded or `NeedPassword`)
// ============================================================================

@Composable
private fun CancelDownloadConfirmDialog(
    task: DownloadTask,
    onDismiss: () -> Unit,
    onConfirmCancel: () -> Unit,
) {
    val downloadedLabel = formatBytesSize(
        if (task.downloadedBytes > 0L) task.downloadedBytes else task.totalBytes,
    )

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(300.dp, 620.dp)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(12.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.danger.copy(alpha = 0.48f)),
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .background(DapColors.dangerMuted),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Warning,
                            contentDescription = null,
                            tint = DapColors.danger,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "确认取消并删除已下载数据？",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = if (task.stage == TaskStage.NeedPassword) {
                                "原压缩包已完整保留，取消任务将直接清除本地压缩包"
                            } else {
                                "如需稍后断点续传，请点击「保留任务」并使用暂停功能"
                            },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                        )
                    }
                }

                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(DapColors.elevated)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = task.albumTitle,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = buildString {
                            append(task.artist.ifBlank { "未知艺人" })
                            if (task.downloadedBytes > 0L || task.totalBytes > 0L) {
                                append(" · 已落盘 ")
                                append(downloadedLabel)
                            }
                            if (task.stage == TaskStage.NeedPassword) {
                                append(" · 待输入解压密码")
                            }
                        },
                        color = DapColors.amber,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedButton(
                        onClick = onDismiss,
                        border = BorderStroke(0.75.dp, DapColors.border),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                    ) {
                        Text(
                            text = "保留任务",
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }

                    Button(
                        onClick = onConfirmCancel,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.danger,
                            contentColor = DapColors.textPrimary,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                    ) {
                        Text(
                            text = "确认取消",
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
}

// ============================================================================
// Manual Unzip Password Prompt Dialog (`NEED_PASSWORD`)
// ============================================================================

@Composable
private fun UnzipPasswordPromptDialog(
    task: DownloadTask,
    onDismiss: () -> Unit,
    onSubmit: (password: String) -> Unit,
) {
    var password by remember(task.id) { mutableStateOf(sanitizeArchivePassword(task.unzipPassword.orEmpty())) }
    var showPlaintext by remember { mutableStateOf(true) }
    var errorText by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(task.id) {
        password = sanitizeArchivePassword(task.unzipPassword.orEmpty())
        errorText = null
    }

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(300.dp, 620.dp)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(12.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.amber.copy(alpha = 0.45f)),
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .background(DapColors.amberMuted),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Key,
                            contentDescription = null,
                            tint = DapColors.amber,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "输入解压密码",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "原压缩包已完整保留，输入后继续无损解包",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                    IconButton(onClick = onDismiss, modifier = Modifier.size(44.dp)) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                // Target album box
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(DapColors.elevated)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = task.albumTitle,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${task.artist.ifBlank { "未知艺人" }} · ${task.formatBadge.ifBlank { "Hi-Res" }}",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    val detailMsg = task.errorDetail ?: task.message
                    if (detailMsg.isNotBlank()) {
                        Row(
                            verticalAlignment = Alignment.Top,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                            modifier = Modifier.padding(top = 4.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Warning,
                                contentDescription = null,
                                tint = DapColors.amber,
                                modifier = Modifier.size(13.dp),
                            )
                            Text(
                                text = detailMsg,
                                color = DapColors.amber,
                                fontSize = 11.sp,
                                lineHeight = 15.sp,
                            )
                        }
                    }
                }

                if (errorText != null) {
                    Text(
                        text = errorText.orEmpty(),
                        color = DapColors.danger,
                        fontSize = 12.sp,
                    )
                }

                OutlinedTextField(
                    value = password,
                    onValueChange = {
                        password = it
                        errorText = null
                    },
                    label = { Text("压缩包解压密码", fontSize = 12.sp) },
                    singleLine = true,
                    textStyle = TextStyle(
                        fontFamily = FontFamily.Monospace,
                        fontSize = 13.sp,
                        color = DapColors.textPrimary,
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    ),
                    visualTransformation = if (showPlaintext) {
                        VisualTransformation.None
                    } else {
                        PasswordVisualTransformation()
                    },
                    trailingIcon = {
                        IconButton(
                            onClick = { showPlaintext = !showPlaintext },
                            modifier = Modifier.size(44.dp),
                        ) {
                            Icon(
                                imageVector = if (showPlaintext) {
                                    Icons.Rounded.VisibilityOff
                                } else {
                                    Icons.Rounded.Visibility
                                },
                                contentDescription = if (showPlaintext) "隐藏密码" else "显示密码",
                                tint = DapColors.textSecondary,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(
                        onDone = {
                            val trimmed = sanitizeArchivePassword(password)
                            if (trimmed.isEmpty()) {
                                errorText = "请输入解压密码"
                            } else {
                                onSubmit(trimmed)
                            }
                        },
                    ),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = DapColors.gold,
                        unfocusedBorderColor = DapColors.border,
                        focusedLabelColor = DapColors.gold,
                        unfocusedLabelColor = DapColors.textSecondary,
                        cursorColor = DapColors.gold,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedButton(
                        onClick = onDismiss,
                        border = BorderStroke(0.75.dp, DapColors.border),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                        modifier = Modifier
                            .weight(0.4f)
                            .heightIn(min = 44.dp),
                    ) {
                        Text(
                            text = "稍后处理",
                            color = DapColors.textSecondary,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Button(
                        onClick = {
                            val trimmed = sanitizeArchivePassword(password)
                            if (trimmed.isEmpty()) {
                                errorText = "请输入解压密码"
                            } else {
                                onSubmit(trimmed)
                            }
                        },
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.bg,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                        modifier = Modifier
                            .weight(0.6f)
                            .heightIn(min = 44.dp),
                    ) {
                        Text(
                            text = "提交并继续解压",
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
}

// ============================================================================
// Empty State & Pure Pipeline Helpers
// ============================================================================

@Composable
private fun DownloadsEmptyState(
    filter: DownloadsFilter,
    onBrowseCatalog: () -> Unit,
    onShowAll: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(20.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Icon(
                imageVector = if (filter == DownloadsFilter.COMPLETED) {
                    Icons.Rounded.CheckCircle
                } else {
                    Icons.Rounded.CloudDownload
                },
                contentDescription = null,
                tint = DapColors.textMuted,
                modifier = Modifier.size(34.dp),
            )
            Text(
                text = when (filter) {
                    DownloadsFilter.ALL -> "暂无下载任务"
                    DownloadsFilter.ACTIVE -> "当前没有进行中的下载"
                    DownloadsFilter.ATTENTION -> "当前没有待处理异常任务"
                    DownloadsFilter.COMPLETED -> "暂无已完成的下载记录"
                },
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "从在线曲库选择的专辑将在此处下载并自动入库",
                color = DapColors.textMuted,
                fontSize = 12.sp,
                lineHeight = 16.sp,
                textAlign = TextAlign.Center,
            )
            if (filter == DownloadsFilter.ALL) {
                Button(
                    onClick = onBrowseCatalog,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.bg,
                    ),
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text(
                        text = "前往${DapTab.CATALOG.label}发现专辑",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            } else {
                OutlinedButton(
                    onClick = onShowAll,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text(text = "查看全部任务", color = DapColors.gold, fontSize = 12.sp)
                }
            }
        }
    }
}

private fun requiresCancelConfirmation(task: DownloadTask): Boolean =
    task.stage != TaskStage.Completed &&
        (task.downloadedBytes > CANCEL_CONFIRM_BYTES_THRESHOLD || task.stage == TaskStage.NeedPassword)

private fun isPausableStage(stage: TaskStage): Boolean =
    stage == TaskStage.Queued ||
        stage == TaskStage.Parsing ||
        stage == TaskStage.Transferring ||
        stage == TaskStage.FetchingLink ||
        stage == TaskStage.Downloading

private fun isAttentionStage(stage: TaskStage): Boolean =
    stage == TaskStage.NeedPassword ||
        stage == TaskStage.NeedBaiduLogin ||
        stage == TaskStage.Failed

private fun sanitizeArchivePassword(raw: String): String {
    var cleaned = raw.trim()
    if (cleaned.isEmpty()) return ""
    cleaned = cleaned.replace(PASSWORD_PREFIX_RE, "").trim()
    cleaned = cleaned.trim('"', '\'', '`', '“', '”', '‘', '’').trim()
    return cleaned
}

private fun resolveStageBadge(stage: TaskStage, message: String = ""): Pair<String, BadgeTone> {
    val msg = message.trim()
    if (msg.isNotEmpty()) {
        when {
            msg.contains("空间检查") || msg.contains("剩余空间检查") ->
                return "空间检查" to BadgeTone.CYAN
            msg.contains("网盘临时清理") || msg.contains("清理网盘") || msg.contains("cloud_temp", ignoreCase = true) ->
                return "网盘临时清理中" to BadgeTone.CYAN
            msg.contains("刷新直链") || msg.contains("续期直链") ->
                return "刷新直链" to BadgeTone.GOLD
            msg.contains("清理外层") || msg.contains("嵌套解压") ->
                return "嵌套解压清理" to BadgeTone.CYAN
            msg.contains("清理残留") || msg.contains(".part") ->
                return "清理残留中" to BadgeTone.CYAN
        }
    }
    return when (stage) {
        TaskStage.Queued -> "排队中" to BadgeTone.NEUTRAL
        TaskStage.Parsing -> "解析中" to BadgeTone.GOLD
        TaskStage.Transferring -> "转存中" to BadgeTone.GOLD
        TaskStage.FetchingLink -> "取直链" to BadgeTone.GOLD
        TaskStage.Downloading -> "8 线程下载" to BadgeTone.GOLD
        TaskStage.Verifying -> "校验中" to BadgeTone.CYAN
        TaskStage.Extracting -> "无损解压" to BadgeTone.CYAN
        TaskStage.Importing, TaskStage.Cleaning -> "整理入库" to BadgeTone.CYAN
        TaskStage.Completed -> "已完成" to BadgeTone.EMERALD
        TaskStage.Paused -> "已暂停" to BadgeTone.NEUTRAL
        TaskStage.NeedPassword -> "需解压密码" to BadgeTone.AMBER
        TaskStage.NeedBaiduLogin -> "需网盘凭证" to BadgeTone.AMBER
        TaskStage.Failed -> "失败" to BadgeTone.DANGER
    }
}

private fun resolveSanitizedTaskHint(task: DownloadTask): Pair<String, BadgeTone>? {
    val combined = listOfNotNull(task.errorDetail, task.message).joinToString(" ").trim()
    return when (task.stage) {
        TaskStage.NeedPassword -> {
            val cleanedPw = sanitizeArchivePassword(task.unzipPassword.orEmpty())
            val text = if (cleanedPw.isNotEmpty()) {
                "已净化密码前缀并自动试探常见密码；当前候选: $cleanedPw，仍需手动确认"
            } else {
                "已自动试探常见站内密码未命中；压缩包已完整保留，请输入解压密码"
            }
            text to BadgeTone.AMBER
        }
        TaskStage.Failed -> when {
            LOW_SPACE_ERROR_RE.containsMatchIn(combined) ->
                "存储空间不足：请释放 TF 卡或内置存储空间（解压需预留约 1.15x）后点击重试" to BadgeTone.DANGER
            RETRYABLE_LINK_ERROR_RE.containsMatchIn(combined) ->
                "直链已过期或网络中断：点击重试将自动刷新直链并校验断点续传" to BadgeTone.AMBER
            else -> null
        }
        TaskStage.Verifying, TaskStage.Extracting, TaskStage.Cleaning, TaskStage.Importing -> when {
            combined.contains("空间检查") || combined.contains("剩余空间") ->
                "解压前正在校验可用空间 (预留 1.15x 安全余量)" to BadgeTone.CYAN
            combined.contains("网盘临时清理") || combined.contains("清理网盘") ->
                "正在自动清理百度网盘临时转存目录，释放云端配额" to BadgeTone.CYAN
            combined.contains("清理外层") || combined.contains("嵌套") ->
                "检测到嵌套压缩包，内层解压后立即删除外层包以减半磁盘峰值" to BadgeTone.CYAN
            else -> null
        }
        else -> null
    }
}

private fun normalizeProgressPercent(task: DownloadTask): Int {
    if (task.stage == TaskStage.Completed) return 100
    val raw = task.progress
    if (raw.isFinite() && raw > 0.0) {
        return raw.toInt().coerceIn(0, 100)
    }
    if (task.totalBytes > 0L && task.downloadedBytes > 0L) {
        return ((task.downloadedBytes.toDouble() / task.totalBytes.toDouble()) * 100.0)
            .toInt()
            .coerceIn(0, 100)
    }
    return 0
}

private fun resolveCompletedCompactStatusLabel(
    task: DownloadTask,
    matchedTrackCount: Int,
): String {
    val parsedFromMessage = COMPLETED_TRACK_COUNT_RE
        .find(task.message)
        ?.groupValues
        ?.getOrNull(1)
        ?.toIntOrNull()
    val effectiveCount = parsedFromMessage
        ?: matchedTrackCount.takeIf { it > 0 }
        ?: task.selectedTrackNames?.size?.takeIf { it > 0 }
        ?: task.selectedFsIds?.size?.takeIf { it > 0 }
    return if (effectiveCount != null && effectiveCount > 0) {
        "已入库 · ${effectiveCount}首"
    } else {
        "已入库"
    }
}

private fun isInternalStoragePath(rawPath: String?): Boolean {
    val cleaned = rawPath.orEmpty().trim().replace('\\', '/').trimEnd('/').lowercase(Locale.US)
    return cleaned == "/storage/emulated/0" ||
        cleaned.startsWith("/storage/emulated/0/") ||
        cleaned == "/sdcard" ||
        cleaned.startsWith("/sdcard/") ||
        cleaned == "/mnt/sdcard" ||
        cleaned.startsWith("/mnt/sdcard/") ||
        cleaned == "/storage/self/primary" ||
        cleaned.startsWith("/storage/self/primary/")
}

private fun isRemovableSdPath(rawPath: String?): Boolean {
    val cleaned = rawPath.orEmpty().trim().replace('\\', '/').trimEnd('/')
    if (cleaned.isEmpty() || isInternalStoragePath(cleaned)) return false
    val lower = cleaned.lowercase(Locale.US)
    return lower.startsWith("/storage/") || lower.startsWith("/mnt/media_rw/")
}

private fun formatCompactStorageSummaryText(rawPath: String?): String {
    val cleaned = rawPath.orEmpty().trim().replace('\\', '/').trimEnd('/')
    if (cleaned.isEmpty()) {
        return "内置 /Music"
    }
    if (isRemovableSdPath(cleaned)) {
        val parts = cleaned.trimStart('/').split('/')
        val rel = if (parts.size >= 3) {
            "/" + parts.drop(2).joinToString("/")
        } else {
            "/Music"
        }
        return "TF卡 $rel"
    }
    val canonical = canonicalizeStorageCasePreserving(cleaned)
    val rel = when {
        canonical.stripPrefixIgnoreCaseSafe("/storage/emulated/0/") != null ->
            "/" + canonical.stripPrefixIgnoreCaseSafe("/storage/emulated/0/")!!
        canonical.equals("/storage/emulated/0", ignoreCase = true) ->
            "/"
        else -> canonical
    }
    return "内置 $rel"
}

private fun canonicalizeStorageCasePreserving(path: String?): String {
    val raw = path.orEmpty().trim().replace('\\', '/').trimEnd('/')
    if (raw.isEmpty()) return ""
    return when {
        raw.equals("/sdcard", ignoreCase = true) -> "/storage/emulated/0"
        raw.stripPrefixIgnoreCaseSafe("/sdcard/") != null ->
            "/storage/emulated/0/" + raw.stripPrefixIgnoreCaseSafe("/sdcard/")!!
        raw.equals("/mnt/sdcard", ignoreCase = true) -> "/storage/emulated/0"
        raw.stripPrefixIgnoreCaseSafe("/mnt/sdcard/") != null ->
            "/storage/emulated/0/" + raw.stripPrefixIgnoreCaseSafe("/mnt/sdcard/")!!
        raw.equals("/storage/self/primary", ignoreCase = true) -> "/storage/emulated/0"
        raw.stripPrefixIgnoreCaseSafe("/storage/self/primary/") != null ->
            "/storage/emulated/0/" + raw.stripPrefixIgnoreCaseSafe("/storage/self/primary/")!!
        else -> raw
    }
}

private fun normalizeDirPath(path: String?): String =
    canonicalizeStorageCasePreserving(path).lowercase(Locale.US)

private fun stripAlbumTitleForMatch(rawTitle: String?, artistHint: String? = null): String {
    var cur = rawTitle.orEmpty().trim()
    if (cur.isEmpty()) return ""
    cur = cur.replace(LEADING_BRACKET_TAG_RE, "").trim()

    val artist = artistHint.orEmpty().trim()
    if (artist.isNotEmpty()) {
        val afterArtist = cur.stripPrefixIgnoreCaseSafe(artist)?.trimStart()
        if (afterArtist != null &&
            (afterArtist.startsWith("-") || afterArtist.startsWith("—") || afterArtist.startsWith("–"))
        ) {
            cur = afterArtist.drop(1).trim()
        }
    }

    var prev: String
    do {
        prev = cur
        cur = cur.replace(TRAILING_SPEC_OR_DISC_TAG_RE, "").trim()
        cur = cur.replace(TRAILING_DATE_RE, "").trim()
    } while (cur != prev && cur.isNotEmpty())

    return cur
        .lowercase(Locale.US)
        .replace(TITLE_PUNCT_NORMALIZE_RE, " ")
        .trim()
}

private fun matchAllLocalAlbumsForTask(
    task: DownloadTask,
    localAlbums: List<LocalAlbum>,
): List<LocalAlbum> {
    if (localAlbums.isEmpty()) return emptyList()

    // 1. Explicit imported album IDs recorded by the download pipeline (single or multi-disc)
    if (task.importedAlbumIds.isNotEmpty()) {
        val byId = localAlbums.associateBy { it.id }
        val matchedById = task.importedAlbumIds.mapNotNull { byId[it] }.distinctBy { it.id }
        if (matchedById.isNotEmpty()) return matchedById
    }

    // 2. Exact outputDir match or multi-disc subfolder match (`$outDir/CD1`, `$outDir/CD2`, etc.)
    //    with `/sdcard` <-> `/storage/emulated/0` alias canonicalization
    val outDir = normalizeDirPath(task.outputDir)
    if (outDir.isNotEmpty()) {
        val exactMatches = localAlbums.filter { normalizeDirPath(it.folderPath) == outDir }
        val subDirMatches = localAlbums
            .filter { normalizeDirPath(it.folderPath).startsWith("$outDir/") }
            .sortedBy { normalizeDirPath(it.folderPath) }
        val dirCombined = (exactMatches + subDirMatches).distinctBy { it.id }
        if (dirCombined.isNotEmpty()) return dirCombined
    }

    // 3. Exact case-insensitive title + artist match
    val rawTitle = task.albumTitle.trim().lowercase(Locale.US)
    val rawArtist = task.artist.trim().lowercase(Locale.US)
    if (rawTitle.isNotEmpty()) {
        val exactTitle = localAlbums.filter { la ->
            la.title.trim().lowercase(Locale.US) == rawTitle &&
                (rawArtist.isEmpty() || la.artist.trim().lowercase(Locale.US) == rawArtist)
        }
        if (exactTitle.isNotEmpty()) return exactTitle
    }

    // 4. Stripped title matching (handles `[FLAC 24-48]`, `(CD1)` / `(Disc 2)`, `Artist - Album` prefixes)
    val strippedTaskTitle = stripAlbumTitleForMatch(task.albumTitle, task.artist)
    if (strippedTaskTitle.isEmpty()) return emptyList()
    val strippedArtist = stripAlbumTitleForMatch(task.artist)

    val withArtistMatches = if (strippedArtist.isNotEmpty()) {
        localAlbums.filter { la ->
            val laTitle = stripAlbumTitleForMatch(la.title, la.artist)
            val laArtist = stripAlbumTitleForMatch(la.artist)
            laTitle == strippedTaskTitle &&
                (laArtist.isEmpty() || laArtist == strippedArtist || laArtist.contains(strippedArtist) || strippedArtist.contains(laArtist))
        }
    } else {
        emptyList()
    }
    if (withArtistMatches.isNotEmpty()) return withArtistMatches

    return localAlbums.filter { la ->
        stripAlbumTitleForMatch(la.title, la.artist) == strippedTaskTitle
    }
}
