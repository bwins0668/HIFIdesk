package net.cnhifi.hiresdap.ui.library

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
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.IndeterminateCheckBox
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.DedupCleanupResult
import net.cnhifi.hiresdap.state.DedupUiState
import net.cnhifi.hiresdap.state.FullLibraryDedupReport
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.roundToInt

private const val DEDUP_TAB_TRACKS = "tracks"
private const val DEDUP_TAB_ALBUMS = "albums"

private val DEDUP_MIN_TOUCH = 44.dp
private val DEDUP_CARD_SHAPE = RoundedCornerShape(10.dp)
private val DEDUP_CHIP_SHAPE = RoundedCornerShape(8.dp)

private val DedupTabularStyle = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE)

private val DEDUP_FILTERS: List<Pair<String, String>> = listOf(
    "all" to "全部",
    "upgrade" to "升格洗版",
    "exact" to "精确指纹",
    "live" to "Live 剔除",
    "similar" to "相似",
)

/** Flattened, mode-agnostic view of one track or album edition inside a duplicate group. */
private data class DedupRowMember(
    val id: String,
    val title: String,
    val artist: String,
    val path: String,
    val sizeBytes: Long,
    val specLabel: String,
    val isLive: Boolean,
    val isNativeMaster: Boolean,
    val sharedBacking: Boolean,
    val recommendedKeep: Boolean,
    val trackCount: Int,
)

private data class DedupRowGroup(
    val groupKey: String,
    val normalizedTitle: String,
    val normalizedArtist: String,
    val matchKind: String,
    val similarity: Double,
    val recoverableBytes: Long,
    val members: List<DedupRowMember>,
)

private data class DedupSelectionStats(
    val selectedCount: Int,
    val selectedBytes: Long,
    val manuallyKeptCount: Int,
)

private fun buildDedupRowGroups(report: FullLibraryDedupReport?, albumMode: Boolean): List<DedupRowGroup> {
    if (report == null) return emptyList()
    return if (albumMode) {
        report.albumGroups.map { g ->
            DedupRowGroup(
                groupKey = g.groupKey,
                normalizedTitle = g.normalizedTitle,
                normalizedArtist = g.normalizedArtist,
                matchKind = g.matchKind,
                similarity = g.similarity.toDouble(),
                recoverableBytes = g.recoverableBytes.toLong(),
                members = g.editions.map { m ->
                    DedupRowMember(
                        id = m.album.id,
                        title = m.album.title,
                        artist = m.album.artist,
                        path = m.album.folderPath,
                        sizeBytes = m.sizeBytes.toLong(),
                        specLabel = m.specLabel,
                        isLive = m.isLive,
                        isNativeMaster = m.isNativeMaster,
                        sharedBacking = false,
                        recommendedKeep = m.recommendedKeep,
                        trackCount = m.trackCount,
                    )
                },
            )
        }
    } else {
        report.trackGroups.map { g ->
            DedupRowGroup(
                groupKey = g.groupKey,
                normalizedTitle = g.normalizedTitle,
                normalizedArtist = g.normalizedArtist,
                matchKind = g.matchKind,
                similarity = g.similarity.toDouble(),
                recoverableBytes = g.recoverableBytes.toLong(),
                members = g.members.map { m ->
                    DedupRowMember(
                        id = m.track.id,
                        title = m.track.title,
                        artist = m.track.artist,
                        path = m.track.cuePath?.takeIf { it.isNotBlank() } ?: m.track.filePath,
                        sizeBytes = m.sizeBytes.toLong(),
                        specLabel = m.specLabel,
                        isLive = m.isLive,
                        isNativeMaster = m.isNativeMaster,
                        sharedBacking = m.sharedBacking,
                        recommendedKeep = m.recommendedKeep,
                        trackCount = 0,
                    )
                },
            )
        }
    }
}

private fun DedupRowGroup.effectiveKeeperId(keeperByGroupKey: Map<String, String>): String? {
    val override = keeperByGroupKey[groupKey]
    if (override != null && members.any { it.id == override }) return override
    return members.firstOrNull { it.recommendedKeep }?.id
}

private fun DedupRowGroup.matchesFilter(kind: String): Boolean = when (kind) {
    "upgrade" -> matchKind == "upgrade"
    "exact" -> matchKind == "exact"
    "similar" -> matchKind == "similar"
    "live" -> matchKind == "live_variant" || matchKind == "standalone_live" || members.any { it.isLive }
    else -> true
}

