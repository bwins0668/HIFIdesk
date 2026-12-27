package net.cnhifi.hiresdap.ui.catalog

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Archive
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Cloud
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Headphones
import androidx.compose.material.icons.rounded.Key
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.RadioButtonUnchecked
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Storage
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AlbumDetail
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.AuditionTrack
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.BaiduShareFileEntry
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.DownloadLink
import net.cnhifi.hiresdap.state.DualStorageVolume
import net.cnhifi.hiresdap.state.LocalAlbum
import net.cnhifi.hiresdap.state.OwnedAlbumDigest
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale

private val AUDIO_EXT_RE = Regex(
    "\\.(flac|dsf|dff|wav|ape|alac|m4a|aiff|aif|wv|mp3|ogg|opus|iso)$",
    RegexOption.IGNORE_CASE,
)
private val PART_RAR_RE = Regex("^(.+?)\\.part0*\\d+\\.rar$", RegexOption.IGNORE_CASE)
private val NUMERIC_SPLIT_RE = Regex(
    "^(.+?)(?:\\.(?:7z|zip|rar|tar|iso))?\\.\\d{3}$",
    RegexOption.IGNORE_CASE,
)
private val SPLIT_ZIP_VOL_RE = Regex("^(.+?)\\.z\\d{2,3}$", RegexOption.IGNORE_CASE)
private val ZIP_MAIN_RE = Regex("^(.+?)\\.zip$", RegexOption.IGNORE_CASE)
private val OLD_RAR_VOL_RE = Regex("^(.+?)\\.[rs]\\d{2,3}$", RegexOption.IGNORE_CASE)
private val RAR_MAIN_RE = Regex("^(.+?)\\.rar$", RegexOption.IGNORE_CASE)

private val NUMBERED_TRACK_RE = Regex(
    "^\\s*(?:(?:CD\\s*\\d+|Disc\\s*\\d+)\\s*[-–—:：.]\\s*)?(?:Track\\s*)?(?:0?[1-9]|[1-9]\\d)\\s*(?:[.、)\\]-]|\\s{2,})\\s*(.+)$",
    RegexOption.IGNORE_CASE,
)
private val TRAILING_DURATION_RE = Regex("\\s*[\\[(（]?\\d{1,2}:\\d{2}(?::\\d{2})?[\\])）]?\\s*$")
private val META_KEY_PREFIX_RE = Regex("^(格式|大小|码率|采样|解压|密码|网盘|提取码|专辑|艺人|发行|厂牌)\\s*[:：]")
private val DETAIL_YEAR_4_DIGIT_RE = Regex("^(?:19|20)\\d{2}$")

private val STRING_SET_SAVER: Saver<Set<String>, ArrayList<String>> = Saver(
    save = { set -> ArrayList(set) },
    restore = { list -> list.toSet() },
)

private data class LiveLocalOwnership(
    val owned: Boolean,
    val upgradeable: Boolean,
    val localAlbumId: String?,
    val localSpecSummary: String,
    val trackCount: Int,
)

private data class ArchiveFileGroup(
    val key: String,
    val displayTitle: String,
    val entries: List<BaiduShareFileEntry>,
    val fsIds: List<Long>,
    val totalBytes: Long,
    val isMultiVolume: Boolean,
    val formatBadge: String,
)

private data class StorageTargetOption(
    val label: String,
    val path: String,
    val freeSpaceLabel: String?,
    val isRemovable: Boolean,
)

