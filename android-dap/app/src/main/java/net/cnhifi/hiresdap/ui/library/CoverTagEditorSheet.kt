package net.cnhifi.hiresdap.ui.library

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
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
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.AutoFixHigh
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.CoverManagerUiState
import net.cnhifi.hiresdap.state.LocalAlbum
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.state.OnlineCoverCandidate
import net.cnhifi.hiresdap.state.TagFilenameNormPreview
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.io.File
import java.util.Locale

private const val MIN_VALID_COVER_BYTES = 1024L
private const val MAX_RAW_COVER_BYTES = 15L * 1024L * 1024L
private const val PICKED_COVER_STAGING_FILENAME = "picked_cover_staging.jpg"
private const val PICKED_COVER_PREFIX = "picked_cover_"
private const val PICKED_COVER_SUFFIX = ".jpg"

private enum class ReadOnlyStreamKind(val label: String) {
    DFF(".dff (DSDIFF)"),
    SACD_ISO("SACD .iso"),
    BOTH(".dff / SACD .iso"),
}

/**
 * Dual-Mode Tag & Cover Sheet:
 * 1. Dedicated Single-Track Tag Editor (`state.targetTrack != null`):
 *    Edits track `Title`, `Artist`, `Album`, `Disc #`, `Track #` with strict non-blank validation
 *    on `title` & `artist`, displaying read-only source file path and audio format badges.
 * 2. Album Cover & Audio Tag / Folder Editor (`state.targetTrack == null`):
 *    4-source concurrent online cover search (3x3 grid), local gallery image picker
 *    (`ActivityResultContracts.GetContent()`), embedded track cover extraction, `.dff` / SACD `.iso`
 *    read-only container guidance (`cover.jpg` folder persistence), and strict `title` + `artist`
 *    album metadata validation.
 *
 * Strictly opaque flat surfaces (zero hardware blur passes), zero idle CPU when closed.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CoverTagEditorSheet(
    viewModel: AppViewModel,
) {
    val context = LocalContext.current
    val isOpen by remember(viewModel) {
        viewModel.coverManagerState
            .map { it.open && (it.album != null || it.targetTrack != null) }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)
    val isApplying by remember(viewModel) {
        viewModel.coverManagerState
            .map { it.applying }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)

    LaunchedEffect(isOpen, isApplying) {
        if (!isOpen && !isApplying) {
            withContext(Dispatchers.IO) {
                cleanupPickedCoverCacheFiles(context.cacheDir)
            }
        }
    }
    if (!isOpen) return

    val state by viewModel.coverManagerState.collectAsStateWithLifecycle()
    val targetTrack = state.targetTrack
    if (!state.open || (state.album == null && targetTrack == null)) return

    val parentLookupAlbumId = if (state.album == null) targetTrack?.albumId else null
    val resolvedParentAlbum by remember(viewModel, parentLookupAlbumId) {
        viewModel.libraryState
            .map { lib ->
                if (parentLookupAlbumId.isNullOrBlank()) {
                    null
                } else {
                    lib.albums.firstOrNull { it.id == parentLookupAlbumId }
                }
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = null)

    val effectiveAlbum = state.album ?: resolvedParentAlbum

    val knownAlbumTracks by remember(viewModel, effectiveAlbum?.id) {
        viewModel.libraryState
            .map { lib ->
                val albumId = effectiveAlbum?.id
                if (!albumId.isNullOrBlank() && lib.selectedAlbum?.id == albumId) {
                    lib.selectedAlbumTracks
                } else {
                    emptyList()
                }
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = emptyList())

    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    ModalBottomSheet(
        onDismissRequest = {
            if (!state.applying) viewModel.closeCoverManager()
        },
        sheetState = sheetState,
        containerColor = DapColors.surface,
        contentColor = DapColors.textPrimary,
        scrimColor = DapColors.bg.copy(alpha = 0.78f),
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 6.dp, bottom = 2.dp)
                    .width(36.dp)
                    .height(4.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(DapColors.border),
            )
        },
    ) {
        if (targetTrack != null) {
            SingleTrackTagEditorSheetContent(
                track = targetTrack,
                parentAlbum = effectiveAlbum,
                applying = state.applying,
                error = state.error,
                onDismiss = viewModel::closeCoverManager,
                onSaveTrackMeta = { trackId, title, artist, albumTitle, trackNo, discNo ->
                    viewModel.updateLocalTrackMeta(
                        trackId = trackId,
                        title = title,
                        artist = artist,
                        albumTitle = albumTitle,
                        trackNo = trackNo,
                        discNo = discNo,
                    )
                },
            )
        } else if (effectiveAlbum != null) {
            CoverTagEditorSheetContent(
                state = state.copy(album = effectiveAlbum),
                knownAlbumTracks = knownAlbumTracks,
                onDismiss = viewModel::closeCoverManager,
                onSearchCovers = viewModel::searchOnlineCovers,
                onApplyCover = viewModel::applyAlbumCover,
                onApplyLocalCoverFile = viewModel::applyLocalCoverFile,
                onExtractEmbeddedCover = viewModel::extractEmbeddedCover,
                onSaveMetadata = viewModel::updateAlbumMetadata,
                onPreviewNorm = viewModel::previewTagFilenameNorm,
                onApplyNorm = viewModel::applyTagFilenameNorm,
                onNotifyError = { msg -> viewModel.pushToast(msg, ToastTone.ERROR) },
            )
        }
    }
}

@Composable
private fun SingleTrackTagEditorSheetContent(
    track: LocalTrack,
    parentAlbum: LocalAlbum?,
    applying: Boolean,
    error: String?,
    onDismiss: () -> Unit,
    onSaveTrackMeta: (
        trackId: String,
        title: String,
        artist: String,
        albumTitle: String,
        trackNo: Int,
        discNo: Int,
    ) -> Unit,
) {
    var titleInput by remember(track.id) { mutableStateOf(track.title) }
    var artistInput by remember(track.id) {
        mutableStateOf(track.artist.ifBlank { parentAlbum?.artist.orEmpty() })
    }
    var albumTitleInput by remember(track.id, parentAlbum?.id) {
        mutableStateOf(parentAlbum?.title.orEmpty())
    }
    var discNoInput by remember(track.id) {
        mutableStateOf(track.discNo.coerceAtLeast(1).toString())
    }
    var trackNoInput by remember(track.id) {
        mutableStateOf(track.trackNo.coerceAtLeast(1).toString())
    }

    val cleanTitle = titleInput.trim()
    val cleanArtist = artistInput.trim()
    val cleanAlbumTitle = albumTitleInput.trim()
    val parsedDiscNo = discNoInput.trim().toIntOrNull()?.takeIf { it in 1..999 }
    val parsedTrackNo = trackNoInput.trim().toIntOrNull()?.takeIf { it in 1..9999 }
    val canSave = cleanTitle.isNotEmpty() &&
        cleanArtist.isNotEmpty() &&
        parsedDiscNo != null &&
        parsedTrackNo != null &&
        !applying

    val containerLabel = remember(track.id, track.format, track.filePath, track.cuePath) {
        resolveTrackContainerLabel(track)
    }
    val isReadOnlyTrackStream = remember(track.filePath, track.format) {
        isReadOnlyStreamTrack(track)
    }
    val isVirtualCueSlice = remember(track.cuePath, track.filePath) {
        !track.cuePath.isNullOrBlank() && !track.filePath.startsWith("sacd-iso://", ignoreCase = true)
    }

    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.90f).coerceIn(340.dp, 760.dp)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .heightIn(max = maxSheetHeight)
            .padding(bottom = 8.dp),
    ) {
        // Compact 375dp Header (>= 44dp close target)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            AlbumThumbImage(
                pathOrUrl = track.coverPath ?: parentAlbum?.coverPath,
                sizeDp = 42.dp,
                cornerRadius = 7.dp,
                cacheBust = parentAlbum?.coverUpdatedAt ?: 0L,
                contentDescription = track.title,
            )
            Column(modifier = Modifier.weight(1f)) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = "单曲标签编辑",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                    SpecBadgePill(
                        text = containerLabel,
                        tone = BadgeTone.GOLD,
                        compact = true,
                    )
                }
                Text(
                    text = "${track.title.ifBlank { "未命名音轨" }} · ${track.artist.ifBlank { parentAlbum?.artist ?: "未知艺人" }}",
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
                    .clickable(enabled = !applying, onClick = onDismiss),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "关闭单曲标签编辑",
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (!error.isNullOrBlank()) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.dangerMuted,
                    border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.4f)),
                ) {
                    Text(
                        text = error,
                        color = DapColors.danger,
                        fontSize = 11.sp,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                    )
                }
            }

            // Read-Only Source File Path & Spec Summary Card
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(9.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.borderSubtle),
            ) {
                Column(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    val trackSpecLine = buildList {
                        add(formatAudioSpecShort(track.sampleRate, track.bitDepth, track.format))
                        add(containerLabel)
                        if (track.durationSecs > 0.0) {
                            add("${track.channels.coerceAtLeast(1)}ch · ${formatDurationClock(track.durationSecs)}")
                        }
                    }.distinct().joinToString(" · ")
                    Text(
                        text = trackSpecLine,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Medium,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )

                    Row(
                        verticalAlignment = Alignment.Top,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.MusicNote,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier
                                .padding(top = 1.dp)
                                .size(14.dp),
                        )
                        Text(
                            text = track.filePath,
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }

                    if (!track.cuePath.isNullOrBlank() && !track.cuePath.startsWith("sacd-iso://", ignoreCase = true)) {
                        Text(
                            text = "CUE 索引: ${track.cuePath}",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            if (isReadOnlyTrackStream || isVirtualCueSlice) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.amberMuted,
                    border = BorderStroke(0.75.dp, DapColors.amber.copy(alpha = 0.42f)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Info,
                            contentDescription = null,
                            tint = DapColors.amber,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = "仅更新本地曲库索引，不修改整轨源文件",
                            color = DapColors.amber,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                        )
                    }
                }
            }

            // Track Title (Required)
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "曲目标题 (Title) *",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                CompactInputBox(
                    value = titleInput,
                    onValueChange = { titleInput = it },
                    placeholder = "输入曲目标题（必填）",
                    imeAction = ImeAction.Next,
                    enabled = !applying,
                )
            }

            // Artist (Required)
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "艺人 (Artist) *",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                CompactInputBox(
                    value = artistInput,
                    onValueChange = { artistInput = it },
                    placeholder = "输入艺人或演奏家名称（必填）",
                    imeAction = ImeAction.Next,
                    enabled = !applying,
                )
            }

            // Album Title
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "所属专辑 (Album)",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                CompactInputBox(
                    value = albumTitleInput,
                    onValueChange = { albumTitleInput = it },
                    placeholder = "输入所属专辑名称",
                    imeAction = ImeAction.Next,
                    enabled = !applying,
                )
            }

            // Disc # & Track # Row
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Text(
                        text = "碟号 (Disc #)",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    CompactInputBox(
                        value = discNoInput,
                        onValueChange = { raw ->
                            discNoInput = raw.filter(Char::isDigit).take(3)
                        },
                        placeholder = "1",
                        imeAction = ImeAction.Next,
                        keyboardType = KeyboardType.Number,
                        enabled = !applying,
                    )
                }

                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Text(
                        text = "轨号 (Track #)",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                    )
                    CompactInputBox(
                        value = trackNoInput,
                        onValueChange = { raw ->
                            trackNoInput = raw.filter(Char::isDigit).take(4)
                        },
                        placeholder = "1",
                        imeAction = ImeAction.Done,
                        onImeAction = {
                            if (canSave) {
                                onSaveTrackMeta(
                                    track.id,
                                    cleanTitle,
                                    cleanArtist,
                                    cleanAlbumTitle,
                                    parsedTrackNo,
                                    parsedDiscNo,
                                )
                            }
                        },
                        keyboardType = KeyboardType.Number,
                        enabled = !applying,
                    )
                }
            }

            if (cleanTitle.isEmpty() || cleanArtist.isEmpty() || parsedDiscNo == null || parsedTrackNo == null) {
                Text(
                    text = when {
                        cleanTitle.isEmpty() || cleanArtist.isEmpty() -> "曲目标题与艺人均不能为空"
                        else -> "碟号与轨号须为大于 0 的整数"
                    },
                    color = DapColors.amber,
                    fontSize = 11.sp,
                )
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(enabled = canSave) {
                        if (parsedTrackNo != null && parsedDiscNo != null) {
                            onSaveTrackMeta(
                                track.id,
                                cleanTitle,
                                cleanArtist,
                                cleanAlbumTitle,
                                parsedTrackNo,
                                parsedDiscNo,
                            )
                        }
                    },
                shape = RoundedCornerShape(10.dp),
                color = if (canSave) DapColors.gold else DapColors.elevated,
                border = if (canSave) null else BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.Center,
                ) {
                    if (applying) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = "正在保存单曲标签...",
                            color = DapColors.textSecondary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    } else {
                        Text(
                            text = "保存单曲标签",
                            color = if (canSave) DapColors.bg else DapColors.textMuted,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}

@Composable
fun CoverTagEditorSheetContent(
    state: CoverManagerUiState,
    onDismiss: () -> Unit,
    onSearchCovers: (query: String, artist: String) -> Unit,
    onApplyCover: (albumId: String, candidate: OnlineCoverCandidate, writeToFolder: Boolean, embedTracks: Boolean) -> Unit,
    onSaveMetadata: (
        albumId: String,
        title: String,
        artist: String,
        renameFolder: Boolean,
        newFolderName: String?,
        updateEmbeddedTags: Boolean,
    ) -> Unit,
    knownAlbumTracks: List<LocalTrack> = emptyList(),
    onApplyLocalCoverFile: (albumId: String, filePath: String, writeToFolder: Boolean, embedTracks: Boolean) -> Unit = { _, _, _, _ -> },
    onExtractEmbeddedCover: (albumId: String) -> Unit = {},
    onPreviewNorm: (albumId: String, direction: String, template: String) -> Unit = { _, _, _ -> },
    onApplyNorm: (albumId: String, direction: String, template: String) -> Unit = { _, _, _ -> },
    onNotifyError: (String) -> Unit = {},
) {
    val album = state.album ?: return
    val context = LocalContext.current
    val coroutineScope = rememberCoroutineScope()

    var activeTab by remember(album.id) { mutableIntStateOf(0) } // 0 = 4-source & local cover, 1 = audio tags
    var searchInput by remember(album.id) { mutableStateOf(state.query.ifBlank { "${album.artist} ${album.title}".trim() }) }
    var selectedCandidateId by remember(album.id) { mutableStateOf<String?>(null) }
    var writeToFolder by remember(album.id) { mutableStateOf(true) }
    var embedTracks by remember(album.id) { mutableStateOf(true) }
    var copyingLocalCover by remember(album.id) { mutableStateOf(false) }
    var pendingLocalCoverCleanup by remember(album.id) { mutableStateOf(false) }
    var prevApplying by remember(album.id) { mutableStateOf(state.applying) }

    LaunchedEffect(state.applying) {
        if (prevApplying && !state.applying && pendingLocalCoverCleanup) {
            pendingLocalCoverCleanup = false
            withContext(Dispatchers.IO) {
                cleanupPickedCoverCacheFiles(context.cacheDir)
            }
        }
        prevApplying = state.applying
    }

    var titleInput by remember(album.id) { mutableStateOf(album.title) }
    var artistInput by remember(album.id) { mutableStateOf(album.artist) }
    var updateEmbeddedTags by remember(album.id) { mutableStateOf(true) }
    var renameFolder by remember(album.id) { mutableStateOf(false) }
    var newFolderName by remember(album.id) {
        mutableStateOf(
            album.folderPath.trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\'),
        )
    }

    var readOnlyStreamKind by remember(album.id) {
        mutableStateOf(detectReadOnlyStreamFromMetadata(album, knownAlbumTracks))
    }

    LaunchedEffect(album.id, album.folderPath, album.formatBadge, knownAlbumTracks) {
        val immediate = detectReadOnlyStreamFromMetadata(album, knownAlbumTracks)
        if (immediate != null) {
            readOnlyStreamKind = immediate
        } else if (album.folderPath.isNotBlank()) {
            val probed = withContext(Dispatchers.IO) {
                probeFolderReadOnlyStreamKind(album.folderPath)
            }
            readOnlyStreamKind = probed
        }
    }

    val isReadOnlyStreamAlbum = readOnlyStreamKind != null
    val effectiveWriteToFolder = if (isReadOnlyStreamAlbum) true else writeToFolder
    val effectiveEmbedTracks = if (isReadOnlyStreamAlbum) false else embedTracks

    val currentAlbumId by rememberUpdatedState(album.id)
    val currentWriteToFolder by rememberUpdatedState(effectiveWriteToFolder)
    val currentEmbedTracks by rememberUpdatedState(effectiveEmbedTracks)
    val currentOnApplyLocalCoverFile by rememberUpdatedState(onApplyLocalCoverFile)
    val currentOnNotifyError by rememberUpdatedState(onNotifyError)

    val localImagePickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent(),
    ) { pickedUri: Uri? ->
        if (pickedUri == null) return@rememberLauncherForActivityResult
        coroutineScope.launch {
            copyingLocalCover = true
            val cachedFile = withContext(Dispatchers.IO) {
                copyPickedCoverUriToCache(context, pickedUri)
            }
            copyingLocalCover = false
            if (cachedFile != null) {
                pendingLocalCoverCleanup = true
                currentOnApplyLocalCoverFile(
                    currentAlbumId,
                    cachedFile.absolutePath,
                    currentWriteToFolder,
                    currentEmbedTracks,
                )
            } else {
                currentOnNotifyError("读取本地图片失败，请选择有效的 JPG / PNG / WebP 图片")
            }
        }
    }

    // Auto-select first candidate whenever fresh search results arrive
    LaunchedEffect(state.candidates) {
        val first = state.candidates.firstOrNull()
        if (first != null && state.candidates.none { it.id == selectedCandidateId }) {
            selectedCandidateId = first.id
        } else if (first == null) {
            selectedCandidateId = null
        }
    }

    val selectedCandidate = remember(state.candidates, selectedCandidateId) {
        state.candidates.firstOrNull { it.id == selectedCandidateId }
    }

    val isBusy = state.applying || copyingLocalCover
    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.90f).coerceIn(340.dp, 760.dp)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .heightIn(max = maxSheetHeight)
            .padding(bottom = 8.dp),
    ) {
        // Compact 375dp Header: current album preview + >= 44dp close button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            AlbumThumbImage(
                pathOrUrl = album.coverPath,
                sizeDp = 42.dp,
                cornerRadius = 7.dp,
                cacheBust = album.coverUpdatedAt,
                contentDescription = album.title,
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "封面与标签编辑",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
                Text(
                    text = "${album.title} · ${album.artist.ifBlank { "未知艺人" }}",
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
                    .clickable(enabled = !isBusy, onClick = onDismiss),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "关闭封面标签编辑器",
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        // 3-Segment Mode Bar (>= 44dp touch targets, clean fit on 375dp)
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
            SheetSegmentPill(
                label = "封面图",
                icon = Icons.Rounded.Image,
                selected = activeTab == 0,
                onClick = { activeTab = 0 },
                modifier = Modifier.weight(1f),
            )
            SheetSegmentPill(
                label = "专辑标签",
                icon = Icons.Rounded.Edit,
                selected = activeTab == 1,
                onClick = { activeTab = 1 },
                modifier = Modifier.weight(1f),
            )
            SheetSegmentPill(
                label = "规范化",
                icon = Icons.Rounded.AutoFixHigh,
                selected = activeTab == 2,
                onClick = { activeTab = 2 },
                modifier = Modifier.weight(1f),
            )
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        if (activeTab == 0) {
            CoverSearchTabBody(
                album = album,
                state = state,
                copyingLocalCover = copyingLocalCover,
                readOnlyStreamKind = readOnlyStreamKind,
                searchInput = searchInput,
                onSearchInputChange = { searchInput = it },
                onTriggerSearch = { onSearchCovers(searchInput.trim(), album.artist) },
                onPickLocalImage = {
                    if (!isBusy) {
                        runCatching { localImagePickerLauncher.launch("image/*") }
                            .onFailure { onNotifyError("无法打开系统图片选择器") }
                    }
                },
                onExtractEmbedded = {
                    if (!isBusy) {
                        onExtractEmbeddedCover(album.id)
                    }
                },
                selectedCandidateId = selectedCandidateId,
                onSelectCandidate = { selectedCandidateId = it.id },
                writeToFolder = effectiveWriteToFolder,
                onToggleWriteToFolder = {
                    if (!isReadOnlyStreamAlbum) {
                        writeToFolder = !writeToFolder
                    }
                },
                embedTracks = effectiveEmbedTracks,
                onToggleEmbedTracks = {
                    if (!isReadOnlyStreamAlbum) {
                        embedTracks = !embedTracks
                    }
                },
                selectedCandidate = selectedCandidate,
                onApply = {
                    val chosen = selectedCandidate ?: return@CoverSearchTabBody
                    onApplyCover(album.id, chosen, effectiveWriteToFolder, effectiveEmbedTracks)
                },
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false),
            )
        } else if (activeTab == 1) {
            AudioTagEditorTabBody(
                album = album,
                applying = state.applying,
                error = state.error,
                readOnlyStreamKind = readOnlyStreamKind,
                titleInput = titleInput,
                onTitleChange = { titleInput = it },
                artistInput = artistInput,
                onArtistChange = { artistInput = it },
                updateEmbeddedTags = if (isReadOnlyStreamAlbum) false else updateEmbeddedTags,
                onToggleUpdateEmbeddedTags = {
                    if (!isReadOnlyStreamAlbum) {
                        updateEmbeddedTags = !updateEmbeddedTags
                    }
                },
                renameFolder = renameFolder,
                onToggleRenameFolder = { renameFolder = !renameFolder },
                newFolderName = newFolderName,
                onNewFolderNameChange = { newFolderName = it },
                onAutoFormatFolderName = {
                    val safeArtist = sanitizeFolderToken(artistInput)
                    val safeTitle = sanitizeFolderToken(titleInput)
                    newFolderName = listOf(safeArtist, safeTitle)
                        .filter { it.isNotEmpty() }
                        .joinToString(" - ")
                },
                onSave = {
                    val cleanTitle = titleInput.trim()
                    val cleanArtist = artistInput.trim()
                    if (cleanTitle.isNotEmpty() && cleanArtist.isNotEmpty()) {
                        onSaveMetadata(
                            album.id,
                            cleanTitle,
                            cleanArtist,
                            renameFolder,
                            newFolderName.trim().takeIf { renameFolder && it.isNotEmpty() },
                            if (isReadOnlyStreamAlbum) false else updateEmbeddedTags,
                        )
                    }
                },
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false),
            )
        } else {
            TagFilenameNormTabBody(
                album = album,
                preview = state.normPreview?.takeIf { it.albumId == album.id },
                loading = state.normLoading,
                applying = state.applying,
                error = state.error,
                onPreview = { dir, tpl -> onPreviewNorm(album.id, dir, tpl) },
                onApply = { dir, tpl -> onApplyNorm(album.id, dir, tpl) },
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false),
            )
        }
    }
}

@Composable
private fun TagFilenameNormTabBody(
    album: LocalAlbum,
    preview: TagFilenameNormPreview?,
    loading: Boolean,
    applying: Boolean,
    error: String?,
    onPreview: (direction: String, template: String) -> Unit,
    onApply: (direction: String, template: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    var direction by remember(album.id) { mutableStateOf("tags_to_filename") }
    var template by remember(album.id) { mutableStateOf("{track:02} {title}") }

    LaunchedEffect(album.id, direction, template) {
        onPreview(direction, template)
    }

    val templates = remember {
        listOf(
            "{track:02} {title}" to "01 曲名",
            "{track:02} - {artist} - {title}" to "01 - 艺人 - 曲名",
            "{disc}-{track:02} {title}" to "1-01 曲名",
        )
    }

    val canApply = !loading && !applying && preview != null && preview.changedCount > 0

    Column(modifier = modifier) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Direction Switcher
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf(
                    "tags_to_filename" to "标签 -> 文件名",
                    "filename_to_tags" to "文件名 -> 标签",
                ).forEach { (key, label) ->
                    val active = direction == key
                    Surface(
                        onClick = { direction = key },
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = if (active) DapColors.goldMuted else DapColors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (active) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = label,
                                color = if (active) DapColors.gold else DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }

            if (direction == "tags_to_filename") {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    templates.forEach { (tpl, label) ->
                        val active = template == tpl
                        Surface(
                            onClick = { template = tpl },
                            modifier = Modifier.heightIn(min = 34.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(
                                0.75.dp,
                                if (active) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                            ),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = label,
                                    color = if (active) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                                )
                            }
                        }
                    }
                }
            }

            if (!error.isNullOrBlank()) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.dangerMuted,
                    border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.4f)),
                ) {
                    Text(
                        text = error,
                        color = DapColors.danger,
                        fontSize = 11.sp,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    )
                }
            }

            if (loading) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 24.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(22.dp),
                        color = DapColors.gold,
                        strokeWidth = 2.dp,
                    )
                }
            } else if (preview != null) {
                Text(
                    text = buildString {
                        append("共 ${preview.totalTracks} 首 · 将变更 ${preview.changedCount} 首")
                        if (preview.skippedCount > 0) append(" · 跳过 ${preview.skippedCount} 首")
                        if (preview.conflictCount > 0) append(" · 冲突 ${preview.conflictCount} 项")
                    },
                    color = if (preview.conflictCount > 0) DapColors.amber else DapColors.textSecondary,
                    fontSize = 11.sp,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )

                preview.items.forEach { item ->
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.bg,
                        border = BorderStroke(
                            0.75.dp,
                            if (item.willChange) DapColors.gold.copy(alpha = 0.4f) else DapColors.borderSubtle,
                        ),
                    ) {
                        Column(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Text(
                                text = "前: ${item.beforeLabel}",
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (item.skippedReason != null) {
                                Text(
                                    text = "跳过: ${item.skippedReason}",
                                    color = DapColors.amber,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            } else if (item.willChange) {
                                Text(
                                    text = "后: ${item.afterLabel}",
                                    color = DapColors.gold,
                                    fontSize = 11.sp,
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            } else {
                                Text(
                                    text = "无需变更",
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                )
                            }
                        }
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(enabled = canApply) { onApply(direction, template) },
                shape = RoundedCornerShape(10.dp),
                color = if (canApply) DapColors.gold else DapColors.elevated,
                border = if (canApply) null else BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.Center,
                ) {
                    if (applying) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = "正在安全应用规范化...",
                            color = DapColors.textSecondary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    } else {
                        val cnt = preview?.changedCount ?: 0
                        Text(
                            text = if (cnt > 0) "确认应用 ($cnt 项变更)" else "当前无待变更项",
                            color = if (canApply) DapColors.bg else DapColors.textMuted,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun CoverSearchTabBody(
    album: LocalAlbum,
    state: CoverManagerUiState,
    copyingLocalCover: Boolean,
    readOnlyStreamKind: ReadOnlyStreamKind?,
    searchInput: String,
    onSearchInputChange: (String) -> Unit,
    onTriggerSearch: () -> Unit,
    onPickLocalImage: () -> Unit,
    onExtractEmbedded: () -> Unit,
    selectedCandidateId: String?,
    onSelectCandidate: (OnlineCoverCandidate) -> Unit,
    writeToFolder: Boolean,
    onToggleWriteToFolder: () -> Unit,
    embedTracks: Boolean,
    onToggleEmbedTracks: () -> Unit,
    selectedCandidate: OnlineCoverCandidate?,
    onApply: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val isBusy = state.applying || copyingLocalCover
    val isReadOnlyStreamAlbum = readOnlyStreamKind != null
    val displayedCandidates = remember(state.candidates) { state.candidates.take(9) }

    Column(modifier = modifier) {
        LazyVerticalGrid(
            columns = GridCells.Fixed(3),
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false),
            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Search Bar (>= 44dp touch targets)
            item(
                key = "search_bar",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "search_bar",
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    CompactInputBox(
                        value = searchInput,
                        onValueChange = onSearchInputChange,
                        placeholder = "输入专辑名 / 艺人关键词",
                        leadingIcon = Icons.Rounded.Search,
                        imeAction = ImeAction.Search,
                        onImeAction = onTriggerSearch,
                        modifier = Modifier.weight(1f),
                        enabled = !isBusy,
                    )
                    Surface(
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 72.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(enabled = !state.searching && !isBusy, onClick = onTriggerSearch),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.gold,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = if (state.searching) "搜索中" else "四源搜索",
                                color = DapColors.bg,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }

            // Local Image Picker & Extract Embedded Cover Action Row (>= 44dp touch targets)
            item(
                key = "local_actions",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "action_row",
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(enabled = !isBusy, onClick = onPickLocalImage),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.Center,
                        ) {
                            if (copyingLocalCover) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(14.dp),
                                    color = DapColors.gold,
                                    strokeWidth = 2.dp,
                                )
                            } else {
                                Icon(
                                    imageVector = Icons.Rounded.Image,
                                    contentDescription = null,
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(15.dp),
                                )
                            }
                            Spacer(modifier = Modifier.width(6.dp))
                            Text(
                                text = if (copyingLocalCover) "读取图片..." else "选择本地图片",
                                color = if (isBusy) DapColors.textMuted else DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(enabled = !isBusy, onClick = onExtractEmbedded),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.MusicNote,
                                contentDescription = null,
                                tint = DapColors.cyan,
                                modifier = Modifier.size(15.dp),
                            )
                            Spacer(modifier = Modifier.width(6.dp))
                            Text(
                                text = "提取音轨内嵌封面",
                                color = if (isBusy) DapColors.textMuted else DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }

            // Clean Read-Only Source Caption (zero fake button pills)
            item(
                key = "source_legend",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "source_legend",
            ) {
                Text(
                    text = "在线图源：iTunes · Deezer · MusicBrainz · 官网",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            // Explicit Read-Only Container Guidance for .dff / SACD .iso Albums
            if (readOnlyStreamKind != null) {
                item(
                    key = "readonly_notice",
                    span = { GridItemSpan(maxLineSpan) },
                    contentType = "notice_banner",
                ) {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.amberMuted,
                        border = BorderStroke(0.75.dp, DapColors.amber.copy(alpha = 0.45f)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Info,
                                contentDescription = null,
                                tint = DapColors.amber,
                                modifier = Modifier.size(15.dp),
                            )
                            Text(
                                text = "SACD ISO / DFF 封面将保存为同目录 cover.jpg",
                                color = DapColors.amber,
                                fontSize = 11.sp,
                                lineHeight = 15.sp,
                            )
                        }
                    }
                }
            }

            if (!state.error.isNullOrBlank()) {
                item(
                    key = "error_banner",
                    span = { GridItemSpan(maxLineSpan) },
                    contentType = "error_banner",
                ) {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.dangerMuted,
                        border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.4f)),
                    ) {
                        Text(
                            text = state.error,
                            color = DapColors.danger,
                            fontSize = 11.sp,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                        )
                    }
                }
            }

            // Virtualized 3x3 Online Cover Candidate Grid (with explicit contentType)
            when {
                state.searching && displayedCandidates.isEmpty() -> {
                    item(
                        key = "searching_state",
                        span = { GridItemSpan(maxLineSpan) },
                        contentType = "loading_state",
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 22.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(24.dp),
                                color = DapColors.gold,
                                strokeWidth = 2.5.dp,
                            )
                            Text(
                                text = "正在并发检索 iTunes / Deezer / MusicBrainz / 官网封面...",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                            )
                        }
                    }
                }
                displayedCandidates.isEmpty() -> {
                    item(
                        key = "empty_state",
                        span = { GridItemSpan(maxLineSpan) },
                        contentType = "empty_state",
                    ) {
                        Surface(
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.bg,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Text(
                                text = "未匹配到在线候选封面，可精简「${album.title}」关键词重试，或点击上方「选择本地图片」直接导入",
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                lineHeight = 16.sp,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 14.dp),
                            )
                        }
                    }
                }
                else -> {
                    itemsIndexed(
                        items = displayedCandidates,
                        key = { idx, cand -> "cand_${cand.id}_${idx}" },
                        contentType = { _, _ -> "cover_candidate" },
                    ) { _, cand ->
                        CoverCandidateTile(
                            candidate = cand,
                            selected = cand.id == selectedCandidateId,
                            onClick = { onSelectCandidate(cand) },
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                }
            }

            // Writeback Switches
            item(
                key = "writeback_options",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "writeback_options",
            ) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(9.dp),
                    color = DapColors.bg,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)) {
                        CompactCheckRow(
                            label = "写入专辑目录 cover.jpg",
                            checked = writeToFolder,
                            onToggle = onToggleWriteToFolder,
                            enabled = !isReadOnlyStreamAlbum && !isBusy,
                            subtitle = if (isReadOnlyStreamAlbum) {
                                "SACD ISO / DFF 封面将保存为同目录 cover.jpg"
                            } else {
                                null
                            },
                        )
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                        CompactCheckRow(
                            label = "内嵌封面至全部音轨",
                            checked = embedTracks,
                            onToggle = onToggleEmbedTracks,
                            enabled = !isReadOnlyStreamAlbum && !isBusy,
                            subtitle = if (isReadOnlyStreamAlbum) {
                                "SACD ISO / DFF 封面将保存为同目录 cover.jpg"
                            } else {
                                "支持 FLAC / WAV / DSF 内嵌；SACD ISO / DFF 封面将保存为同目录 cover.jpg"
                            },
                        )
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        // Primary Action Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            val canApply = selectedCandidate != null && !isBusy && (writeToFolder || embedTracks)
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(enabled = canApply, onClick = onApply),
                shape = RoundedCornerShape(10.dp),
                color = if (canApply) DapColors.gold else DapColors.elevated,
                border = if (canApply) null else BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.Center,
                ) {
                    if (isBusy) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = if (copyingLocalCover) "正在导入本地封面图片..." else "正在写入封面...",
                            color = DapColors.textSecondary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    } else {
                        Text(
                            text = when {
                                embedTracks && writeToFolder -> "写入目录 cover.jpg 并内嵌全轨"
                                embedTracks -> "内嵌封面至全轨"
                                else -> "保存为专辑目录 cover.jpg"
                            },
                            color = if (canApply) DapColors.bg else DapColors.textMuted,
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

@Composable
private fun CoverCandidateTile(
    candidate: OnlineCoverCandidate,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val sourceLabel = formatCoverSourceBadge(candidate.source)
    val dimLabel = if (candidate.width > 0 && candidate.height > 0) {
        "${candidate.width}×${candidate.height}"
    } else {
        null
    }

    Box(
        modifier = modifier
            .aspectRatio(1f)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .border(
                width = if (selected) 2.dp else 0.75.dp,
                color = if (selected) DapColors.gold else DapColors.border,
                shape = RoundedCornerShape(8.dp),
            )
            .clickable(onClick = onClick),
    ) {
        AlbumThumbImage(
            pathOrUrl = candidate.previewUrl.ifBlank { candidate.imageUrl },
            sizeDp = Dp.Unspecified,
            cornerRadius = 8.dp,
            contentDescription = candidate.title,
            modifier = Modifier
                .fillMaxWidth()
                .aspectRatio(1f),
        )

        val scrimBg = DapColors.bg.copy(alpha = 0.86f)

        // Top-left source badge (dark scrim, capped width to avoid colliding with top-right check)
        Box(
            modifier = Modifier
                .align(Alignment.TopStart)
                .padding(4.dp)
                .widthIn(max = 78.dp)
                .clip(RoundedCornerShape(4.dp))
                .background(scrimBg)
                .padding(horizontal = 4.dp, vertical = 2.dp),
        ) {
            Text(
                text = sourceLabel,
                color = DapColors.textPrimary,
                fontSize = 11.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        // Top-right selection badge
        if (selected) {
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(4.dp)
                    .size(18.dp)
                    .clip(CircleShape)
                    .background(DapColors.gold),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Check,
                    contentDescription = "已选中",
                    tint = DapColors.bg,
                    modifier = Modifier.size(12.dp),
                )
            }
        }

        // Bottom-right pixel dimensions
        if (dimLabel != null) {
            Box(
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .padding(4.dp)
                    .clip(RoundedCornerShape(4.dp))
                    .background(scrimBg)
                    .padding(horizontal = 4.dp, vertical = 1.5.dp),
            ) {
                Text(
                    text = dimLabel,
                    color = DapColors.gold,
                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                )
            }
        }
    }
}

@Composable
private fun AudioTagEditorTabBody(
    album: LocalAlbum,
    applying: Boolean,
    error: String?,
    readOnlyStreamKind: ReadOnlyStreamKind?,
    titleInput: String,
    onTitleChange: (String) -> Unit,
    artistInput: String,
    onArtistChange: (String) -> Unit,
    updateEmbeddedTags: Boolean,
    onToggleUpdateEmbeddedTags: () -> Unit,
    renameFolder: Boolean,
    onToggleRenameFolder: () -> Unit,
    newFolderName: String,
    onNewFolderNameChange: (String) -> Unit,
    onAutoFormatFolderName: () -> Unit,
    onSave: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val cleanTitle = titleInput.trim()
    val cleanArtist = artistInput.trim()
    val cleanFolder = newFolderName.trim()
    val isReadOnlyStreamAlbum = readOnlyStreamKind != null

    val canSave = cleanTitle.isNotEmpty() &&
        cleanArtist.isNotEmpty() &&
        (!renameFolder || cleanFolder.isNotEmpty()) &&
        !applying

    Column(modifier = modifier) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (!error.isNullOrBlank()) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.dangerMuted,
                    border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.4f)),
                ) {
                    Text(
                        text = error,
                        color = DapColors.danger,
                        fontSize = 11.sp,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                    )
                }
            }
            // Current Folder Path
            if (album.folderPath.isNotBlank()) {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.bg,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.FolderOpen,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = album.folderPath,
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            // Album Title Input (Required)
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "专辑标题 (ALBUM) *",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                CompactInputBox(
                    value = titleInput,
                    onValueChange = onTitleChange,
                    placeholder = "输入专辑名称（必填）",
                    imeAction = ImeAction.Next,
                    enabled = !applying,
                )
            }

            // Artist Input (Required — matching Rust non-blank validation)
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = "艺人 / 演奏家 (ALBUM ARTIST) *",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                CompactInputBox(
                    value = artistInput,
                    onValueChange = onArtistChange,
                    placeholder = "输入艺人或乐团名称（必填）",
                    imeAction = ImeAction.Done,
                    onImeAction = { if (canSave) onSave() },
                    enabled = !applying,
                )
            }

            if (cleanTitle.isEmpty() || cleanArtist.isEmpty()) {
                Text(
                    text = "专辑标题与艺人名称均不能为空",
                    color = DapColors.amber,
                    fontSize = 11.sp,
                )
            }

            // Tag writeback & Folder Rename Controls
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(9.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)) {
                    CompactCheckRow(
                        label = "同步保存全轨音频元数据标签",
                        checked = updateEmbeddedTags,
                        onToggle = onToggleUpdateEmbeddedTags,
                        enabled = !isReadOnlyStreamAlbum && !applying,
                        subtitle = if (isReadOnlyStreamAlbum) {
                            "仅更新本地曲库索引，不修改整轨源文件"
                        } else {
                            null
                        },
                    )
                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    CompactCheckRow(
                        label = "同步重命名专辑所在文件夹",
                        checked = renameFolder,
                        onToggle = onToggleRenameFolder,
                        enabled = !applying,
                    )
                }
            }

            if (renameFolder) {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "新文件夹名称",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Surface(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable(enabled = !applying, onClick = onAutoFormatFolderName),
                            shape = RoundedCornerShape(7.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.4f)),
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 10.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "按「艺人 - 专辑」生成",
                                    color = if (!applying) DapColors.gold else DapColors.textMuted,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                    CompactInputBox(
                        value = newFolderName,
                        onValueChange = onNewFolderNameChange,
                        placeholder = "输入合法文件夹名",
                        enabled = !applying,
                    )
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(enabled = canSave, onClick = onSave),
                shape = RoundedCornerShape(10.dp),
                color = if (canSave) DapColors.gold else DapColors.elevated,
                border = if (canSave) null else BorderStroke(0.75.dp, DapColors.border),
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = if (renameFolder) "保存音频标签并重命名目录" else "保存音频标签",
                        color = if (canSave) DapColors.bg else DapColors.textMuted,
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

@Composable
private fun SheetSegmentPill(
    label: String,
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(7.dp),
        color = if (selected) DapColors.elevated else Color.Transparent,
        border = if (selected) BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)) else null,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (selected) DapColors.gold else DapColors.textSecondary,
                modifier = Modifier.size(14.dp),
            )
            Spacer(modifier = Modifier.width(5.dp))
            Text(
                text = label,
                color = if (selected) DapColors.textPrimary else DapColors.textSecondary,
                fontSize = 12.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
internal fun CompactInputBox(
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    leadingIcon: androidx.compose.ui.graphics.vector.ImageVector? = null,
    imeAction: ImeAction = ImeAction.Done,
    onImeAction: (() -> Unit)? = null,
    keyboardType: KeyboardType = KeyboardType.Text,
    enabled: Boolean = true,
) {
    val showClear = value.isNotEmpty() && enabled
    Surface(
        modifier = modifier.heightIn(min = 44.dp),
        shape = RoundedCornerShape(8.dp),
        color = if (enabled) DapColors.bg else DapColors.elevated,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 10.dp, end = if (showClear) 0.dp else 10.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (leadingIcon != null) {
                Icon(
                    imageVector = leadingIcon,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(16.dp),
                )
            }
            Box(
                modifier = Modifier.weight(1f),
                contentAlignment = Alignment.CenterStart,
            ) {
                if (value.isEmpty()) {
                    Text(
                        text = placeholder,
                        color = DapColors.textMuted,
                        fontSize = 12.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                BasicTextField(
                    value = value,
                    onValueChange = onValueChange,
                    enabled = enabled,
                    singleLine = true,
                    textStyle = TextStyle(
                        color = if (enabled) DapColors.textPrimary else DapColors.textMuted,
                        fontSize = 13.sp,
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    ),
                    cursorBrush = SolidColor(DapColors.gold),
                    keyboardOptions = KeyboardOptions(
                        keyboardType = keyboardType,
                        imeAction = imeAction,
                    ),
                    keyboardActions = KeyboardActions(
                        onSearch = { onImeAction?.invoke() },
                        onDone = { onImeAction?.invoke() },
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            if (showClear) {
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onValueChange("") },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "清空输入",
                        tint = DapColors.textMuted,
                        modifier = Modifier.size(15.dp),
                    )
                }
            }
        }
    }
}

@Composable
internal fun CompactCheckRow(
    label: String,
    checked: Boolean,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    subtitle: String? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp)
            .clickable(enabled = enabled, onClick = onToggle)
            .padding(vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(9.dp),
    ) {
        Box(
            modifier = Modifier
                .size(18.dp)
                .clip(RoundedCornerShape(4.dp))
                .background(
                    when {
                        checked && enabled -> DapColors.gold
                        checked -> DapColors.goldMuted
                        else -> DapColors.elevated
                    },
                )
                .border(
                    width = 0.75.dp,
                    color = when {
                        checked && enabled -> DapColors.gold
                        checked -> DapColors.gold.copy(alpha = 0.5f)
                        else -> DapColors.border
                    },
                    shape = RoundedCornerShape(4.dp),
                ),
            contentAlignment = Alignment.Center,
        ) {
            if (checked) {
                Icon(
                    imageVector = Icons.Rounded.Check,
                    contentDescription = null,
                    tint = if (enabled) DapColors.bg else DapColors.gold,
                    modifier = Modifier.size(13.dp),
                )
            }
        }
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = label,
                color = if (enabled) DapColors.textPrimary else DapColors.textSecondary,
                fontSize = 12.sp,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                )
            }
        }
    }
}

private fun formatCoverSourceBadge(raw: String): String {
    val normalized = raw.trim().lowercase(Locale.US)
    return when {
        normalized.contains("itunes") -> "iTunes 1200²"
        normalized.contains("deezer") -> "Deezer"
        normalized.contains("musicbrainz") || normalized.contains("caa") -> "MusicBrainz"
        normalized.contains("site") || normalized.contains("cache") || normalized.contains("official") -> "官网"
        else -> raw.ifBlank { "在线" }
    }
}

private fun sanitizeFolderToken(raw: String): String =
    raw.trim()
        .replace(Regex("[\\\\/:*?\"<>|]+"), " ")
        .replace(Regex("\\s+"), " ")
        .trim()

private fun resolveTrackContainerLabel(track: LocalTrack): String {
    val pathLower = track.filePath.trim().lowercase(Locale.US)
    val fmtUpper = track.format.trim().uppercase(Locale.US)
    val baseContainer = when {
        pathLower.startsWith("sacd-iso://") || pathLower.endsWith(".iso") || fmtUpper.contains("ISO") -> "SACD ISO"
        pathLower.endsWith(".dff") || fmtUpper == "DFF" || fmtUpper == "DSDIFF" -> "DFF"
        pathLower.endsWith(".dsf") || fmtUpper == "DSF" -> "DSF"
        fmtUpper.isNotEmpty() -> fmtUpper
        pathLower.contains('.') -> pathLower.substringAfterLast('.').substringBefore('#').uppercase(Locale.US)
        else -> "无损"
    }
    return if (!track.cuePath.isNullOrBlank() && !pathLower.startsWith("sacd-iso://")) {
        "CUE · $baseContainer"
    } else {
        baseContainer
    }
}

private fun isReadOnlyStreamTrack(track: LocalTrack): Boolean {
    val pathLower = track.filePath.trim().lowercase(Locale.US)
    val fmtUpper = track.format.trim().uppercase(Locale.US)
    return pathLower.startsWith("sacd-iso://") ||
        pathLower.endsWith(".iso") ||
        pathLower.endsWith(".dff") ||
        fmtUpper == "DFF" ||
        fmtUpper == "DSDIFF" ||
        fmtUpper.contains("SACD") ||
        fmtUpper.contains("ISO")
}

private fun detectReadOnlyStreamFromMetadata(
    album: LocalAlbum,
    tracks: List<LocalTrack>,
): ReadOnlyStreamKind? {
    val badgeUpper = album.formatBadge.trim().uppercase(Locale.US)
    val folderLower = album.folderPath.trim().lowercase(Locale.US)
    var hasDff = badgeUpper.contains("DFF") || folderLower.endsWith(".dff")
    var hasIso = badgeUpper.contains("SACD") || badgeUpper.contains("ISO") || folderLower.endsWith(".iso")

    for (t in tracks) {
        val p = t.filePath.trim().lowercase(Locale.US)
        val f = t.format.trim().uppercase(Locale.US)
        if (p.endsWith(".dff") || f == "DFF" || f == "DSDIFF") hasDff = true
        if (p.startsWith("sacd-iso://") || p.endsWith(".iso") || f.contains("SACD") || f.contains("ISO")) hasIso = true
    }

    return when {
        hasDff && hasIso -> ReadOnlyStreamKind.BOTH
        hasIso -> ReadOnlyStreamKind.SACD_ISO
        hasDff -> ReadOnlyStreamKind.DFF
        else -> null
    }
}

private fun probeFolderReadOnlyStreamKind(folderPath: String): ReadOnlyStreamKind? {
    return runCatching {
        val target = File(folderPath)
        if (!target.exists()) return null
        if (target.isFile) {
            val lower = target.name.lowercase(Locale.US)
            return when {
                lower.endsWith(".iso") -> ReadOnlyStreamKind.SACD_ISO
                lower.endsWith(".dff") -> ReadOnlyStreamKind.DFF
                else -> null
            }
        }
        val entries = target.listFiles() ?: return null
        var hasDff = false
        var hasIso = false
        var hasWritableAudio = false
        for (entry in entries) {
            if (!entry.isFile || entry.name.startsWith("._")) continue
            when (entry.extension.lowercase(Locale.US)) {
                "dff" -> hasDff = true
                "iso" -> hasIso = true
                "flac", "wav", "dsf", "aiff", "aif", "m4a", "mp3", "ogg", "opus", "wv", "ape" -> {
                    hasWritableAudio = true
                }
            }
        }
        if (hasWritableAudio && !hasDff && !hasIso) return null
        when {
            hasDff && hasIso && !hasWritableAudio -> ReadOnlyStreamKind.BOTH
            hasIso && !hasWritableAudio -> ReadOnlyStreamKind.SACD_ISO
            hasDff && !hasWritableAudio -> ReadOnlyStreamKind.DFF
            else -> null
        }
    }.getOrNull()
}

/**
 * Deletes stale temporary `picked_cover_*.jpg` files from [cacheDir] (including legacy
 * timestamped files and the fixed staging file once cover writeback completes or closes).
 */