private fun DedupRowGroup.matchesQuery(q: String): Boolean {
    if (q.isEmpty()) return true
    if (normalizedTitle.lowercase(Locale.ROOT).contains(q)) return true
    if (normalizedArtist.lowercase(Locale.ROOT).contains(q)) return true
    return members.any { m ->
        m.title.lowercase(Locale.ROOT).contains(q) ||
            m.artist.lowercase(Locale.ROOT).contains(q) ||
            m.path.lowercase(Locale.ROOT).contains(q)
    }
}

private fun normalizedPercent(value: Double): Int {
    val pct = if (value <= 1.0) value * 100.0 else value
    return pct.coerceIn(0.0, 100.0).roundToInt()
}

private fun matchBadge(group: DedupRowGroup): Pair<String, BadgeTone> = when (group.matchKind) {
    "exact" -> "精确 100%" to BadgeTone.CYAN
    "upgrade" -> "高码洗版" to BadgeTone.GOLD
    "similar" -> "相似 ${normalizedPercent(group.similarity)}%" to BadgeTone.AMBER
    "live_variant" -> "Live 剔除" to BadgeTone.DANGER
    "standalone_live" -> "独立 Live" to BadgeTone.DANGER
    else -> group.matchKind.ifBlank { "重复" } to BadgeTone.NEUTRAL
}

/**
 * Full-library song dedup + smart album edition matching sheet.
 *
 * - Every non-keeper candidate is pre-checked (default select-all); only rows the user unchecks
 *   are preserved ("我自己保留"). Keeper = user override or engine-recommended native/highest master.
 * - Opaque flat graphite surfaces, zero blur, zero emojis, all touch targets >= 44.dp.
 */