/**
 * Modal bottom sheet for online Hi-Res album details, local library spec comparison,
 * webpage preview audition + direct exclusive-engine Baidu lossless cloud audition,
 * multi-link selection, multi-volume split-archive locking, per-track selective archive extraction,
 * and 1-click SVIP download + lib7zz auto-unzip with inline target storage switcher.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OnlineAlbumDetailSheet(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
) {
    val detailState by viewModel.albumDetailState.collectAsStateWithLifecycle()
    val authWebViewReq by viewModel.authWebViewRequest.collectAsStateWithLifecycle()

    // Hoisted above the authWebViewReq early return with Bundle-safe Saver so Baidu/Site auth round-trips
    // preserve the user's selective track checkboxes without resetting.
    val currentDetailId = detailState.detail?.id.orEmpty()
    var descriptionExpanded by rememberSaveable(currentDetailId) { mutableStateOf(false) }
    var selectedTrackNames by rememberSaveable(currentDetailId, stateSaver = STRING_SET_SAVER) {
        mutableStateOf(emptySet())
    }

    if (!detailState.open || authWebViewReq != null) return

    val playbackMeta by viewModel.playbackMeta.collectAsStateWithLifecycle()
    val ownedDigests by viewModel.ownedAlbumDigests.collectAsStateWithLifecycle()
    val defaultMusicDir by remember(viewModel) {
        viewModel.storageState.map { it.snapshot.defaultMusicDir }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.snapshot.defaultMusicDir)
    val storageVolumes by remember(viewModel) {
        viewModel.storageState.map { it.snapshot.volumes }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = emptyList())
    val extraLibraryDirs by remember(viewModel) {
        viewModel.storageState.map { it.snapshot.extraLibraryDirs }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = emptyList())
    val baiduAuth by remember(viewModel) {
        viewModel.settingsState.map { it.baiduAuth }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.settingsState.value.baiduAuth)

    // Track whether live ownedAlbumDigests has been populated during this sheet session so deleting
    // even the last local album immediately clears ownership badges without falling back to stale data.
    var hadOwnedDigests by remember(currentDetailId) { mutableStateOf(ownedDigests.isNotEmpty()) }
    LaunchedEffect(ownedDigests.isNotEmpty()) {
        if (ownedDigests.isNotEmpty()) {
            hadOwnedDigests = true
        }
    }

    // Tracks pending cloud-stream fsId while Rust resolves direct link before auditionTrack.fsId is populated
    var pendingCloudFsId by remember(currentDetailId) { mutableStateOf<Long?>(null) }
    LaunchedEffect(playbackMeta.buffering, playbackMeta.auditionTrack?.fsId) {
        if (!playbackMeta.buffering && playbackMeta.auditionTrack?.fsId != pendingCloudFsId) {
            pendingCloudFsId = null
        }
    }

    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(360.dp, 740.dp)

    ModalBottomSheet(
        onDismissRequest = { viewModel.closeAlbumDetail() },
        sheetState = sheetState,
        containerColor = DapColors.surface,
        contentColor = DapColors.textPrimary,
        scrimColor = DapColors.bg.copy(alpha = 0.78f),
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        shape = RoundedCornerShape(topStart = 14.dp, topEnd = 14.dp),
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 8.dp, bottom = 4.dp)
                    .width(34.dp)
                    .height(3.5.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(DapColors.border),
            )
        },
        modifier = modifier,
    ) {
        val detail = detailState.detail
        when {
            detailState.loading && detail == null -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(260.dp)
                        .navigationBarsPadding(),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        CircularProgressIndicator(
                            color = DapColors.gold,
                            strokeWidth = 2.2.dp,
                            modifier = Modifier.size(26.dp),
                        )
                        Text(
                            text = "正在加载专辑母带详情...",
                            color = DapColors.textSecondary,
                            fontSize = 12.sp,
                        )
                    }
                }
            }

            detail == null -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(20.dp)
                        .navigationBarsPadding(),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.ErrorOutline,
                        contentDescription = null,
                        tint = DapColors.danger,
                        modifier = Modifier.size(28.dp),
                    )
                    Text(
                        text = detailState.error ?: "专辑详情加载失败",
                        color = DapColors.textSecondary,
                        fontSize = 13.sp,
                    )
                    OutlinedButton(
                        onClick = { viewModel.closeAlbumDetail() },
                        border = BorderStroke(0.75.dp, DapColors.border),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Text(text = "关闭", color = DapColors.textPrimary, fontSize = 12.sp)
                    }
                }
            }

            else -> {
                val activeLink: DownloadLink? = detail.downloadLinks.getOrNull(detailState.selectedLinkIndex)
                    ?: detail.downloadLinks.firstOrNull()
                val sharePreview = detailState.sharePreview
                val selectableFiles = remember(sharePreview) {
                    val files = sharePreview?.files.orEmpty().distinctBy { it.fsId }
                    val nonDirs = files.filterNot { it.isDir }
                    if (nonDirs.isNotEmpty()) nonDirs else files
                }
                val directAudioFiles = remember(selectableFiles) {
                    selectableFiles.filter { it.isAudio && !it.isDir }
                }
                val parsedTracklist = remember(detail) {
                    extractTracklist(detail)
                }
                val cleanSpecs = remember(detail.specs) {
                    detail.specs
                        .map { (k, v) -> k.trim().trimEnd(':', '：') to v.trim() }
                        .filter { (k, v) -> k.isNotEmpty() && v.isNotEmpty() }
                }

                // CRITICAL: Use directAudioFiles.isNotEmpty() so archive shares (.rar/.7z/.zip) keep
                // per-track extraction checkboxes enabled on parsedTracklist!
                val isUsingDirectFiles = directAudioFiles.isNotEmpty()
                val archiveGroups = remember(selectableFiles, isUsingDirectFiles) {
                    if (!isUsingDirectFiles && selectableFiles.isNotEmpty()) {
                        buildArchiveGroups(selectableFiles)
                    } else {
                        emptyList()
                    }
                }
                val hasMultipleIndependentArchives = archiveGroups.size > 1

                val selectedFsIds = detailState.selectedFsIds
                // Enforce multi-volume lock: if any member of a multi-volume group is selected,
                // expand to ALL member fsIds of that split archive set so part1 is NEVER sent without part2.
                val lockedArchiveFsIds = remember(archiveGroups, selectedFsIds) {
                    if (!hasMultipleIndependentArchives || selectedFsIds.isEmpty()) {
                        emptySet()
                    } else {
                        val locked = LinkedHashSet<Long>()
                        for (group in archiveGroups) {
                            if (group.fsIds.any { it in selectedFsIds }) {
                                locked.addAll(group.fsIds)
                            }
                        }
                        locked
                    }
                }
                val selectedArchiveGroupCount = remember(archiveGroups, lockedArchiveFsIds) {
                    if (!hasMultipleIndependentArchives || lockedArchiveFsIds.isEmpty()) {
                        0
                    } else {
                        archiveGroups.count { group -> group.fsIds.all { it in lockedArchiveFsIds } }
                    }
                }

                val selectedFsBytes = remember(selectableFiles, selectedFsIds, isUsingDirectFiles, lockedArchiveFsIds) {
                    if (isUsingDirectFiles) {
                        selectableFiles.sumOf { if (it.fsId in selectedFsIds) it.size else 0L }
                    } else if (lockedArchiveFsIds.isNotEmpty()) {
                        selectableFiles.sumOf { if (it.fsId in lockedArchiveFsIds) it.size else 0L }
                    } else {
                        0L
                    }
                }

                val firstCloudAudio = directAudioFiles.firstOrNull()

                val reportedCloudFsId = playbackMeta.auditionTrack
                    ?.takeIf { it.isCloudStream || playbackMeta.isAudition }
                    ?.fsId
                val activeAuditionFsId = reportedCloudFsId
                    ?: (if (playbackMeta.buffering) pendingCloudFsId else null)

                val activeWebAuditionUrl = playbackMeta.auditionTrack
                    ?.takeIf { !it.isCloudStream && (playbackMeta.isAudition || playbackMeta.buffering) }
                    ?.url
                    ?.takeIf { it.isNotBlank() }

                val storageTargetOptions = remember(storageVolumes, extraLibraryDirs, defaultMusicDir) {
                    buildStorageTargetOptions(
                        volumes = storageVolumes,
                        extraDirs = extraLibraryDirs,
                        currentDefaultDir = defaultMusicDir,
                    )
                }

                // Live ownership synchronized with AppViewModel.ownedAlbumDigests (plus snapshot localMatchAlbum).
                // Deleting a local album immediately removes owned/upgrade indicators on the open sheet.
                val liveOwnership = remember(
                    detail.id,
                    detail.title,
                    detail.artist,
                    detail.formatSpec,
                    detail.upgradeAvailable,
                    detailState.localMatchAlbum,
                    ownedDigests,
                    hadOwnedDigests,
                ) {
                    resolveLiveLocalOwnership(
                        detail = detail,
                        snapshotLocalMatch = detailState.localMatchAlbum,
                        ownedDigests = ownedDigests,
                        hadOwnedDigests = hadOwnedDigests,
                    )
                }

                // Collapse tall disabled CloudAuditionCard to a 36.dp single-line notice when sharePreview
                // contains no streamable audio tracks (archive-only .zip/.rar/.7z shares), reclaiming ~95.dp.
                val isArchiveOnlyShare = activeLink != null &&
                    !detailState.sharePreviewLoading &&
                    detailState.sharePreviewError.isNullOrBlank() &&
                    firstCloudAudio == null &&
                    (sharePreview != null || baiduAuth.webSessionReady)

                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .navigationBarsPadding()
                        .imePadding()
                        .heightIn(max = maxSheetHeight),
                ) {
                    // Scrollable detail body
                    LazyColumn(
                        modifier = Modifier
                            .weight(1f, fill = false)
                            .fillMaxWidth(),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        // 1. Hero Cover + Metadata + Master Format Badge + Live Owned Badge
                        item(
                            key = "hero_header",
                            contentType = "detail_header",
                        ) {
                            AlbumDetailHeroHeader(
                                detail = detail,
                                liveOwnership = liveOwnership,
                                onClose = { viewModel.closeAlbumDetail() },
                            )
                        }

                        // 2. Compact Single-Row Live Local Library Comparison Strip
                        if (liveOwnership.owned) {
                            item(
                                key = "local_compare_${liveOwnership.localAlbumId ?: detail.id}",
                                contentType = "local_compare",
                            ) {
                                LocalComparisonBanner(
                                    ownership = liveOwnership,
                                    onlineSpec = detail.formatSpec,
                                    onPlayLocal = liveOwnership.localAlbumId?.let { matchedId ->
                                        {
                                            viewModel.playAlbum(matchedId)
                                            viewModel.closeAlbumDetail()
                                        }
                                    },
                                )
                            }
                        }

                        // 3A. Webpage Preview Audition Tracks (Playable even when Baidu share is an encrypted .rar!)
                        if (detail.auditionTracks.isNotEmpty()) {
                            item(
                                key = "web_audition_card",
                                contentType = "web_audition",
                            ) {
                                WebAuditionCard(
                                    tracks = detail.auditionTracks,
                                    activeUrl = activeWebAuditionUrl,
                                    isPlaying = playbackMeta.isPlaying,
                                    isBuffering = playbackMeta.buffering,
                                    bufferingText = playbackMeta.bufferingText,
                                    onPlayOrToggleTrack = { aud ->
                                        val isCurrent = activeWebAuditionUrl != null && aud.url == activeWebAuditionUrl
                                        when {
                                            isCurrent && playbackMeta.buffering -> viewModel.cancelCloudStream()
                                            isCurrent -> viewModel.togglePlay()
                                            else -> viewModel.playWebAuditionTrack(aud, detail)
                                        }
                                    },
                                )
                            }
                        }

                        // 3B. Direct Exclusive Engine Baidu Lossless Cloud Audition Card (or 36.dp Archive-Only Notice)
                        if (activeLink != null || detailState.sharePreviewLoading || !detailState.sharePreviewError.isNullOrBlank()) {
                            item(
                                key = "cloud_audition_card",
                                contentType = if (isArchiveOnlyShare) "archive_notice" else "cloud_audition",
                            ) {
                                val isStreamingFirst = firstCloudAudio != null && activeAuditionFsId == firstCloudAudio.fsId
                                val isBufferingFirst = isStreamingFirst && playbackMeta.buffering
                                CloudAuditionCard(
                                    activeLink = activeLink,
                                    firstAudio = firstCloudAudio,
                                    audioCount = directAudioFiles.size,
                                    archiveOnlyCollapsed = isArchiveOnlyShare,
                                    previewLoading = detailState.sharePreviewLoading,
                                    previewError = detailState.sharePreviewError,
                                    baiduReady = baiduAuth.webSessionReady,
                                    isPlayingFirst = isStreamingFirst && playbackMeta.isPlaying && !playbackMeta.buffering,
                                    isActiveFirst = isStreamingFirst,
                                    isBufferingFirst = isBufferingFirst,
                                    bufferingText = playbackMeta.bufferingText,
                                    onPlayCloudAudition = {
                                        if (firstCloudAudio != null && activeLink != null) {
                                            when {
                                                isBufferingFirst -> {
                                                    pendingCloudFsId = null
                                                    viewModel.cancelCloudStream()
                                                }
                                                isStreamingFirst -> {
                                                    viewModel.togglePlay()
                                                }
                                                else -> {
                                                    pendingCloudFsId = firstCloudAudio.fsId
                                                    viewModel.playCloudStreamQueue(
                                                        shareUrl = activeLink.url,
                                                        sharePwd = activeLink.pwd,
                                                        entries = directAudioFiles,
                                                        startIndex = 0,
                                                        albumDetail = detail,
                                                    )
                                                }
                                            }
                                        }
                                    },
                                    onSyncBaiduCredentials = { viewModel.openAuthWebView(AuthWebViewMode.BAIDU) },
                                    onRetryPreview = {
                                        if (activeLink != null) {
                                            viewModel.previewBaiduShare(activeLink.url, activeLink.pwd)
                                        }
                                    },
                                )
                            }
                        }

                        // 4. Multi-Link Selector & Auto-Unzip Password Indicator
                        if (detail.downloadLinks.isNotEmpty()) {
                            item(
                                key = "multi_link_selector",
                                contentType = "link_selector",
                            ) {
                                MultiLinkSelectorSection(
                                    links = detail.downloadLinks,
                                    selectedIndex = detailState.selectedLinkIndex,
                                    unzipPassword = detail.unzipPassword,
                                    previewLoading = detailState.sharePreviewLoading,
                                    onSelectLink = { idx -> viewModel.selectAlbumDownloadLink(idx) },
                                    onRefreshPreview = {
                                        if (activeLink != null) {
                                            viewModel.previewBaiduShare(activeLink.url, activeLink.pwd)
                                        }
                                    },
                                )
                            }
                        }

                        // 5A-1. Baidu Share Direct Audio Files (Per-Track Checkbox + Direct Cloud Audition)
                        if (isUsingDirectFiles && activeLink != null) {
                            item(
                                key = "share_files_header",
                                contentType = "section_header",
                            ) {
                                SelectiveHeaderRow(
                                    title = "网盘文件列表",
                                    subtitle = "${selectableFiles.size} 项 · ${formatBytesSize(sharePreview?.totalBytes ?: 0L)}",
                                    selectedCount = selectedFsIds.size,
                                    hasAudioOnlyAction = directAudioFiles.isNotEmpty() && directAudioFiles.size < selectableFiles.size,
                                    onSelectAll = {
                                        selectableFiles.forEach { entry ->
                                            if (entry.fsId !in selectedFsIds) {
                                                viewModel.toggleShareFsId(entry.fsId)
                                            }
                                        }
                                    },
                                    onSelectAudioOnly = {
                                        val audioIds = directAudioFiles.mapTo(HashSet()) { it.fsId }
                                        selectableFiles.forEach { entry ->
                                            val want = entry.fsId in audioIds
                                            val cur = entry.fsId in selectedFsIds
                                            if (want != cur) {
                                                viewModel.toggleShareFsId(entry.fsId)
                                            }
                                        }
                                    },
                                    onClear = {
                                        selectedFsIds.toList().forEach { id ->
                                            viewModel.toggleShareFsId(id)
                                        }
                                    },
                                )
                            }

                            itemsIndexed(
                                items = selectableFiles,
                                key = { _, entry -> "fs_${entry.fsId}" },
                                contentType = { _, _ -> "file_row" },
                            ) { _, entry ->
                                val isChecked = entry.fsId in selectedFsIds
                                val isStreaming = activeAuditionFsId == entry.fsId
                                val isBufferingTrack = isStreaming && playbackMeta.buffering
                                val queueStartIdx = remember(entry.fsId, directAudioFiles) {
                                    directAudioFiles.indexOfFirst { it.fsId == entry.fsId }.coerceAtLeast(0)
                                }
                                ShareFileTrackRow(
                                    entry = entry,
                                    checked = isChecked,
                                    isCurrentCloudTrack = isStreaming,
                                    isPlaying = isStreaming && playbackMeta.isPlaying && !playbackMeta.buffering,
                                    isBuffering = isBufferingTrack,
                                    bufferingText = playbackMeta.bufferingText,
                                    onToggleCheck = { viewModel.toggleShareFsId(entry.fsId) },
                                    onPlayCloud = {
                                        when {
                                            isBufferingTrack -> {
                                                pendingCloudFsId = null
                                                viewModel.cancelCloudStream()
                                            }
                                            isStreaming -> {
                                                viewModel.togglePlay()
                                            }
                                            else -> {
                                                pendingCloudFsId = entry.fsId
                                                viewModel.playCloudStreamQueue(
                                                    shareUrl = activeLink.url,
                                                    sharePwd = activeLink.pwd,
                                                    entries = directAudioFiles,
                                                    startIndex = queueStartIdx,
                                                    albumDetail = detail,
                                                )
                                            }
                                        }
                                    },
                                )
                            }
                        }

                        // 5A-2. Baidu Share Archive Summary & Multi-Volume Atomic Group Selector (when directAudioFiles is empty)
                        if (!isUsingDirectFiles && archiveGroups.isNotEmpty()) {
                            if (!hasMultipleIndependentArchives) {
                                item(
                                    key = "archive_summary_card",
                                    contentType = "archive_summary",
                                ) {
                                    ArchivePackageSummaryCard(
                                        group = archiveGroups.first(),
                                        totalShareBytes = sharePreview?.totalBytes ?: archiveGroups.first().totalBytes,
                                    )
                                }
                            } else {
                                item(
                                    key = "archive_groups_header",
                                    contentType = "section_header",
                                ) {
                                    SelectiveHeaderRow(
                                        title = "网盘压缩包分卷组",
                                        subtitle = "共 ${archiveGroups.size} 组 (${selectableFiles.size} 项 · ${formatBytesSize(sharePreview?.totalBytes ?: 0L)})",
                                        selectedCount = selectedArchiveGroupCount,
                                        hasAudioOnlyAction = false,
                                        onSelectAll = {
                                            for (group in archiveGroups) {
                                                for (id in group.fsIds) {
                                                    if (id !in selectedFsIds) {
                                                        viewModel.toggleShareFsId(id)
                                                    }
                                                }
                                            }
                                        },
                                        onSelectAudioOnly = {},
                                        onClear = {
                                            selectedFsIds.toList().forEach { id ->
                                                viewModel.toggleShareFsId(id)
                                            }
                                        },
                                    )
                                }

                                items(
                                    items = archiveGroups,
                                    key = { group -> "arch_grp_${group.key}" },
                                    contentType = { "archive_group_row" },
                                ) { group ->
                                    val isGroupChecked = group.fsIds.any { it in selectedFsIds }
                                    ArchiveGroupSelectableRow(
                                        group = group,
                                        checked = isGroupChecked,
                                        onToggleGroup = {
                                            if (isGroupChecked) {
                                                // Atomically uncheck every volume in this split set
                                                group.fsIds.forEach { id ->
                                                    if (id in selectedFsIds) {
                                                        viewModel.toggleShareFsId(id)
                                                    }
                                                }
                                            } else {
                                                // Atomically check every volume in this split set together
                                                group.fsIds.forEach { id ->
                                                    if (id !in selectedFsIds) {
                                                        viewModel.toggleShareFsId(id)
                                                    }
                                                }
                                            }
                                        },
                                    )
                                }
                            }
                        }

                        // 5B. Album Tracklist (Selective Archive Extraction Filter or Reference Tracklist)
                        if (parsedTracklist.isNotEmpty()) {
                            item(
                                key = "tracklist_header",
                                contentType = "section_header",
                            ) {
                                SelectiveHeaderRow(
                                    title = if (isUsingDirectFiles) "专辑曲目目录" else "曲目选择 (解压按勾选过滤)",
                                    subtitle = "共 ${parsedTracklist.size} 首",
                                    selectedCount = if (isUsingDirectFiles) 0 else selectedTrackNames.size,
                                    hasAudioOnlyAction = false,
                                    showSelectionActions = !isUsingDirectFiles,
                                    onSelectAll = { selectedTrackNames = parsedTracklist.toSet() },
                                    onSelectAudioOnly = {},
                                    onClear = { selectedTrackNames = emptySet() },
                                )
                            }

                            itemsIndexed(
                                items = parsedTracklist,
                                key = { idx, name -> "tl_${idx}_$name" },
                                contentType = { _, _ -> "track_row" },
                            ) { idx, trackName ->
                                val checked = trackName in selectedTrackNames
                                AlbumTracklistRow(
                                    index = idx + 1,
                                    trackName = trackName,
                                    selectable = !isUsingDirectFiles,
                                    checked = checked,
                                    onToggle = {
                                        selectedTrackNames = if (checked) {
                                            selectedTrackNames - trackName
                                        } else {
                                            selectedTrackNames + trackName
                                        }
                                    },
                                )
                            }
                        }

                        // 6A. Release & Media Key-Value Specs Pills (发行时间 / 唱片公司 / 介质规格) above Description
                        if (cleanSpecs.isNotEmpty()) {
                            item(
                                key = "album_specs_pills",
                                contentType = "specs_pills",
                            ) {
                                AlbumSpecsPillsCard(specs = cleanSpecs)
                            }
                        }

                        // 6B. Collapsible Description
                        if (detail.descriptionText.isNotBlank()) {
                            item(
                                key = "album_description",
                                contentType = "description_card",
                            ) {
                                AlbumDescriptionCard(
                                    text = detail.descriptionText,
                                    expanded = descriptionExpanded,
                                    onToggle = { descriptionExpanded = !descriptionExpanded },
                                )
                            }
                        }
                    }

                    // Sticky Bottom Action Footer: Clickable Storage Target Switcher + 1-Click SVIP Download
                    HorizontalDivider(thickness = 1.dp, color = DapColors.border)
                    DownloadActionFooter(
                        hasDownloadLink = activeLink != null,
                        targetDir = defaultMusicDir,
                        storageVolumes = storageVolumes,
                        targetOptions = storageTargetOptions,
                        selectedTrackCount = if (isUsingDirectFiles) selectedFsIds.size else selectedTrackNames.size,
                        selectedArchiveGroupCount = if (!isUsingDirectFiles) selectedArchiveGroupCount else 0,
                        selectedBytes = selectedFsBytes,
                        onSelectTargetDir = { newDir ->
                            viewModel.setDefaultMusicDir(newDir)
                        },
                        onEnqueue = {
                            val resolvedFsIds: List<Long>? = when {
                                isUsingDirectFiles && selectedFsIds.isNotEmpty() -> selectedFsIds.toList()
                                !isUsingDirectFiles && hasMultipleIndependentArchives && lockedArchiveFsIds.isNotEmpty() ->
                                    lockedArchiveFsIds.toList()
                                else -> null
                            }
                            val resolvedTrackNames: List<String>? =
                                if (!isUsingDirectFiles && selectedTrackNames.isNotEmpty()) {
                                    selectedTrackNames.toList()
                                } else {
                                    null
                                }
                            viewModel.enqueueDownload(
                                detail = detail,
                                linkIndex = detailState.selectedLinkIndex,
                                selectedFsIds = resolvedFsIds,
                                selectedTrackNames = resolvedTrackNames,
                            )
                            viewModel.closeAlbumDetail()
                        },
                        onOpenDownloadsTab = {
                            viewModel.closeAlbumDetail()
                            viewModel.selectTab(DapTab.DOWNLOADS)
                        },
                    )
                }
            }
        }
    }
}

// ============================================================================
// Hero Header & Unified Live Local Comparison Strip
// ============================================================================

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AlbumDetailHeroHeader(
    detail: AlbumDetail,
    liveOwnership: LiveLocalOwnership,
    onClose: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.Top,
    ) {
        AlbumThumbImage(
            pathOrUrl = detail.coverUrl,
            sizeDp = 76.dp,
            isFullStage = false,
            cornerRadius = 8.dp,
            contentDescription = detail.title,
        )

        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Top,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = detail.title,
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        lineHeight = 19.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = detail.artist.ifBlank { "群星" },
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        lineHeight = 15.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                IconButton(
                    onClick = onClose,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭详情",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }

            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (liveOwnership.owned) {
                    SpecBadgePill(
                        text = if (liveOwnership.upgradeable) "可无损洗版" else "本地已有",
                        tone = if (liveOwnership.upgradeable) BadgeTone.GOLD else BadgeTone.EMERALD,
                        compact = true,
                    )
                }
                val specSummary = buildList {
                    if (detail.formatSpec.isNotBlank()) add(detail.formatSpec)
                    if (detail.downloadLinks.size > 1) add("${detail.downloadLinks.size} 源")
                }.joinToString(" · ")
                if (specSummary.isNotEmpty()) {
                    Text(
                        text = specSummary,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun LocalComparisonBanner(
    ownership: LiveLocalOwnership,
    onlineSpec: String,
    onPlayLocal: (() -> Unit)?,
) {
    val isUpgradeable = ownership.upgradeable
    val accent = if (isUpgradeable) DapColors.gold else DapColors.emerald
    val bg = if (isUpgradeable) DapColors.goldMuted else DapColors.emeraldMuted
    val localSpec = ownership.localSpecSummary.ifBlank { "无损版本" }
    val displayOnlineSpec = onlineSpec.ifBlank { "更高母带" }

    Surface(
        shape = RoundedCornerShape(9.dp),
        color = bg,
        border = BorderStroke(0.75.dp, accent.copy(alpha = 0.48f)),
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .padding(start = 10.dp, end = if (onPlayLocal != null) 4.dp else 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Icon(
                imageVector = if (isUpgradeable) Icons.Rounded.ArrowUpward else Icons.Rounded.Check,
                contentDescription = null,
                tint = accent,
                modifier = Modifier.size(15.dp),
            )
            Text(
                text = when {
                    isUpgradeable -> "本地 $localSpec · 可升 $displayOnlineSpec"
                    ownership.trackCount > 0 -> "本地已收录 $localSpec · ${ownership.trackCount} 首"
                    else -> "本地已收录 $localSpec"
                },
                color = DapColors.textPrimary,
                fontSize = 12.sp,
                lineHeight = 16.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                modifier = Modifier.weight(1f),
            )
            if (onPlayLocal != null) {
                Box(
                    modifier = Modifier
                        .defaultMinSize(minWidth = 56.dp, minHeight = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onPlayLocal),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, accent.copy(alpha = 0.5f)),
                    ) {
                        Text(
                            text = "播本地",
                            color = accent,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                        )
                    }
                }
            }
        }
    }
}

// ============================================================================
// Webpage Preview Audition Card & Baidu Exclusive-Engine Cloud Audition Card
// ============================================================================

@Composable
private fun WebAuditionCard(
    tracks: List<AuditionTrack>,
    activeUrl: String?,
    isPlaying: Boolean,
    isBuffering: Boolean,
    bufferingText: String?,
    onPlayOrToggleTrack: (AuditionTrack) -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.elevated,
        border = BorderStroke(
            0.75.dp,
            if (activeUrl != null) DapColors.gold.copy(alpha = 0.52f) else DapColors.border,
        ),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.MusicNote,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "在线试听 (${tracks.size} 首)",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                Text(
                    text = "网页试听",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                )
            }

            Column {
                tracks.forEachIndexed { idx, aud ->
                    if (idx > 0) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                    val isCurrent = activeUrl != null && aud.url.isNotBlank() && aud.url == activeUrl
                    val isTrackBuffering = isCurrent && isBuffering
                    val isTrackPlaying = isCurrent && isPlaying && !isBuffering
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (isCurrent) DapColors.goldMuted else Color.Transparent)
                            .clickable { onPlayOrToggleTrack(aud) }
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = String.format(Locale.US, "%02d", idx + 1),
                            color = if (isCurrent) DapColors.gold else DapColors.textMuted,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = aud.title.ifBlank { "试听曲目 ${idx + 1}" },
                                color = if (isCurrent) DapColors.gold else DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = if (isCurrent) FontWeight.SemiBold else FontWeight.Normal,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (isTrackBuffering) {
                                Text(
                                    text = "${bufferingText ?: "正在缓冲试听流..."} · 点击取消",
                                    color = DapColors.gold,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        if (isTrackBuffering) {
                            Box(
                                modifier = Modifier.size(20.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                CircularProgressIndicator(
                                    color = DapColors.gold,
                                    strokeWidth = 1.8.dp,
                                    modifier = Modifier.size(16.dp),
                                )
                            }
                        } else {
                            Icon(
                                imageVector = if (isTrackPlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                                contentDescription = if (isTrackPlaying) "暂停试听" else "播放试听",
                                tint = DapColors.gold,
                                modifier = Modifier.size(17.dp),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CloudAuditionCard(
    activeLink: DownloadLink?,
    firstAudio: BaiduShareFileEntry?,
    audioCount: Int,
    archiveOnlyCollapsed: Boolean,
    previewLoading: Boolean,
    previewError: String?,
    baiduReady: Boolean,
    isPlayingFirst: Boolean,
    isActiveFirst: Boolean,
    isBufferingFirst: Boolean,
    bufferingText: String?,
    onPlayCloudAudition: () -> Unit,
    onSyncBaiduCredentials: () -> Unit,
    onRetryPreview: () -> Unit,
) {
    // Archive-only share (no streamable audio tracks): collapse from ~130.dp to crisp 36.dp notice
    if (archiveOnlyCollapsed) {
        Surface(
            shape = RoundedCornerShape(8.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, DapColors.borderSubtle),
            modifier = Modifier
                .fillMaxWidth()
                .height(36.dp),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Archive,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = "仅含压缩包，请点击下方转存并自动解压入库",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            }
        }
        return
    }

    // Compact 36.dp single-line loading notice while resolving share entries
    if (previewLoading) {
        Surface(
            shape = RoundedCornerShape(8.dp),
            color = DapColors.elevated,
            border = BorderStroke(0.75.dp, DapColors.border),
            modifier = Modifier
                .fillMaxWidth()
                .height(36.dp),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                CircularProgressIndicator(
                    color = DapColors.gold,
                    strokeWidth = 1.8.dp,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = "正在解析网盘文件列表...",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        return
    }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.elevated,
        border = BorderStroke(
            0.75.dp,
            if (isActiveFirst || isBufferingFirst) DapColors.emerald.copy(alpha = 0.55f) else DapColors.border,
        ),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Headphones,
                        contentDescription = null,
                        tint = DapColors.emerald,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "百度无损云播",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
                SpecBadgePill(
                    text = "独占直通",
                    tone = BadgeTone.EMERALD,
                    compact = true,
                )
            }

            if (firstAudio != null && activeLink != null) {
                Button(
                    onClick = onPlayCloudAudition,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = when {
                            isBufferingFirst -> DapColors.goldMuted
                            isPlayingFirst -> DapColors.emerald
                            else -> DapColors.emeraldMuted
                        },
                        contentColor = when {
                            isBufferingFirst -> DapColors.gold
                            isPlayingFirst -> DapColors.bg
                            else -> DapColors.emerald
                        },
                    ),
                    border = BorderStroke(
                        0.75.dp,
                        if (isBufferingFirst) {
                            DapColors.gold.copy(alpha = 0.55f)
                        } else {
                            DapColors.emerald.copy(alpha = 0.55f)
                        },
                    ),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    if (isBufferingFirst) {
                        CircularProgressIndicator(
                            color = DapColors.gold,
                            strokeWidth = 1.8.dp,
                            modifier = Modifier.size(14.dp),
                        )
                        Spacer(modifier = Modifier.width(7.dp))
                        Text(
                            text = bufferingText ?: "正在拉取无损流...",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "取消拉流",
                            modifier = Modifier.size(14.dp),
                        )
                    } else {
                        Icon(
                            imageVector = if (isPlayingFirst) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = if (isPlayingFirst) {
                                "正在无损云播队列 (暂停)"
                            } else {
                                "无损云播队列 ($audioCount 首连播)"
                            },
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            } else {
                Text(
                    text = previewError ?: "同步百度网盘凭证后可直接独占云播无损母带",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = onSyncBaiduCredentials,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                        shape = RoundedCornerShape(7.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Cloud,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(14.dp),
                        )
                        Spacer(modifier = Modifier.width(5.dp))
                        Text(
                            text = "同步网盘凭证",
                            color = DapColors.gold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                    if (activeLink != null) {
                        OutlinedButton(
                            onClick = onRetryPreview,
                            border = BorderStroke(0.75.dp, DapColors.border),
                            shape = RoundedCornerShape(7.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                            modifier = Modifier.heightIn(min = 44.dp),
                        ) {
                            Text(
                                text = "重试",
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                            )
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Multi-Link Selector, File Rows, Multi-Volume Archive Cards & Tracklist Rows
// ============================================================================

@Composable
private fun MultiLinkSelectorSection(
    links: List<DownloadLink>,
    selectedIndex: Int,
    unzipPassword: String?,
    previewLoading: Boolean,
    onSelectLink: (Int) -> Unit,
    onRefreshPreview: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "网盘下载源",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (!unzipPassword.isNullOrBlank()) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Key,
                            contentDescription = null,
                            tint = DapColors.emerald,
                            modifier = Modifier.size(12.dp),
                        )
                        Text(
                            text = "已识别解压密码",
                            color = DapColors.emerald,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
                IconButton(
                    onClick = onRefreshPreview,
                    enabled = !previewLoading,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = "刷新网盘文件列表",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
        }

        LazyRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            itemsIndexed(
                items = links,
                key = { idx, l -> "link_${idx}_${l.url}" },
                contentType = { _, _ -> "link_chip" },
            ) { idx, link ->
                val selected = idx == selectedIndex
                Box(
                    modifier = Modifier
                        .defaultMinSize(minWidth = 44.dp, minHeight = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable { onSelectLink(idx) },
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(7.dp),
                        color = if (selected) DapColors.goldMuted else DapColors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) DapColors.gold else DapColors.border,
                        ),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = link.label.ifBlank { "网盘线路 ${idx + 1}" },
                                color = if (selected) DapColors.gold else DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                maxLines = 1,
                                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            )
                            val linkPwd = link.pwd
                            if (!linkPwd.isNullOrBlank()) {
                                Text(
                                    text = "码:$linkPwd",
                                    color = if (selected) DapColors.gold.copy(alpha = 0.85f) else DapColors.textMuted,
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                    maxLines = 1,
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
private fun ArchivePackageSummaryCard(
    group: ArchiveFileGroup,
    totalShareBytes: Long,
) {
    Surface(
        shape = RoundedCornerShape(9.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.border),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Archive,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "网盘母带压缩包",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = formatBytesSize(totalShareBytes.coerceAtLeast(group.totalBytes)),
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        softWrap = false,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                if (group.isMultiVolume) {
                    SpecBadgePill(
                        text = "分卷锁定 · 共 ${group.entries.size} 卷",
                        tone = BadgeTone.GOLD,
                        compact = true,
                    )
                } else {
                    Text(
                        text = group.formatBadge,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            group.entries.forEach { entry ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = entry.filename,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text(
                        text = formatBytesSize(entry.size),
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }
        }
    }
}

@Composable
private fun ArchiveGroupSelectableRow(
    group: ArchiveFileGroup,
    checked: Boolean,
    onToggleGroup: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (checked) DapColors.elevated else DapColors.bg,
        border = BorderStroke(
            0.75.dp,
            if (checked) DapColors.gold.copy(alpha = 0.45f) else DapColors.borderSubtle,
        ),
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onToggleGroup),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp)
                .padding(horizontal = 8.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = if (checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                contentDescription = if (checked) "取消勾选压缩包组" else "勾选压缩包组",
                tint = if (checked) DapColors.gold else DapColors.textMuted,
                modifier = Modifier.size(19.dp),
            )
            Icon(
                imageVector = if (group.isMultiVolume) Icons.Rounded.Lock else Icons.Rounded.Archive,
                contentDescription = null,
                tint = if (group.isMultiVolume) DapColors.gold else DapColors.textMuted,
                modifier = Modifier.size(15.dp),
            )
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = group.displayTitle,
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = if (checked) FontWeight.SemiBold else FontWeight.Normal,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (group.isMultiVolume) {
                        SpecBadgePill(
                            text = "分卷绑定 ×${group.entries.size}",
                            tone = BadgeTone.GOLD,
                            compact = true,
                        )
                    } else {
                        Text(
                            text = group.formatBadge,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                    Text(
                        text = formatBytesSize(group.totalBytes),
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                if (group.isMultiVolume) {
                    Text(
                        text = group.entries.joinToString(" · ") { it.filename },
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun SelectiveHeaderRow(
    title: String,
    subtitle: String,
    selectedCount: Int,
    hasAudioOnlyAction: Boolean,
    showSelectionActions: Boolean = true,
    onSelectAll: () -> Unit,
    onSelectAudioOnly: () -> Unit,
    onClear: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                color = DapColors.textPrimary,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = if (selectedCount > 0) "$subtitle · 已选 $selectedCount 项" else subtitle,
                color = if (selectedCount > 0) DapColors.gold else DapColors.textMuted,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        if (showSelectionActions) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (hasAudioOnlyAction) {
                    MicroTextAction("仅音频", DapColors.cyan, onSelectAudioOnly)
                }
                MicroTextAction("全选", DapColors.gold, onSelectAll)
                if (selectedCount > 0) {
                    MicroTextAction("清空", DapColors.textSecondary, onClear)
                }
            }
        }
    }
}

@Composable
private fun MicroTextAction(
    label: String,
    color: Color,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .defaultMinSize(minWidth = 44.dp, minHeight = 44.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(5.dp),
            color = DapColors.elevated,
            border = BorderStroke(0.75.dp, DapColors.border),
        ) {
            Text(
                text = label,
                color = color,
                fontSize = 11.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                modifier = Modifier.padding(horizontal = 7.dp, vertical = 4.dp),
            )
        }
    }
}

@Composable
private fun ShareFileTrackRow(
    entry: BaiduShareFileEntry,
    checked: Boolean,
    isCurrentCloudTrack: Boolean,
    isPlaying: Boolean,
    isBuffering: Boolean,
    bufferingText: String?,
    onToggleCheck: () -> Unit,
    onPlayCloud: () -> Unit,
) {
    val displayTitle = remember(entry.filename) {
        entry.filename.replace(AUDIO_EXT_RE, "").ifBlank { entry.filename }
    }
    val fmtLabel = remember(entry) {
        entry.formatLabel.trim().uppercase(Locale.US).ifBlank {
            entry.filename.substringAfterLast('.', "").uppercase(Locale.US).ifBlank {
                if (entry.isArchive) "ARCHIVE" else "FILE"
            }
        }
    }

    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (checked || isCurrentCloudTrack) DapColors.elevated else DapColors.bg,
        border = BorderStroke(
            0.75.dp,
            when {
                isBuffering -> DapColors.gold.copy(alpha = 0.55f)
                isCurrentCloudTrack -> DapColors.emerald.copy(alpha = 0.55f)
                checked -> DapColors.gold.copy(alpha = 0.45f)
                else -> DapColors.borderSubtle
            },
        ),
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onToggleCheck),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 52.dp)
                .padding(horizontal = 8.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = if (checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                contentDescription = if (checked) "取消勾选" else "勾选下载",
                tint = if (checked) DapColors.gold else DapColors.textMuted,
                modifier = Modifier.size(19.dp),
            )

            Icon(
                imageVector = if (entry.isArchive) Icons.Rounded.Archive else Icons.Rounded.MusicNote,
                contentDescription = null,
                tint = if (entry.isAudio) DapColors.gold else DapColors.textMuted,
                modifier = Modifier.size(15.dp),
            )

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = displayTitle,
                    color = when {
                        isBuffering -> DapColors.gold
                        isCurrentCloudTrack -> DapColors.emerald
                        else -> DapColors.textPrimary
                    },
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    fontWeight = if (isCurrentCloudTrack) FontWeight.SemiBold else FontWeight.Normal,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = "$fmtLabel · ${formatBytesSize(entry.size)}",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    if (isBuffering) {
                        Text(
                            text = bufferingText ?: "正在拉取无损流...",
                            color = DapColors.gold,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            if (entry.isAudio && !entry.isDir) {
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(CircleShape)
                        .background(
                            when {
                                isBuffering -> DapColors.goldMuted
                                isCurrentCloudTrack -> DapColors.emeraldMuted
                                else -> DapColors.surface
                            },
                        )
                        .border(
                            0.75.dp,
                            when {
                                isBuffering -> DapColors.gold
                                isCurrentCloudTrack -> DapColors.emerald
                                else -> DapColors.border
                            },
                            CircleShape,
                        )
                        .clickable(onClick = onPlayCloud),
                    contentAlignment = Alignment.Center,
                ) {
                    if (isBuffering) {
                        CircularProgressIndicator(
                            color = DapColors.gold,
                            strokeWidth = 1.8.dp,
                            modifier = Modifier.size(16.dp),
                        )
                    } else {
                        Icon(
                            imageVector = if (isPlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                            contentDescription = "百度直链无损云播",
                            tint = if (isCurrentCloudTrack) DapColors.emerald else DapColors.gold,
                            modifier = Modifier.size(17.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AlbumTracklistRow(
    index: Int,
    trackName: String,
    selectable: Boolean,
    checked: Boolean,
    onToggle: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(7.dp),
        color = if (selectable && checked) DapColors.elevated else DapColors.bg,
        border = BorderStroke(
            0.75.dp,
            if (selectable && checked) DapColors.gold.copy(alpha = 0.42f) else DapColors.borderSubtle,
        ),
        modifier = Modifier
            .fillMaxWidth()
            .then(
                if (selectable) {
                    Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onToggle)
                } else {
                    Modifier
                },
            ),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = if (selectable) 44.dp else 34.dp)
                .padding(horizontal = 9.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (selectable) {
                Icon(
                    imageVector = if (checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                    contentDescription = null,
                    tint = if (checked) DapColors.gold else DapColors.textMuted,
                    modifier = Modifier.size(18.dp),
                )
            }
            Text(
                text = String.format(Locale.US, "%02d", index),
                color = DapColors.textMuted,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
            Text(
                text = trackName,
                color = DapColors.textPrimary,
                fontSize = 12.sp,
                lineHeight = 16.sp,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
        }
    }
}

@Composable
private fun AlbumSpecsPillsCard(
    specs: List<Pair<String, String>>,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            text = "发行参数与介质规格",
            color = DapColors.textSecondary,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
        )
        Surface(
            shape = RoundedCornerShape(8.dp),
            color = DapColors.bg,
            border = BorderStroke(0.75.dp, DapColors.borderSubtle),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)) {
                specs.forEachIndexed { index, (key, value) ->
                    if (index > 0) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = key,
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            maxLines = 1,
                        )
                        Spacer(modifier = Modifier.width(10.dp))
                        Text(
                            text = value,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AlbumDescriptionCard(
    text: String,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = DapColors.bg,
        border = BorderStroke(0.75.dp, DapColors.borderSubtle),
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onToggle),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "专辑介绍与曲目背景",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Icon(
                    imageVector = if (expanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(16.dp),
                )
            }
            Text(
                text = text.trim(),
                color = DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 16.sp,
                maxLines = if (expanded) 40 else 3,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

// ============================================================================
// Sticky Bottom SVIP Download Footer + Inline Target Storage Switcher
// ============================================================================

@Composable
private fun DownloadActionFooter(
    hasDownloadLink: Boolean,
    targetDir: String,
    storageVolumes: List<DualStorageVolume>,
    targetOptions: List<StorageTargetOption>,
    selectedTrackCount: Int,
    selectedArchiveGroupCount: Int,
    selectedBytes: Long,
    onSelectTargetDir: (String) -> Unit,
    onEnqueue: () -> Unit,
    onOpenDownloadsTab: () -> Unit,
) {
    var showTargetPicker by remember { mutableStateOf(false) }

    val resolvedTargetDir = remember(targetDir, targetOptions) {
        targetDir.trim().ifBlank {
            targetOptions.firstOrNull()?.path ?: "/storage/emulated/0/Music"
        }
    }

    val activeVolumeBadge = remember(resolvedTargetDir, storageVolumes) {
        val matched = storageVolumes.firstOrNull { vol ->
            vol.rootPath.isNotBlank() && resolvedTargetDir.startsWith(vol.rootPath.trimEnd('/'), ignoreCase = true)
        }
        when {
            matched != null && (matched.removable || matched.kind.equals("sdCard", ignoreCase = true)) -> "TF 卡"
            matched != null -> "内置存储"
            !resolvedTargetDir.startsWith("/storage/emulated", ignoreCase = true) &&
                resolvedTargetDir.startsWith("/storage/", ignoreCase = true) -> "TF 卡"
            else -> "内置存储"
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.elevated)
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        // Compact inline target storage volume picker popup
        if (showTargetPicker && targetOptions.isNotEmpty()) {
            Surface(
                shape = RoundedCornerShape(9.dp),
                color = DapColors.surface,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(8.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "选择下载与自动解压目标目录",
                            color = DapColors.gold,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Box(
                            modifier = Modifier
                                .defaultMinSize(minWidth = 44.dp, minHeight = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { showTargetPicker = false },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "收起",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                    targetOptions.forEachIndexed { idx, option ->
                        if (idx > 0) {
                            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                        }
                        val isSelected = option.path.trimEnd('/').equals(resolvedTargetDir.trimEnd('/'), ignoreCase = true)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .background(if (isSelected) DapColors.goldMuted else Color.Transparent)
                                .clickable {
                                    onSelectTargetDir(option.path)
                                    showTargetPicker = false
                                }
                                .padding(horizontal = 8.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            Icon(
                                imageVector = if (isSelected) {
                                    Icons.Rounded.CheckCircle
                                } else {
                                    Icons.Rounded.RadioButtonUnchecked
                                },
                                contentDescription = null,
                                tint = if (isSelected) DapColors.gold else DapColors.textMuted,
                                modifier = Modifier.size(15.dp),
                            )
                            Icon(
                                imageVector = if (option.isRemovable) Icons.Rounded.SdCard else Icons.Rounded.Folder,
                                contentDescription = null,
                                tint = if (option.isRemovable) DapColors.gold else DapColors.textSecondary,
                                modifier = Modifier.size(14.dp),
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        text = option.label,
                                        color = if (isSelected) DapColors.gold else DapColors.textPrimary,
                                        fontSize = 12.sp,
                                        fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Medium,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                    )
                                    if (!option.freeSpaceLabel.isNullOrBlank()) {
                                        Text(
                                            text = option.freeSpaceLabel,
                                            color = DapColors.textMuted,
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                            maxLines = 1,
                                        )
                                    }
                                }
                                Text(
                                    text = option.path,
                                    color = DapColors.textMuted,
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }
                }
            }
        }

        // Clickable target directory switcher bar
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable { showTargetPicker = !showTargetPicker }
                    .padding(horizontal = 2.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Storage,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(13.dp),
                )
                Text(
                    text = "保存至: $activeVolumeBadge $resolvedTargetDir",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    modifier = Modifier.weight(1f, fill = false),
                )
                Text(
                    text = if (showTargetPicker) "收起" else "切换",
                    color = DapColors.gold,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }

            if (selectedTrackCount > 0 || selectedArchiveGroupCount > 0) {
                Spacer(modifier = Modifier.width(6.dp))
                val summaryLabel = buildString {
                    if (selectedTrackCount > 0) {
                        append("分曲 $selectedTrackCount 首")
                    } else if (selectedArchiveGroupCount > 0) {
                        append("已选 $selectedArchiveGroupCount 组")
                    }
                    if (selectedBytes > 0L) {
                        append(" · ${formatBytesSize(selectedBytes)}")
                    }
                }
                Text(
                    text = summaryLabel,
                    color = DapColors.gold,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Medium,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val destLabel = if (activeVolumeBadge == "TF 卡") "TF 卡" else "本机盘"
            Button(
                onClick = onEnqueue,
                enabled = hasDownloadLink,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.bg,
                    disabledContainerColor = DapColors.surface,
                    disabledContentColor = DapColors.textMuted,
                ),
                shape = RoundedCornerShape(9.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.CloudDownload,
                    contentDescription = null,
                    modifier = Modifier.size(17.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = if (selectedTrackCount > 0) {
                        "SVIP 分曲下载 $selectedTrackCount 首并入 $destLabel"
                    } else {
                        "SVIP 高速下载并自动解压入 $destLabel"
                    },
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            OutlinedButton(
                onClick = onOpenDownloadsTab,
                border = BorderStroke(0.75.dp, DapColors.border),
                shape = RoundedCornerShape(9.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Download,
                    contentDescription = "查看下载队列",
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(17.dp),
                )
            }
        }
    }
}

// ============================================================================
// Pure Helpers: Multi-Volume Archive Grouper, Storage Target Builder & Specs
// ============================================================================

private fun buildArchiveGroups(files: List<BaiduShareFileEntry>): List<ArchiveFileGroup> {
    if (files.isEmpty()) return emptyList()

    val splitZipStems = HashSet<String>()
    val oldSplitRarStems = HashSet<String>()
    for (entry in files) {
        val name = entry.filename.trim()
        SPLIT_ZIP_VOL_RE.matchEntire(name)?.let { m ->
            splitZipStems += m.groupValues[1].trim().lowercase(Locale.US)
        }
        OLD_RAR_VOL_RE.matchEntire(name)?.let { m ->
            oldSplitRarStems += m.groupValues[1].trim().lowercase(Locale.US)
        }
    }

    data class GroupBucket(
        val key: String,
        val stemTitle: String,
        val formatHint: String,
        val members: MutableList<BaiduShareFileEntry> = ArrayList(),
    )

    val buckets = LinkedHashMap<String, GroupBucket>()

    for (entry in files) {
        val name = entry.filename.trim()
        val partRar = PART_RAR_RE.matchEntire(name)
        val numSplit = if (partRar == null) NUMERIC_SPLIT_RE.matchEntire(name) else null
        val splitZipVol = if (partRar == null && numSplit == null) SPLIT_ZIP_VOL_RE.matchEntire(name) else null
        val zipMain = if (partRar == null && numSplit == null && splitZipVol == null) ZIP_MAIN_RE.matchEntire(name) else null
        val oldRarVol = if (partRar == null && numSplit == null) OLD_RAR_VOL_RE.matchEntire(name) else null
        val rarMain = if (partRar == null && numSplit == null && oldRarVol == null) RAR_MAIN_RE.matchEntire(name) else null

        val (groupKey, stemDisplay, fmt) = when {
            partRar != null -> {
                val stem = partRar.groupValues[1].trim()
                Triple("part_rar:${stem.lowercase(Locale.US)}", stem, "RAR")
            }

            numSplit != null -> {
                val stem = numSplit.groupValues[1].trim()
                val hint = when {
                    name.contains(".7z.", ignoreCase = true) -> "7Z"
                    name.contains(".zip.", ignoreCase = true) -> "ZIP"
                    name.contains(".rar.", ignoreCase = true) -> "RAR"
                    else -> "SPLIT"
                }
                Triple("num_split:${stem.lowercase(Locale.US)}", stem, hint)
            }

            splitZipVol != null -> {
                val stem = splitZipVol.groupValues[1].trim()
                Triple("split_zip:${stem.lowercase(Locale.US)}", stem, "ZIP")
            }

            zipMain != null && zipMain.groupValues[1].trim().lowercase(Locale.US) in splitZipStems -> {
                val stem = zipMain.groupValues[1].trim()
                Triple("split_zip:${stem.lowercase(Locale.US)}", stem, "ZIP")
            }

            oldRarVol != null -> {
                val stem = oldRarVol.groupValues[1].trim()
                Triple("old_rar:${stem.lowercase(Locale.US)}", stem, "RAR")
            }

            rarMain != null && rarMain.groupValues[1].trim().lowercase(Locale.US) in oldSplitRarStems -> {
                val stem = rarMain.groupValues[1].trim()
                Triple("old_rar:${stem.lowercase(Locale.US)}", stem, "RAR")
            }

            else -> {
                val ext = entry.formatLabel.trim().uppercase(Locale.US).ifBlank {
                    name.substringAfterLast('.', "").uppercase(Locale.US).ifBlank {
                        if (entry.isArchive) "ARCHIVE" else "FILE"
                    }
                }
                Triple("single:${entry.fsId}", name, ext)
            }
        }

        val bucket = buckets.getOrPut(groupKey) {
            GroupBucket(key = groupKey, stemTitle = stemDisplay, formatHint = fmt)
        }
        bucket.members += entry
    }

    return buckets.values.map { bucket ->
        val sortedMembers = if (bucket.members.size > 1) {
            bucket.members.sortedBy { it.filename.lowercase(Locale.US) }
        } else {
            bucket.members.toList()
        }
        val isMulti = sortedMembers.size > 1
        ArchiveFileGroup(
            key = bucket.key,
            displayTitle = if (isMulti) {
                "${bucket.stemTitle} (分卷包 · 共 ${sortedMembers.size} 卷)"
            } else {
                sortedMembers.first().filename
            },
            entries = sortedMembers,
            fsIds = sortedMembers.map { it.fsId },
            totalBytes = sortedMembers.sumOf { it.size },
            isMultiVolume = isMulti,
            formatBadge = bucket.formatHint,
        )
    }
}

private fun formatVolumeCapacityPrefix(totalBytes: Long): String {
    if (totalBytes <= 0L) return ""
    val tbDecimal = totalBytes / 1_000_000_000_000.0
    if (tbDecimal >= 0.88) {
        return when {
            tbDecimal >= 1.75 -> "2TB "
            tbDecimal <= 1.25 -> "1TB "
            else -> String.format(Locale.US, "%.1fTB ", tbDecimal)
        }
    }
    val gbDecimal = totalBytes / 1_000_000_000.0
    return when {
        gbDecimal >= 460 -> "512GB "
        gbDecimal >= 220 -> "256GB "
        gbDecimal >= 110 -> "128GB "
        gbDecimal >= 55 -> "64GB "
        gbDecimal >= 28 -> "32GB "
        else -> "${(totalBytes / (1024L * 1024L * 1024L)).coerceAtLeast(1L)}GB "
    }
}

private fun buildStorageTargetOptions(
    volumes: List<DualStorageVolume>,
    extraDirs: List<String>,
    currentDefaultDir: String,
): List<StorageTargetOption> {
    val options = ArrayList<StorageTargetOption>()
    val seenPaths = HashSet<String>()

    fun addOption(
        label: String,
        path: String,
        freeBytes: Long = 0L,
        isRemovable: Boolean = false,
    ) {
        val cleaned = path.trim().trimEnd('/')
        if (cleaned.isEmpty()) return
        if (!seenPaths.add(cleaned.lowercase(Locale.US))) return
        val freeLabel = if (freeBytes > 0L) "剩余 ${formatBytesSize(freeBytes)}" else null
        options += StorageTargetOption(
            label = label,
            path = cleaned,
            freeSpaceLabel = freeLabel,
            isRemovable = isRemovable,
        )
    }

    val sortedVolumes = volumes
        .filter { it.writable }
        .sortedByDescending { it.removable || it.kind.equals("sdCard", ignoreCase = true) }

    for (vol in sortedVolumes) {
        val root = vol.rootPath.trim().trimEnd('/')
        if (root.isEmpty()) continue
        val isSd = vol.removable || vol.kind.equals("sdCard", ignoreCase = true)
        val capPrefix = formatVolumeCapacityPrefix(vol.totalBytes)
        val baseTitle = if (isSd) "${capPrefix}MicroSD" else "内置存储"
        val primaryMusic = vol.musicPath.trim().trimEnd('/').ifBlank { "$root/Music" }
        val primarySuffix = primaryMusic.removePrefix(root).ifBlank { "/Music" }
        addOption(
            label = "$baseTitle $primarySuffix",
            path = primaryMusic,
            freeBytes = vol.freeBytes,
            isRemovable = isSd,
        )
        addOption(
            label = "$baseTitle /CD分轨",
            path = "$root/CD分轨",
            freeBytes = vol.freeBytes,
            isRemovable = isSd,
        )
    }

    for (extra in extraDirs) {
        val cleaned = extra.trim().trimEnd('/')
        if (cleaned.isEmpty()) continue
        val isSd = !cleaned.startsWith("/storage/emulated", ignoreCase = true) &&
            cleaned.startsWith("/storage/", ignoreCase = true)
        val tail = cleaned.substringAfterLast('/', cleaned)
        addOption(
            label = if (isSd) "TF 卡 /$tail" else "自定义 /$tail",
            path = cleaned,
            isRemovable = isSd,
        )
    }

    if (options.isEmpty()) {
        if (currentDefaultDir.isNotBlank()) {
            val isSd = !currentDefaultDir.startsWith("/storage/emulated", ignoreCase = true) &&
                currentDefaultDir.startsWith("/storage/", ignoreCase = true)
            addOption(
                label = if (isSd) "TF 卡当前目录" else "当前默认目录",
                path = currentDefaultDir,
                isRemovable = isSd,
            )
        }
        addOption(label = "内置存储 /Music", path = "/storage/emulated/0/Music", isRemovable = false)
        addOption(label = "内置存储 /CD分轨", path = "/storage/emulated/0/CD分轨", isRemovable = false)
    }

    return options
}

private fun formatLocalSpecSummary(la: LocalAlbum): String {
    val sr = la.sampleRate
    val bd = la.bitDepth
    val upper = la.formatBadge.trim().uppercase(Locale.US)
    if (sr >= 2_800_000 || bd == 1 || upper.contains("DSD") || upper == "DSF" || upper == "DFF") {
        return when {
            sr >= 22_000_000 || upper.contains("DSD512") -> "DSD512"
            sr >= 11_000_000 || upper.contains("DSD256") -> "DSD256"
            sr >= 5_600_000 || upper.contains("DSD128") -> "DSD128"
            else -> "DSD64"
        }
    }
    if (bd > 0 && sr > 0) {
        val khz = if (sr % 1000 == 0) {
            "${sr / 1000}kHz"
        } else {
            String.format(Locale.US, "%.1fkHz", sr / 1000.0)
        }
        return "${bd}bit/$khz"
    }
    return la.formatBadge.ifBlank { "无损" }
}

private fun formatOwnedDigestSpecSummary(digest: OwnedAlbumDigest): String {
    val sr = digest.sampleRate
    val bd = digest.bitDepth
    val upper = digest.formatBadge.trim().uppercase(Locale.US)
    val tierUpper = digest.resTier.trim().uppercase(Locale.US)
    if (sr >= 2_800_000 || bd == 1 || upper.contains("DSD") || upper == "DSF" || upper == "DFF" || tierUpper.contains("DSD")) {
        return when {
            sr >= 22_000_000 || upper.contains("DSD512") -> "DSD512"
            sr >= 11_000_000 || upper.contains("DSD256") -> "DSD256"
            sr >= 5_600_000 || upper.contains("DSD128") -> "DSD128"
            else -> "DSD64"
        }
    }
    if (bd > 0 && sr > 0) {
        val khz = if (sr % 1000 == 0) {
            "${sr / 1000}kHz"
        } else {
            String.format(Locale.US, "%.1fkHz", sr / 1000.0)
        }
        return "${bd}bit/$khz"
    }
    return digest.formatBadge.ifBlank { digest.resTier.ifBlank { "无损" } }
}

private fun normalizeWorkKeyForMatch(rawWorkKey: String): String {
    val trimmed = rawWorkKey.trim()
    if (trimmed.isEmpty()) return ""
    val sep = trimmed.indexOf("::")
    return if (sep >= 0) {
        val artistPart = normalizeCjkAlbumMatchKey(trimmed.substring(0, sep))
        val titlePart = normalizeCjkAlbumMatchKey(trimmed.substring(sep + 2))
        if (artistPart.isNotEmpty() && titlePart.isNotEmpty()) "$artistPart::$titlePart" else titlePart
    } else {
        normalizeCjkAlbumMatchKey(trimmed)
    }
}

private fun findMatchingOwnedDigest(
    detail: AlbumDetail,
    snapshotLocalMatch: LocalAlbum?,
    ownedDigests: List<OwnedAlbumDigest>,
): OwnedAlbumDigest? {
    if (ownedDigests.isEmpty()) return null

    if (snapshotLocalMatch != null) {
        ownedDigests.firstOrNull { it.albumId == snapshotLocalMatch.id }?.let { return it }
    }

    val (detailArtistRaw, detailTitleRaw) = splitArtistAndAlbumTitle(detail.title, detail.artist)
    val detailTitleKey = normalizeCjkAlbumMatchKey(detailTitleRaw)
    val detailRawTitleKey = normalizeCjkAlbumMatchKey(detail.title)
    val detailArtistKey = normalizeCjkAlbumMatchKey(detailArtistRaw)
    val detailArtistTitleKey = if (detailArtistKey.isNotEmpty() && detailTitleKey.isNotEmpty()) {
        "$detailArtistKey::$detailTitleKey"
    } else {
        ""
    }
    val detailArtistConcatKey = if (detailArtistKey.isNotEmpty() && detailTitleKey.isNotEmpty()) {
        "$detailArtistKey$detailTitleKey"
    } else {
        ""
    }
    val snapshotWorkKeyNorm = normalizeWorkKeyForMatch(snapshotLocalMatch?.workKey.orEmpty())

    var bestMatch: OwnedAlbumDigest? = null
    var bestScore = -1
    var bestDigestSpecScore = Long.MIN_VALUE

    for (digest in ownedDigests) {
        val digestWorkKeyNorm = normalizeWorkKeyForMatch(digest.workKey)
        val (dArtistRaw, dTitleRaw) = splitArtistAndAlbumTitle(digest.title, digest.artist)
        val dTitleKey = normalizeCjkAlbumMatchKey(dTitleRaw)
        val dRawTitleKey = normalizeCjkAlbumMatchKey(digest.title)
        val dArtistKey = normalizeCjkAlbumMatchKey(dArtistRaw)
        val dArtistTitleKey = if (dArtistKey.isNotEmpty() && dTitleKey.isNotEmpty()) {
            "$dArtistKey::$dTitleKey"
        } else {
            ""
        }
        val dArtistConcatKey = if (dArtistKey.isNotEmpty() && dTitleKey.isNotEmpty()) {
            "$dArtistKey$dTitleKey"
        } else {
            ""
        }

        val matched = when {
            snapshotWorkKeyNorm.isNotEmpty() && digestWorkKeyNorm.isNotEmpty() &&
                snapshotWorkKeyNorm == digestWorkKeyNorm -> true
            detailArtistTitleKey.isNotEmpty() && digestWorkKeyNorm.isNotEmpty() &&
                detailArtistTitleKey == digestWorkKeyNorm -> true
            detailTitleKey.isNotEmpty() && !DETAIL_YEAR_4_DIGIT_RE.matches(detailTitleKey) &&
                digestWorkKeyNorm.isNotEmpty() && detailTitleKey == digestWorkKeyNorm -> true
            detailArtistTitleKey.isNotEmpty() && detailArtistTitleKey == dArtistTitleKey -> true
            detailArtistConcatKey.isNotEmpty() && detailArtistConcatKey == dArtistConcatKey -> true
            detailTitleKey.isNotEmpty() && !DETAIL_YEAR_4_DIGIT_RE.matches(detailTitleKey) &&
                (detailTitleKey == dTitleKey || detailTitleKey == dRawTitleKey) &&
                (
                    detailArtistKey.isEmpty() ||
                        dArtistKey.isEmpty() ||
                        dArtistRaw == "未知艺人" ||
                        dArtistRaw == "群星" ||
                        detailArtistRaw == "群星" ||
                        dArtistKey.contains(detailArtistKey) ||
                        detailArtistKey.contains(dArtistKey)
                ) -> true
            detailRawTitleKey.isNotEmpty() && !DETAIL_YEAR_4_DIGIT_RE.matches(detailRawTitleKey) &&
                detailRawTitleKey == dRawTitleKey &&
                (
                    detailArtistKey.isEmpty() ||
                        dArtistKey.isEmpty() ||
                        dArtistKey.contains(detailArtistKey) ||
                        detailArtistKey.contains(dArtistKey)
                ) -> true
            else -> false
        }

        if (matched) {
            val score = computeCatalogSpecScore(
                badge = digest.formatBadge,
                sampleRate = digest.sampleRate,
                bitDepth = digest.bitDepth,
                isHires = false,
            )
            if (bestMatch == null || score > bestScore || (score == bestScore && digest.specScore > bestDigestSpecScore)) {
                bestMatch = digest
                bestScore = score
                bestDigestSpecScore = digest.specScore
            }
        }
    }

    return bestMatch
}

private fun resolveLiveLocalOwnership(
    detail: AlbumDetail,
    snapshotLocalMatch: LocalAlbum?,
    ownedDigests: List<OwnedAlbumDigest>,
    hadOwnedDigests: Boolean,
): LiveLocalOwnership {
    val onlineScore = computeCatalogSpecScore(
        badge = detail.formatSpec,
        sampleRate = 0,
        bitDepth = 0,
        isHires = detail.formatSpec.contains("hi-res", ignoreCase = true),
    )

    if (ownedDigests.isNotEmpty()) {
        val digest = findMatchingOwnedDigest(detail, snapshotLocalMatch, ownedDigests)
            ?: return LiveLocalOwnership(
                owned = false,
                upgradeable = false,
                localAlbumId = null,
                localSpecSummary = "",
                trackCount = 0,
            )
        val aliveSnapshot = snapshotLocalMatch?.takeIf { it.id == digest.albumId }
        val localSpec = if (aliveSnapshot != null) {
            formatLocalSpecSummary(aliveSnapshot)
        } else {
            formatOwnedDigestSpecSummary(digest)
        }
        val localScore = computeCatalogSpecScore(
            badge = digest.formatBadge,
            sampleRate = digest.sampleRate,
            bitDepth = digest.bitDepth,
            isHires = false,
        )
        val upgradeable = if (localScore > 0 && onlineScore > 0) {
            onlineScore > localScore + 40
        } else {
            detail.upgradeAvailable
        }
        return LiveLocalOwnership(
            owned = true,
            upgradeable = upgradeable,
            localAlbumId = digest.albumId,
            localSpecSummary = localSpec,
            trackCount = aliveSnapshot?.trackCount ?: 0,
        )
    }

    if (hadOwnedDigests) {
        return LiveLocalOwnership(
            owned = false,
            upgradeable = false,
            localAlbumId = null,
            localSpecSummary = "",
            trackCount = 0,
        )
    }

    if (snapshotLocalMatch != null) {
        val localSpec = formatLocalSpecSummary(snapshotLocalMatch)
        val localScore = computeCatalogSpecScore(
            badge = snapshotLocalMatch.formatBadge,
            sampleRate = snapshotLocalMatch.sampleRate,
            bitDepth = snapshotLocalMatch.bitDepth,
            isHires = false,
        )
        val upgradeable = if (localScore > 0 && onlineScore > 0) {
            onlineScore > localScore + 40
        } else {
            detail.upgradeAvailable
        }
        return LiveLocalOwnership(
            owned = true,
            upgradeable = upgradeable,
            localAlbumId = snapshotLocalMatch.id,
            localSpecSummary = localSpec,
            trackCount = snapshotLocalMatch.trackCount,
        )
    }

    return LiveLocalOwnership(
        owned = false,
        upgradeable = false,
        localAlbumId = null,
        localSpecSummary = "",
        trackCount = 0,
    )
}

private fun extractTracklist(detail: AlbumDetail): List<String> {
    if (detail.tracklist.isNotEmpty()) {
        return detail.tracklist.map { it.trim() }.filter { it.isNotEmpty() }
    }
    if (detail.descriptionText.isBlank()) return emptyList()
    val parsed = ArrayList<String>()
    val seen = HashSet<String>()
    for (raw in detail.descriptionText.lineSequence()) {
        val line = raw.trim()
        if (line.isEmpty() || line.length > 140) continue
        val match = NUMBERED_TRACK_RE.matchEntire(line) ?: continue
        val cleaned = match.groupValues[1].trim().replace(TRAILING_DURATION_RE, "").trim()
        if (cleaned.length < 2 || META_KEY_PREFIX_RE.containsMatchIn(cleaned)) continue
        if (seen.add(cleaned.lowercase(Locale.US))) {
            parsed.add(cleaned)
        }
    }
    return if (parsed.size >= 2) parsed else emptyList()
}