private fun cleanupPickedCoverCacheFiles(cacheDir: File) {
    runCatching {
        cacheDir.listFiles()?.forEach { file ->
            val name = file.name
            if (file.isFile &&
                name.startsWith(PICKED_COVER_PREFIX) &&
                name.endsWith(PICKED_COVER_SUFFIX, ignoreCase = true)
            ) {
                file.delete()
            }
        }
    }
}

/**
 * Copies the user-selected gallery/document image MIME [uri] stream on `Dispatchers.IO` into
 * fixed staging file `File(context.cacheDir, "picked_cover_staging.jpg")` after purging any old
 * `picked_cover_*.jpg` cache files.
 *
 * Preserves byte-for-byte original JPG / PNG / WebP data when within Rust `validate_image_bytes`
 * bounds (`1 KB .. 15 MB`), and transparently transcodes HEIC / BMP / >15MB camera images to
 * high-quality JPEG so Rust magic-byte validation succeeds 100% of the time.
 */
private fun copyPickedCoverUriToCache(context: Context, uri: Uri): File? {
    cleanupPickedCoverCacheFiles(context.cacheDir)
    val tempFile = File(context.cacheDir, PICKED_COVER_STAGING_FILENAME)
    return runCatching {
        val copied = context.contentResolver.openInputStream(uri)?.use { input ->
            tempFile.outputStream().use { output ->
                input.copyTo(output)
            }
            true
        } ?: false

        if (!copied || !tempFile.exists() || tempFile.length() <= 0L) {
            tempFile.delete()
            return null
        }

        val len = tempFile.length()
        if (len in MIN_VALID_COVER_BYTES..MAX_RAW_COVER_BYTES && hasSupportedCoverMagicBytes(tempFile)) {
            return tempFile
        }

        // Fallback transcode for HEIC / BMP / oversized camera photos into valid JPEG <= 1600px
        val boundsOpts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(tempFile.absolutePath, boundsOpts)
        if (boundsOpts.outWidth <= 0 || boundsOpts.outHeight <= 0) {
            tempFile.delete()
            return null
        }
        val maxDim = maxOf(boundsOpts.outWidth, boundsOpts.outHeight)
        var sampleSize = 1
        while (maxDim / (sampleSize * 2) >= 1600) {
            sampleSize *= 2
        }
        val decodeOpts = BitmapFactory.Options().apply {
            inSampleSize = sampleSize
            inPreferredConfig = Bitmap.Config.ARGB_8888
        }
        val decoded: Bitmap? = BitmapFactory.decodeFile(tempFile.absolutePath, decodeOpts)
        if (decoded == null) {
            tempFile.delete()
            return null
        }
        try {
            tempFile.outputStream().use { out ->
                decoded.compress(Bitmap.CompressFormat.JPEG, 92, out)
            }
        } finally {
            decoded.recycle()
        }

        if (tempFile.exists() && tempFile.length() >= MIN_VALID_COVER_BYTES) tempFile else null
    }.getOrElse {
        runCatching { tempFile.delete() }
        null
    }
}

private fun hasSupportedCoverMagicBytes(file: File): Boolean {
    return runCatching {
        val header = ByteArray(12)
        val readCount = file.inputStream().use { it.read(header) }
        if (readCount < 4) return false
        val isJpeg = header[0] == 0xFF.toByte() && header[1] == 0xD8.toByte() && header[2] == 0xFF.toByte()
        val isPng = header[0] == 0x89.toByte() &&
            header[1] == 0x50.toByte() &&
            header[2] == 0x4E.toByte() &&
            header[3] == 0x47.toByte()
        val isWebp = readCount >= 12 &&
            header[0] == 'R'.code.toByte() &&
            header[1] == 'I'.code.toByte() &&
            header[2] == 'F'.code.toByte() &&
            header[3] == 'F'.code.toByte() &&
            header[8] == 'W'.code.toByte() &&
            header[9] == 'E'.code.toByte() &&
            header[10] == 'B'.code.toByte() &&
            header[11] == 'P'.code.toByte()
        isJpeg || isPng || isWebp
    }.getOrDefault(false)
}