@Composable
fun LibraryDedupSheet(viewModel: AppViewModel) {
    val isOpen by remember(viewModel) {
        viewModel.dedupState.map { it.open }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    if (!isOpen) return

    val state by viewModel.dedupState.collectAsStateWithLifecycle()
    if (!state.open) return

    LibraryDedupSheetContent(state = state, viewModel = viewModel)
}

private data class KeyedDedupGroup(
    val stableKey: String,
    val group: DedupRowGroup,
)

private fun buildKeyedDedupGroups(
    groups: List<DedupRowGroup>,
    albumMode: Boolean,
): List<KeyedDedupGroup> {
    if (groups.isEmpty()) return emptyList()
    val prefix = if (albumMode) "a:" else "t:"
    val seen = HashMap<String, Int>(groups.size * 2)
    return groups.mapIndexed { idx, g ->
        val rawKey = g.groupKey.ifBlank { "blank_$idx" }
        val count = seen[rawKey] ?: 0
        seen[rawKey] = count + 1
        val stable = if (count == 0) "$prefix$rawKey" else "$prefix$rawKey#$count"
        KeyedDedupGroup(stableKey = stable, group = g)
    }
}

@Composable
private fun LibraryDedupSheetContent(
    state: DedupUiState,
    viewModel: AppViewModel,
) {
    val albumMode = state.modeTab == DEDUP_TAB_ALBUMS
    val report = state.report
    var showConfirm by rememberSaveable { mutableStateOf(false) }

    val groups = remember(report, albumMode) { buildDedupRowGroups(report, albumMode) }
    val filtered = remember(groups, state.filterKind, state.searchQuery) {
        val q = state.searchQuery.trim().lowercase(Locale.ROOT)
        groups.filter { it.matchesFilter(state.filterKind) && it.matchesQuery(q) }
    }
    val keyedFiltered = remember(filtered, albumMode) {
        buildKeyedDedupGroups(filtered, albumMode)
    }
    val stats = remember(groups, state.keeperByGroupKey, state.selectedDeleteIds) {
        var count = 0
        var bytes = 0L
        var kept = 0
        groups.forEach { g ->
            val keeperId = g.effectiveKeeperId(state.keeperByGroupKey)
            g.members.forEach { m ->
                if (m.id != keeperId) {
                    if (m.id in state.selectedDeleteIds) {
                        count += 1
                        bytes += m.sizeBytes
                    } else {
                        kept += 1
                    }
                }
            }
        }
        DedupSelectionStats(count, bytes, kept)
    }

    val trackGroupCount = report?.trackGroups?.size ?: 0
    val albumGroupCount = report?.albumGroups?.size ?: 0
    val recoverable = when {
        report == null -> 0L
        albumMode -> report.albumRecoverableBytes.toLong()
        else -> report.trackRecoverableBytes.toLong()
    }

    Dialog(
        onDismissRequest = {
            if (showConfirm) showConfirm = false else viewModel.closeLibraryDedupSheet()
        },
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxSize()
                .background(DapColors.bg)
                .statusBarsPadding()
                .navigationBarsPadding()
                .imePadding(),
            color = DapColors.bg,
            shadowElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxSize()) {
                DedupHeader(
                    trackGroups = trackGroupCount,
                    albumGroups = albumGroupCount,
                    recoverableBytes = recoverable,
                    loading = state.loading,
                    cleaning = state.cleaning,
                    onRescan = viewModel::scanLibraryDedup,
                    onClose = viewModel::closeLibraryDedupSheet,
                )
                if (state.loading) {
                    DedupLoadingBar(state = state, onCancel = viewModel::cancelLibraryDedupScan)
                }
                HorizontalDivider(color = DapColors.border, thickness = 1.dp)

                val listState = rememberLazyListState()
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    item(key = "dedup-tabs", contentType = "dedupControls") {
                        DedupModeTabs(
                            albumMode = albumMode,
                            trackGroups = trackGroupCount,
                            albumGroups = albumGroupCount,
                            onSelect = viewModel::setDedupModeTab,
                        )
                    }
                    item(key = "dedup-strategy", contentType = "dedupControls") {
                        DedupStrategyChips(
                            state = state,
                            onPreferOriginal = viewModel::setDedupPreferOriginalDropLive,
                            onIncludeSimilar = viewModel::setDedupIncludeSimilar,
                            onIncludeStandaloneLive = viewModel::setDedupIncludeStandaloneLive,
                        )
                    }
                    item(key = "dedup-filters", contentType = "dedupControls") {
                        DedupFilterRow(
                            filterKind = state.filterKind,
                            query = state.searchQuery,
                            onFilter = viewModel::setDedupFilterKind,
                            onQuery = viewModel::setDedupSearchQuery,
                        )
                    }
                    item(key = "dedup-selection", contentType = "dedupControls") {
                        DedupSelectionBar(
                            stats = stats,
                            enabled = !state.loading && !state.cleaning && groups.isNotEmpty(),
                            onSelectAll = { viewModel.selectAllDedupCandidates(albumMode) },
                            onClearAll = { viewModel.clearAllDedupCandidates(albumMode) },
                        )
                    }
                    val error = state.error
                    if (!error.isNullOrBlank()) {
                        item(key = "dedup-error", contentType = "dedupNotice") {
                            DedupErrorCard(message = error)
                        }
                    }
                    val result = state.lastCleanupResult
                    if (result != null) {
                        item(key = "dedup-result", contentType = "dedupNotice") {
                            DedupCleanupResultCard(result = result)
                        }
                    }
                    if (filtered.isEmpty()) {
                        item(key = "dedup-empty", contentType = "dedupEmpty") {
                            DedupEmptyState(
                                albumMode = albumMode,
                                hasReport = report != null,
                                loading = state.loading,
                                filtered = groups.isNotEmpty(),
                                onScan = viewModel::scanLibraryDedup,
                            )
                        }
                    } else {
                        items(
                            items = keyedFiltered,
                            key = { it.stableKey },
                            contentType = { "dedupGroup" },
                        ) { entry ->
                            val group = entry.group
                            DedupGroupCard(
                                group = group,
                                albumMode = albumMode,
                                keeperId = group.effectiveKeeperId(state.keeperByGroupKey),
                                selectedDeleteIds = state.selectedDeleteIds,
                                interactive = !state.cleaning,
                                onToggleMember = viewModel::toggleDedupCandidateChecked,
                                onGroupChecked = { checked ->
                                    viewModel.setDedupGroupChecked(group.groupKey, albumMode, checked)
                                },
                                onSwitchKeeper = { memberId ->
                                    viewModel.switchDedupGroupKeeper(group.groupKey, albumMode, memberId)
                                },
                            )
                        }
                    }
                }

                HorizontalDivider(color = DapColors.border, thickness = 1.dp)
                if (showConfirm && !state.cleaning) {
                    DedupConfirmCard(
                        stats = stats,
                        onCancel = { showConfirm = false },
                        onConfirm = {
                            showConfirm = false
                            viewModel.executeDedupCleanup()
                        },
                    )
                } else {
                    DedupFooter(
                        deleteFiles = state.deleteFiles,
                        cleaning = state.cleaning,
                        selectedCount = stats.selectedCount,
                        enabled = stats.selectedCount > 0 && !state.loading && !state.cleaning,
                        onToggleDeleteFiles = { viewModel.setDedupDeleteFiles(!state.deleteFiles) },
                        onClean = { showConfirm = true },
                    )
                }
            }
        }
    }
}

@Composable
private fun DedupHeader(
    trackGroups: Int,
    albumGroups: Int,
    recoverableBytes: Long,
    loading: Boolean,
    cleaning: Boolean,
    onRescan: () -> Unit,
    onClose: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface)
            .padding(start = 12.dp, end = 4.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = "曲库去重与专辑智能匹配",
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = "歌曲 $trackGroups 组 · 专辑 $albumGroups 组 · 可释放 ${formatBytesSize(recoverableBytes)}",
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                style = DedupTabularStyle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        DedupIconButton(
            icon = Icons.Rounded.Refresh,
            contentDescription = "重新扫描",
            tint = DapColors.gold,
            enabled = !loading && !cleaning,
            onClick = onRescan,
        )
        DedupIconButton(
            icon = Icons.Rounded.Close,
            contentDescription = "关闭",
            tint = DapColors.textSecondary,
            enabled = true,
            onClick = onClose,
        )
    }
}

@Composable
private fun DedupIconButton(
    icon: ImageVector,
    contentDescription: String,
    tint: Color,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(DEDUP_MIN_TOUCH)
            .clip(RoundedCornerShape(22.dp))
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = if (enabled) tint else DapColors.textMuted,
            modifier = Modifier.size(22.dp),
        )
    }
}

@Composable
private fun DedupLoadingBar(state: DedupUiState, onCancel: () -> Unit) {
    val p = state.progress
    val fraction: Float = when {
        p.total > 0 -> (p.done.toFloat() / p.total.toFloat()).coerceIn(0f, 1f)
        p.progress > 1.0 -> (p.progress / 100.0).toFloat().coerceIn(0f, 1f)
        else -> p.progress.toFloat().coerceIn(0f, 1f)
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface)
            .padding(start = 12.dp, end = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            LinearProgressIndicator(
                progress = { fraction },
                modifier = Modifier
                    .fillMaxWidth()
                    .height(3.dp)
                    .clip(RoundedCornerShape(2.dp)),
                color = DapColors.gold,
                trackColor = DapColors.elevated,
            )
            Spacer(Modifier.height(4.dp))
            val counter = if (p.total > 0) "  ${p.done}/${p.total}" else ""
            Text(
                text = p.message.ifBlank { "正在扫描曲库指纹与专辑版本" } + counter,
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                style = DedupTabularStyle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Spacer(Modifier.width(6.dp))
        DedupPillButton(
            text = "取消",
            tone = BadgeTone.NEUTRAL,
            enabled = true,
            onClick = onCancel,
        )
    }
}

@Composable
private fun DedupModeTabs(
    albumMode: Boolean,
    trackGroups: Int,
    albumGroups: Int,
    onSelect: (String) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(DEDUP_CHIP_SHAPE)
            .background(DapColors.surface)
            .border(1.dp, DapColors.border, DEDUP_CHIP_SHAPE),
    ) {
        DedupTabCell(
            text = "歌曲去重 ($trackGroups)",
            selected = !albumMode,
            modifier = Modifier.weight(1f),
            onClick = { onSelect(DEDUP_TAB_TRACKS) },
        )
        DedupTabCell(
            text = "专辑智能匹配 ($albumGroups)",
            selected = albumMode,
            modifier = Modifier.weight(1f),
            onClick = { onSelect(DEDUP_TAB_ALBUMS) },
        )
    }
}

@Composable
private fun DedupTabCell(
    text: String,
    selected: Boolean,
    modifier: Modifier,
    onClick: () -> Unit,
) {
    Box(
        modifier = modifier
            .heightIn(min = DEDUP_MIN_TOUCH)
            .background(if (selected) DapColors.goldMuted else Color.Transparent)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = text,
            color = if (selected) DapColors.gold else DapColors.textSecondary,
            fontSize = 13.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
            style = DedupTabularStyle,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun DedupStrategyChips(
    state: DedupUiState,
    onPreferOriginal: (Boolean) -> Unit,
    onIncludeSimilar: (Boolean) -> Unit,
    onIncludeStandaloneLive: (Boolean) -> Unit,
) {
    val enabled = !state.cleaning
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        DedupToggleChip(
            text = "优先原生 · 去 Live",
            checked = state.preferOriginalDropLive,
            enabled = enabled,
            onClick = { onPreferOriginal(!state.preferOriginalDropLive) },
        )
        DedupToggleChip(
            text = "智能相似匹配",
            checked = state.includeSimilar,
            enabled = enabled,
            onClick = { onIncludeSimilar(!state.includeSimilar) },
        )
        DedupToggleChip(
            text = "含独立 Live",
            checked = state.includeStandaloneLive,
            enabled = enabled,
            onClick = { onIncludeStandaloneLive(!state.includeStandaloneLive) },
        )
    }
}

@Composable
private fun DedupToggleChip(
    text: String,
    checked: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier
            .heightIn(min = DEDUP_MIN_TOUCH)
            .clip(DEDUP_CHIP_SHAPE)
            .background(if (checked) DapColors.goldMuted else DapColors.surface)
            .border(1.dp, if (checked) DapColors.gold.copy(alpha = 0.5f) else DapColors.border, DEDUP_CHIP_SHAPE)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            imageVector = if (checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
            contentDescription = null,
            tint = if (checked) DapColors.gold else DapColors.textMuted,
            modifier = Modifier.size(16.dp),
        )
        Spacer(Modifier.width(6.dp))
        Text(
            text = text,
            color = if (checked) DapColors.gold else DapColors.textSecondary,
            fontSize = 12.sp,
            maxLines = 1,
        )
    }
}

@Composable
private fun DedupFilterRow(
    filterKind: String,
    query: String,
    onFilter: (String) -> Unit,
    onQuery: (String) -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            DEDUP_FILTERS.forEach { (kind, label) ->
                val selected = filterKind == kind
                Box(
                    modifier = Modifier
                        .heightIn(min = DEDUP_MIN_TOUCH)
                        .widthIn(min = DEDUP_MIN_TOUCH)
                        .clip(DEDUP_CHIP_SHAPE)
                        .background(if (selected) DapColors.elevated else Color.Transparent)
                        .border(1.dp, if (selected) DapColors.gold.copy(alpha = 0.5f) else DapColors.border, DEDUP_CHIP_SHAPE)
                        .clickable { onFilter(kind) }
                        .padding(horizontal = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = label,
                        color = if (selected) DapColors.gold else DapColors.textSecondary,
                        fontSize = 12.sp,
                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                        maxLines = 1,
                    )
                }
            }
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = DEDUP_MIN_TOUCH)
                .clip(DEDUP_CHIP_SHAPE)
                .background(DapColors.surface)
                .border(1.dp, DapColors.border, DEDUP_CHIP_SHAPE)
                .padding(start = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                imageVector = Icons.Rounded.Search,
                contentDescription = null,
                tint = DapColors.textMuted,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(8.dp))
            Box(modifier = Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                if (query.isEmpty()) {
                    Text(
                        text = "搜索标题 / 艺人 / 路径",
                        color = DapColors.textMuted,
                        fontSize = 13.sp,
                        maxLines = 1,
                    )
                }
                BasicTextField(
                    value = query,
                    onValueChange = onQuery,
                    singleLine = true,
                    textStyle = TextStyle(
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    ),
                    cursorBrush = SolidColor(DapColors.gold),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (query.isNotEmpty()) {
                DedupIconButton(
                    icon = Icons.Rounded.Close,
                    contentDescription = "清除搜索",
                    tint = DapColors.textSecondary,
                    enabled = true,
                    onClick = { onQuery("") },
                )
            } else {
                Spacer(Modifier.width(10.dp))
            }
        }
    }
}

@Composable
private fun DedupSelectionBar(
    stats: DedupSelectionStats,
    enabled: Boolean,
    onSelectAll: () -> Unit,
    onClearAll: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(DEDUP_CARD_SHAPE)
            .background(DapColors.surface)
            .border(1.dp, DapColors.border, DEDUP_CARD_SHAPE)
            .padding(start = 10.dp, end = 6.dp, top = 6.dp, bottom = 4.dp),
    ) {
        Text(
            text = "已选待删 ${stats.selectedCount} 项 · 释放 ${formatBytesSize(stats.selectedBytes)} · 手动保留 ${stats.manuallyKeptCount} 项",
            color = DapColors.textPrimary,
            fontSize = 12.sp,
            style = DedupTabularStyle,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.End),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            DedupPillButton(text = "全选待删", tone = BadgeTone.DANGER, enabled = enabled, onClick = onSelectAll)
            DedupPillButton(text = "全部保留", tone = BadgeTone.EMERALD, enabled = enabled, onClick = onClearAll)
        }
    }
}

@Composable
private fun DedupPillButton(
    text: String,
    tone: BadgeTone,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    val fg = when (tone) {
        BadgeTone.GOLD -> DapColors.gold
        BadgeTone.EMERALD -> DapColors.emerald
        BadgeTone.CYAN -> DapColors.cyan
        BadgeTone.AMBER -> DapColors.amber
        BadgeTone.DANGER -> DapColors.danger
        BadgeTone.NEUTRAL -> DapColors.textSecondary
    }
    Box(
        modifier = Modifier
            .heightIn(min = DEDUP_MIN_TOUCH)
            .widthIn(min = DEDUP_MIN_TOUCH)
            .clip(DEDUP_CHIP_SHAPE)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .clip(DEDUP_CHIP_SHAPE)
                .background(DapColors.elevated)
                .border(1.dp, (if (enabled) fg else DapColors.textMuted).copy(alpha = 0.45f), DEDUP_CHIP_SHAPE)
                .padding(horizontal = 10.dp, vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = text,
                color = if (enabled) fg else DapColors.textMuted,
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun DedupErrorCard(message: String) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(DEDUP_CARD_SHAPE)
            .background(DapColors.dangerMuted)
            .border(1.dp, DapColors.danger.copy(alpha = 0.45f), DEDUP_CARD_SHAPE)
            .padding(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            imageVector = Icons.Rounded.ErrorOutline,
            contentDescription = null,
            tint = DapColors.danger,
            modifier = Modifier.size(18.dp),
        )
        Spacer(Modifier.width(8.dp))
        Text(text = message, color = DapColors.textPrimary, fontSize = 12.sp)
    }
}

@Composable
private fun DedupCleanupResultCard(result: DedupCleanupResult) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(DEDUP_CARD_SHAPE)
            .background(DapColors.emeraldMuted)
            .border(1.dp, DapColors.emerald.copy(alpha = 0.45f), DEDUP_CARD_SHAPE)
            .padding(10.dp),
    ) {
        Text(
            text = "清理完成 · 释放 ${formatBytesSize(result.freedBytes.toLong())}",
            color = DapColors.emerald,
            fontSize = 13.sp,
            fontWeight = FontWeight.SemiBold,
            style = DedupTabularStyle,
        )
        Spacer(Modifier.height(2.dp))
        Text(
            text = "删除歌曲 ${result.deletedTracks} 首 · 专辑 ${result.deletedAlbums} 张 · 源文件 ${result.filesDeleted} 个",
            color = DapColors.textPrimary,
            fontSize = 12.sp,
            style = DedupTabularStyle,
        )
        Text(
            text = "收藏迁移 ${result.migratedFavorites} 项 · 歌单条目迁移 ${result.migratedPlaylistEntries} 条",
            color = DapColors.textSecondary,
            fontSize = 12.sp,
            style = DedupTabularStyle,
        )
    }
}

@Composable
private fun DedupEmptyState(
    albumMode: Boolean,
    hasReport: Boolean,
    loading: Boolean,
    filtered: Boolean,
    onScan: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        val text = when {
            loading -> "正在扫描，请稍候"
            !hasReport -> "尚未扫描曲库"
            filtered -> "当前筛选条件下无结果"
            albumMode -> "未发现可合并的专辑版本"
            else -> "未发现重复歌曲"
        }
        Text(text = text, color = DapColors.textSecondary, fontSize = 13.sp)
        if (!hasReport && !loading) {
            Spacer(Modifier.height(8.dp))
            DedupPillButton(text = "开始扫描", tone = BadgeTone.GOLD, enabled = true, onClick = onScan)
        }
    }
}

@Composable
private fun DedupGroupCard(
    group: DedupRowGroup,
    albumMode: Boolean,
    keeperId: String?,
    selectedDeleteIds: Set<String>,
    interactive: Boolean,
    onToggleMember: (String) -> Unit,
    onGroupChecked: (Boolean) -> Unit,
    onSwitchKeeper: (String) -> Unit,
) {
    val keeper = group.members.firstOrNull { it.id == keeperId }
    val candidates = group.members.filter { it.id != keeperId }
    val checkedCount = candidates.count { it.id in selectedDeleteIds }
    val allChecked = candidates.isNotEmpty() && checkedCount == candidates.size
    val (badgeText, badgeTone) = matchBadge(group)
    val headTitle = (keeper ?: group.members.firstOrNull())?.title?.ifBlank { null } ?: group.normalizedTitle
    val headArtist = (keeper ?: group.members.firstOrNull())?.artist?.ifBlank { null } ?: group.normalizedArtist

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = DEDUP_CARD_SHAPE,
        color = DapColors.surface,
        border = BorderStroke(1.dp, DapColors.border),
        shadowElevation = 0.dp,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = headTitle,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        SpecBadgePill(text = badgeText, tone = badgeTone, compact = true)
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = headArtist,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = formatBytesSize(group.recoverableBytes),
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            style = DedupTabularStyle,
                            maxLines = 1,
                        )
                    }
                }
                if (candidates.isNotEmpty()) {
                    val icon = when {
                        allChecked -> Icons.Rounded.CheckBox
                        checkedCount > 0 -> Icons.Rounded.IndeterminateCheckBox
                        else -> Icons.Rounded.CheckBoxOutlineBlank
                    }
                    DedupIconButton(
                        icon = icon,
                        contentDescription = if (allChecked) "本组全部保留" else "本组全选待删",
                        tint = if (checkedCount > 0) DapColors.danger else DapColors.textSecondary,
                        enabled = interactive,
                        onClick = { onGroupChecked(!allChecked) },
                    )
                }
            }
            if (keeper != null) {
                HorizontalDivider(color = DapColors.border, thickness = 0.5.dp)
                DedupKeeperRow(member = keeper, albumMode = albumMode)
            }
            candidates.forEach { member ->
                HorizontalDivider(color = DapColors.border, thickness = 0.5.dp)
                DedupCandidateRow(
                    member = member,
                    albumMode = albumMode,
                    checked = member.id in selectedDeleteIds,
                    interactive = interactive,
                    onToggle = { onToggleMember(member.id) },
                    onKeepThis = { onSwitchKeeper(member.id) },
                )
            }
        }
    }
}

@Composable
private fun DedupMemberMetaLine(member: DedupRowMember, albumMode: Boolean) {
    val metaText = buildList {
        if (member.specLabel.isNotBlank()) add(member.specLabel)
        add(formatBytesSize(member.sizeBytes))
        if (albumMode && member.trackCount > 0) add("${member.trackCount} 轨")
    }.joinToString(" · ")
    Text(
        text = metaText,
        color = DapColors.textSecondary,
        fontSize = 11.sp,
        style = DedupTabularStyle,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
    if (member.path.isNotBlank()) {
        Text(
            text = member.path,
            color = DapColors.textMuted,
            fontSize = 11.sp,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun DedupKeeperRow(member: DedupRowMember, albumMode: Boolean) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = DEDUP_MIN_TOUCH)
            .background(DapColors.emeraldMuted.copy(alpha = 0.35f))
            .padding(end = 10.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(modifier = Modifier.size(DEDUP_MIN_TOUCH), contentAlignment = Alignment.Center) {
            Icon(
                imageVector = Icons.Rounded.CheckCircle,
                contentDescription = "保留版本",
                tint = DapColors.emerald,
                modifier = Modifier.size(18.dp),
            )
        }
        Column(modifier = Modifier.weight(1f)) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                SpecBadgePill(text = "保留", tone = BadgeTone.EMERALD, compact = true)
                val note = buildList {
                    add(if (member.isNativeMaster) "原生录音室" else "最高规格")
                    if (member.isLive) add("Live")
                }.joinToString(" · ")
                Text(
                    text = note,
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                )
            }
            Spacer(Modifier.height(2.dp))
            Text(
                text = member.title,
                color = DapColors.textPrimary,
                fontSize = 12.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            DedupMemberMetaLine(member = member, albumMode = albumMode)
        }
    }
}

@Composable
private fun DedupCandidateRow(
    member: DedupRowMember,
    albumMode: Boolean,
    checked: Boolean,
    interactive: Boolean,
    onToggle: () -> Unit,
    onKeepThis: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = DEDUP_MIN_TOUCH)
            .padding(end = 4.dp, top = 2.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DedupIconButton(
            icon = if (checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
            contentDescription = if (checked) "取消勾选，自己保留" else "勾选待清理",
            tint = if (checked) DapColors.danger else DapColors.emerald,
            enabled = interactive,
            onClick = onToggle,
        )
        Column(modifier = Modifier.weight(1f)) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (checked) {
                    SpecBadgePill(text = "待清理", tone = BadgeTone.DANGER, compact = true)
                } else {
                    SpecBadgePill(text = "手动保留", tone = BadgeTone.EMERALD, compact = true)
                }
                val extraNotes = buildList {
                    if (member.isLive) add("Live")
                    if (checked && member.sharedBacking) add("CUE/ISO 共享文件")
                }.joinToString(" · ")
                if (extraNotes.isNotEmpty()) {
                    Text(
                        text = extraNotes,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                    )
                }
            }
            Spacer(Modifier.height(2.dp))
            Text(
                text = member.title,
                color = if (checked) DapColors.textSecondary else DapColors.textPrimary,
                fontSize = 12.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            DedupMemberMetaLine(member = member, albumMode = albumMode)
        }
        Spacer(Modifier.width(4.dp))
        Box(
            modifier = Modifier
                .heightIn(min = DEDUP_MIN_TOUCH)
                .widthIn(min = DEDUP_MIN_TOUCH)
                .clip(DEDUP_CHIP_SHAPE)
                .clickable(enabled = interactive, onClick = onKeepThis)
                .padding(horizontal = 2.dp, vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Row(
                modifier = Modifier
                    .clip(DEDUP_CHIP_SHAPE)
                    .background(DapColors.elevated)
                    .border(1.dp, DapColors.gold.copy(alpha = 0.40f), DEDUP_CHIP_SHAPE)
                    .padding(horizontal = 6.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = Icons.Rounded.SwapHoriz,
                    contentDescription = null,
                    tint = if (interactive) DapColors.gold else DapColors.textMuted,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.width(2.dp))
                Text(
                    text = "改留此版",
                    color = if (interactive) DapColors.gold else DapColors.textMuted,
                    fontSize = 11.sp,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun DedupFooter(
    deleteFiles: Boolean,
    cleaning: Boolean,
    selectedCount: Int,
    enabled: Boolean,
    onToggleDeleteFiles: () -> Unit,
    onClean: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface)
            .padding(horizontal = 8.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            modifier = Modifier
                .weight(1f)
                .heightIn(min = DEDUP_MIN_TOUCH)
                .clip(DEDUP_CHIP_SHAPE)
                .clickable(enabled = !cleaning, onClick = onToggleDeleteFiles)
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                imageVector = if (deleteFiles) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                contentDescription = null,
                tint = if (deleteFiles) DapColors.danger else DapColors.textMuted,
                modifier = Modifier.size(20.dp),
            )
            Spacer(Modifier.width(6.dp))
            Text(
                text = "同时删除存储卡源文件",
                color = if (deleteFiles) DapColors.textPrimary else DapColors.textSecondary,
                fontSize = 12.sp,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Spacer(Modifier.width(6.dp))
        Row(
            modifier = Modifier
                .heightIn(min = DEDUP_MIN_TOUCH)
                .clip(DEDUP_CHIP_SHAPE)
                .background(if (enabled || cleaning) DapColors.gold else DapColors.elevated)
                .clickable(enabled = enabled, onClick = onClean)
                .padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (cleaning) {
                CircularProgressIndicator(
                    modifier = Modifier.size(16.dp),
                    color = DapColors.bg,
                    strokeWidth = 2.dp,
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    text = "正在清理",
                    color = DapColors.bg,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
            } else {
                Text(
                    text = "清理已勾选 ($selectedCount)",
                    color = if (enabled) DapColors.bg else DapColors.textMuted,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    style = DedupTabularStyle,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun DedupConfirmCard(
    stats: DedupSelectionStats,
    onCancel: () -> Unit,
    onConfirm: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.elevated)
            .padding(horizontal = 12.dp, vertical = 8.dp),
    ) {
        Text(
            text = "将删除 ${stats.selectedCount} 项；您取消勾选的 ${stats.manuallyKeptCount} 项与全部保留母带完好保留，收藏与歌单自动迁移至保留版本",
            color = DapColors.textPrimary,
            fontSize = 12.sp,
            style = DedupTabularStyle,
        )
        Spacer(Modifier.height(6.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = DEDUP_MIN_TOUCH)
                    .clip(DEDUP_CHIP_SHAPE)
                    .border(1.dp, DapColors.border, DEDUP_CHIP_SHAPE)
                    .clickable(onClick = onCancel),
                contentAlignment = Alignment.Center,
            ) {
                Text(text = "取消", color = DapColors.textSecondary, fontSize = 13.sp)
            }
            Box(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = DEDUP_MIN_TOUCH)
                    .clip(DEDUP_CHIP_SHAPE)
                    .background(DapColors.danger)
                    .clickable(onClick = onConfirm),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "确认清理",
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}
