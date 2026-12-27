package net.cnhifi.hiresdap.ui.library

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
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
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyGridState
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.CompareArrows
import androidx.compose.material.icons.automirrored.rounded.PlaylistAdd
import androidx.compose.material.icons.automirrored.rounded.QueueMusic
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Checklist
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCut
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.DoneAll
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Favorite
import androidx.compose.material.icons.rounded.FavoriteBorder
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.GraphicEq
import androidx.compose.material.icons.rounded.GridView
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.Person
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.RemoveCircleOutline
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Shuffle
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.SwapVert
import androidx.compose.material.icons.rounded.Sync
import androidx.compose.material.icons.rounded.Upload
import androidx.compose.material.icons.rounded.ViewComfy
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import net.cnhifi.hiresdap.state.AlbumPlayStat
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.LibraryArtistSummary
import net.cnhifi.hiresdap.state.LibraryFolderEntry
import net.cnhifi.hiresdap.state.LibraryUiState
import net.cnhifi.hiresdap.state.LocalAlbum
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.state.OmniSearchUiState
import net.cnhifi.hiresdap.state.PlayHistoryEntry
import net.cnhifi.hiresdap.state.Playlist
import net.cnhifi.hiresdap.state.SmartCollectionRule
import net.cnhifi.hiresdap.state.SmartCollectionSummary
import net.cnhifi.hiresdap.state.SmartCollectionsUiState
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.state.TrackPlayStat
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.AlphaIndexRail
import net.cnhifi.hiresdap.ui.components.AudioFormatBadge
import net.cnhifi.hiresdap.ui.components.AudioSpecBadgeRow
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.PinyinAlphaIndexer
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.TabularTimestampText
import net.cnhifi.hiresdap.ui.components.extractEditionTag
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.ui.components.formatAudioSpecUltraCompact
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

private sealed interface ContextTarget {
    data class Album(val album: LocalAlbum) : ContextTarget
    data class Track(val track: LocalTrack, val parentAlbum: LocalAlbum?) : ContextTarget
}

private sealed interface DeleteConfirmTarget {
    data class Album(val album: LocalAlbum) : DeleteConfirmTarget
    data class Track(val track: LocalTrack) : DeleteConfirmTarget
    data class Batch(val trackIds: List<String>, val albumIds: List<String>) : DeleteConfirmTarget
}

private sealed interface AddToPlaylistTarget {
    data class SingleTrack(val track: LocalTrack) : AddToPlaylistTarget
    data class SingleAlbum(val album: LocalAlbum) : AddToPlaylistTarget
    data class Batch(val trackIds: List<String>, val albumIds: List<String>) : AddToPlaylistTarget
}

private data class PendingPlaylistAlbumAttach(
    val playlistName: String,
    val knownPlaylistIds: Set<String>,
    val albumIds: List<String>,
)

@Immutable
private data class TrackOverflowCallbacks(
    val onPlayNext: (LocalTrack) -> Unit,
    val onAppendQueue: (LocalTrack) -> Unit,
    val onToggleFavorite: (LocalTrack) -> Unit,
    val onAddToPlaylist: (LocalTrack) -> Unit,
    val onInspectPurity: (LocalTrack) -> Unit,
    val onDeleteTrack: (LocalTrack) -> Unit,
    val onOpenMoreDialog: (LocalTrack) -> Unit,
)

private data class FolderBreadcrumbSegment(
    val label: String,
    val path: String,
)

@Immutable
private data class KeyedLibraryItem<T>(
    val stableKey: String,
    val item: T,
)

private fun <T> buildCollisionFreeKeyedItems(
    items: List<T>,
    prefix: String,
    rawIdSelector: (T) -> String,
): List<KeyedLibraryItem<T>> {
    if (items.isEmpty()) return emptyList()
    val seenCounts = HashMap<String, Int>(items.size * 2)
    val out = ArrayList<KeyedLibraryItem<T>>(items.size)
    for (i in items.indices) {
        val item = items[i]
        val baseId = rawIdSelector(item).ifBlank { "blank_$i" }
        val occurrence = seenCounts[baseId] ?: 0
        seenCounts[baseId] = occurrence + 1
        val key = if (occurrence == 0) "${prefix}_$baseId" else "${prefix}_${baseId}#$occurrence"
        out.add(KeyedLibraryItem(stableKey = key, item = item))
    }
    return out
}

private val LIBRARY_SUB_TABS: List<Pair<String, String>> = listOf(
    "albums" to "专辑",
    "artists" to "艺人",
    "tracks" to "曲目",
    "folders" to "目录",
    "history" to "历史",
    "fav_playlists" to "收藏",
    "pc" to "电脑",
)

private val RES_TIER_PILLS: List<Pair<String, String>> = listOf(
    "ALL" to "全部",
    "dsd_native" to "DSD 原生",
    "hires_96_plus" to "高解析 96kHz+",
    "unplayed" to "未播放专辑",
    "cd" to "CD 44.1/48k",
    "hires" to "Hi-Res 88.2/96k",
    "ultra" to "Ultra 176.4/192k",
    "dxd" to "DXD 352.8k+",
    "dsd64" to "DSD64",
    "dsd128" to "DSD128",
    "dsd256_plus" to "DSD256+",
    "sacd_iso" to "SACD ISO",
    "cue" to "CUE 整轨",
)

private val CONTAINER_PILLS: List<Pair<String, String>> = listOf(
    "ALL" to "全部",
    "flac" to "FLAC",
    "wav_aiff" to "WAV/AIFF",
    "dsf_dff" to "DSF/DFF",
    "sacd_dst" to "SACD DST",
    "alac_m4a" to "ALAC/M4A",
    "lossy" to "有损",
)

private val SORT_OPTIONS: List<Pair<String, String>> = listOf(
    "title" to "标题",
    "artist" to "艺人",
    "added" to "入库",
    "recent_played" to "最近播放",
    "most_played" to "最多播放",
    "spec_desc" to "规格",
)

/**
 * HiResDesk DAP v4.0 6-Dimension Local + 1TB MicroSD Library Screen.
 *
 * - Strictly opaque flat dark-graphite surfaces (`#0C0D10` / `#121419` / `#D4A853`),
 *   zero `Modifier.blur`, zero EQ/DSP controls, zero emojis, touch targets `>= 44dp`.
 * - Pinned 44dp 6-tab bar (`专辑 | 艺人 | 曲目 | 目录 | 历史 | 收藏` + 44dp icon-only Scan)
 *   fitting `375dp` with 0% clipping.
 * - Single 46dp scroll-away toolbar (`NestedScrollConnection`, collapses smoothly to `0dp`
 *   while browsing) with on-demand Search & 2-row Resolution × Container Spec Matrix.
 * - 3-column / 2-column cover cards using `ultraCompact = true, darkScrim = true` badges (max 2).
 * - Single 44dp `MoreVert` dropdown on all track rows for doubled title & artist legibility.
 * - Explicit `contentType` and collision-safe keys across all lazy lists and grids.
 */
@Composable
fun LibraryScreen(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
    mountModals: Boolean = false,
    bottomContentPadding: Dp = 20.dp,
    onRequestAllFilesAccess: (() -> Unit)? = null,
) {
    val libraryState by viewModel.libraryState.collectAsStateWithLifecycle()
    val smartCollectionsState by viewModel.smartCollectionsState.collectAsStateWithLifecycle()
    val omniSearchState by viewModel.omniSearchState.collectAsStateWithLifecycle()
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val hasAllFilesAccess by viewModel.hasAllFilesAccessState.collectAsStateWithLifecycle()
    val topNavReturnTarget by viewModel.topNavReturnTarget.collectAsStateWithLifecycle()

    val isScanning by remember(viewModel) {
        viewModel.scanProgressState
            .map { it.running }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = false)

    val activePlaybackSlice by remember(viewModel) {
        viewModel.playbackMeta
            .map { meta -> (if (meta.isAudition) null else meta.currentTrack?.id) to meta.isPlaying }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = null to false)
    val currentPlayingTrackId = activePlaybackSlice.first
    val isPlaying = activePlaybackSlice.second

    val coroutineScope = rememberCoroutineScope()

    // Hoisted scroll states across all 6 sub-tabs & drill-down views
    val albumGridState = rememberLazyGridState()
    val artistsListState = rememberLazyListState()
    val artistDetailGridState = rememberLazyGridState()
    val allTracksListState = rememberLazyListState()
    val folderGridState = rememberLazyGridState()
    val historyListState = rememberLazyListState()
    val favoritesGridState = rememberLazyGridState()
    val playlistsOverviewListState = rememberLazyListState()
    val playlistTracksListState = rememberLazyListState()

    val savedSubTabScroll = rememberSaveable(saver = SCROLL_MEMORY_SAVER) {
        LinkedHashMap<String, Pair<Int, Int>>()
    }
    val folderLevelScrollMemory = rememberSaveable(saver = SCROLL_MEMORY_SAVER) {
        LinkedHashMap<String, Pair<Int, Int>>()
    }
    var shouldRestoreSubTabScroll by rememberSaveable { mutableStateOf(false) }
    var subTabBeforeDetail by rememberSaveable { mutableStateOf("albums") }
    var lastArtistDetailName by rememberSaveable { mutableStateOf<String?>(null) }
    var lastObservedFolderPath by rememberSaveable { mutableStateOf(libraryState.folderCurrentPath) }
    var albumDetailBackStack by remember { mutableStateOf<List<LocalAlbum>>(emptyList()) }
    var expectedInternalAlbumId by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(libraryState.selectedArtistName) {
        val currentArtist = libraryState.selectedArtistName
        if (currentArtist != null && currentArtist != lastArtistDetailName) {
            lastArtistDetailName = currentArtist
            artistDetailGridState.scrollToItem(0, 0)
        }
    }

    LaunchedEffect(libraryState.selectedAlbum?.id) {
        val currentAlbumId = libraryState.selectedAlbum?.id
        if (currentAlbumId == null) {
            albumDetailBackStack = emptyList()
            expectedInternalAlbumId = null
        } else if (currentAlbumId != expectedInternalAlbumId) {
            albumDetailBackStack = emptyList()
            expectedInternalAlbumId = currentAlbumId
        }
    }

    var activeAlbumAlphaBucket by remember { mutableStateOf<String?>(null) }
    var pendingAlbumJumpBucket by remember { mutableStateOf<String?>(null) }
    var activeArtistAlphaBucket by remember { mutableStateOf<String?>(null) }
    var pendingArtistJumpBucket by remember { mutableStateOf<String?>(null) }

    var searchExpanded by rememberSaveable { mutableStateOf(false) }
    var specMatrixExpanded by rememberSaveable { mutableStateOf(false) }
    var showSortPicker by remember { mutableStateOf(false) }
    var favPlaylistSegment by rememberSaveable { mutableStateOf("favorites") }
    var historySegment by rememberSaveable { mutableStateOf("recent") }

    // Map legacy "favorites" / "playlists" subTab keys seamlessly into combined "fav_playlists" tab
    val effectiveSubTab = when (libraryState.subTab) {
        "favorites", "playlists" -> "fav_playlists"
        else -> libraryState.subTab
    }
    LaunchedEffect(libraryState.subTab) {
        when (libraryState.subTab) {
            "favorites" -> favPlaylistSegment = "favorites"
            "playlists" -> favPlaylistSegment = "playlists"
        }
    }

    // Debounced search draft (0ms typing, 180ms background commit, 0ms clear)
    var searchDraft by rememberSaveable { mutableStateOf(libraryState.searchQuery) }
    LaunchedEffect(libraryState.searchQuery) {
        if (searchDraft != libraryState.searchQuery) {
            searchDraft = libraryState.searchQuery
        }
    }
    LaunchedEffect(searchDraft) {
        if (searchDraft == libraryState.searchQuery) return@LaunchedEffect
        if (searchDraft.isEmpty()) {
            viewModel.setLibrarySearchQuery("")
        } else {
            delay(180L)
            if (searchDraft != libraryState.searchQuery) {
                viewModel.setLibrarySearchQuery(searchDraft)
            }
        }
    }

    LaunchedEffect(albumGridState.isScrollInProgress) {
        if (albumGridState.isScrollInProgress) activeAlbumAlphaBucket = null
    }
    LaunchedEffect(artistsListState.isScrollInProgress) {
        if (artistsListState.isScrollInProgress) activeArtistAlphaBucket = null
    }

    // Dialog & playlist detail states
    var contextTarget by remember { mutableStateOf<ContextTarget?>(null) }
    var deleteConfirmTarget by remember { mutableStateOf<DeleteConfirmTarget?>(null) }
    var addToPlaylistTarget by remember { mutableStateOf<AddToPlaylistTarget?>(null) }
    var showCreatePlaylistDialog by remember { mutableStateOf(false) }
    var renamePlaylistTarget by remember { mutableStateOf<Playlist?>(null) }
    var deletePlaylistTarget by remember { mutableStateOf<Playlist?>(null) }
    var playlistDetailOpen by rememberSaveable { mutableStateOf(false) }
    var pendingPlaylistAlbumAttach by remember { mutableStateOf<PendingPlaylistAlbumAttach?>(null) }

    LaunchedEffect(libraryState.playlists, pendingPlaylistAlbumAttach) {
        val pending = pendingPlaylistAlbumAttach ?: return@LaunchedEffect
        val created = libraryState.playlists.firstOrNull {
            it.id !in pending.knownPlaylistIds && it.name == pending.playlistName
        } ?: libraryState.playlists.lastOrNull {
            it.id !in pending.knownPlaylistIds
        }
        if (created != null) {
            pendingPlaylistAlbumAttach = null
            for (albumId in pending.albumIds) {
                viewModel.addAlbumToPlaylist(created.id, albumId)
            }
        }
    }

    val normalizedSortMode = remember(libraryState.sortMode) {
        normalizeSortMode(libraryState.sortMode)
    }

    val albumsById = remember(libraryState.albums, libraryState.pagedAlbums) {
        val map = LinkedHashMap<String, LocalAlbum>(libraryState.albums.size + libraryState.pagedAlbums.size)
        for (a in libraryState.albums) map[a.id] = a
        for (a in libraryState.pagedAlbums) map[a.id] = a
        map
    }

    // Prefer SQLite-paged albums when populated; fallback cleanly to filtered in-memory list
    val usePagedAlbums = libraryState.pagedAlbums.isNotEmpty() ||
        libraryState.pagedAlbumsLoading ||
        libraryState.pagedAlbumsTotal > 0

    val fallbackFilteredAlbums = remember(
        usePagedAlbums,
        libraryState.albums,
        libraryState.searchQuery,
        libraryState.resTierFilter,
        libraryState.containerFilter,
        normalizedSortMode,
    ) {
        if (usePagedAlbums) {
            emptyList()
        } else {
            filterAndSortAlbums(
                albums = libraryState.albums,
                searchQuery = libraryState.searchQuery,
                resTierFilter = libraryState.resTierFilter,
                containerFilter = libraryState.containerFilter,
                sortMode = normalizedSortMode,
            )
        }
    }

    val displayedAlbums = if (usePagedAlbums) libraryState.pagedAlbums else fallbackFilteredAlbums
    val displayedAlbumsTotal = if (usePagedAlbums) {
        libraryState.pagedAlbumsTotal.coerceAtLeast(displayedAlbums.size)
    } else {
        displayedAlbums.size
    }

    val localAlbumAlphaIndexMap = remember(displayedAlbums) {
        PinyinAlphaIndexer.buildBucketFirstIndexMap(displayedAlbums) {
            if (normalizedSortMode == "artist") it.artist else it.title
        }
    }

    val favoriteAlbums = remember(
        libraryState.albums,
        libraryState.searchQuery,
        libraryState.resTierFilter,
        libraryState.containerFilter,
        normalizedSortMode,
    ) {
        filterAndSortAlbums(
            albums = libraryState.albums.filter { it.isFavorite },
            searchQuery = libraryState.searchQuery,
            resTierFilter = libraryState.resTierFilter,
            containerFilter = libraryState.containerFilter,
            sortMode = normalizedSortMode,
        )
    }

    val favoriteTracks = remember(
        libraryState.favoriteTracks,
        libraryState.searchQuery,
        libraryState.resTierFilter,
        libraryState.containerFilter,
        normalizedSortMode,
    ) {
        filterAndSortTracks(
            tracks = libraryState.favoriteTracks,
            searchQuery = libraryState.searchQuery,
            resTierFilter = libraryState.resTierFilter,
            containerFilter = libraryState.containerFilter,
            sortMode = normalizedSortMode,
        )
    }

    val filteredFolderSubDirs = remember(libraryState.folderSubDirs, libraryState.searchQuery) {
        val q = libraryState.searchQuery.trim().lowercase(Locale.ROOT)
        if (q.isEmpty()) {
            libraryState.folderSubDirs
        } else {
            libraryState.folderSubDirs.filter { dir ->
                dir.name.lowercase(Locale.ROOT).contains(q) ||
                    dir.path.lowercase(Locale.ROOT).contains(q)
            }
        }
    }

    val filteredFolderAlbums = remember(
        libraryState.folderAlbums,
        libraryState.searchQuery,
        libraryState.resTierFilter,
        libraryState.containerFilter,
        normalizedSortMode,
    ) {
        filterAndSortAlbums(
            albums = libraryState.folderAlbums,
            searchQuery = libraryState.searchQuery,
            resTierFilter = libraryState.resTierFilter,
            containerFilter = libraryState.containerFilter,
            sortMode = normalizedSortMode,
        )
    }

    val activePlaylist = remember(libraryState.playlists, libraryState.activePlaylistId) {
        libraryState.playlists.firstOrNull { it.id == libraryState.activePlaylistId }
    }

    LaunchedEffect(activePlaylist) {
        if (activePlaylist == null && playlistDetailOpen) {
            playlistDetailOpen = false
        }
    }

    // Sub-tab lazy loaders
    LaunchedEffect(effectiveSubTab, favPlaylistSegment) {
        when (effectiveSubTab) {
            "albums" -> {
                if (libraryState.pagedAlbums.isEmpty() && !libraryState.pagedAlbumsLoading) {
                    viewModel.loadAlbumsPage(reset = true)
                }
            }
            "artists" -> {
                if (libraryState.artists.isEmpty() && !libraryState.artistsLoading) {
                    viewModel.loadArtistsPage(reset = true)
                }
            }
            "tracks" -> {
                if (libraryState.pagedTracks.isEmpty() && !libraryState.pagedTracksLoading) {
                    viewModel.loadTracksPage(reset = true)
                }
            }
            "folders" -> {
                if (libraryState.folderCurrentPath.isEmpty() &&
                    libraryState.folderSubDirs.isEmpty() &&
                    libraryState.folderAlbums.isEmpty()
                ) {
                    viewModel.browseLibraryFolder("")
                }
            }
            "history" -> {
                viewModel.refreshPlayHistory()
            }
            "fav_playlists" -> {
                if (favPlaylistSegment == "favorites") {
                    viewModel.refreshFavoriteTracks()
                } else if (favPlaylistSegment == "smart") {
                    viewModel.refreshSmartCollections()
                }
            }
        }
    }

    // Reload scroll position when returning from Album Detail
    LaunchedEffect(libraryState.selectedAlbum, shouldRestoreSubTabScroll) {
        if (libraryState.selectedAlbum == null && shouldRestoreSubTabScroll) {
            shouldRestoreSubTabScroll = false
            val saved = savedSubTabScroll[subTabBeforeDetail] ?: return@LaunchedEffect
            when (subTabBeforeDetail) {
                "artists" -> {
                    val totalArtistItems =
                        (if (libraryState.selectedArtistAlbums.isNotEmpty()) libraryState.selectedArtistAlbums.size + 1 else 0) +
                            (if (libraryState.selectedArtistTracks.isNotEmpty()) libraryState.selectedArtistTracks.size + 1 else 0)
                    val maxIdx = (totalArtistItems - 1).coerceAtLeast(0)
                    artistDetailGridState.scrollToItem(saved.first.coerceIn(0, maxIdx), saved.second.coerceAtLeast(0))
                }
                "favorites", "fav_playlists" -> {
                    val maxIdx = (favoriteAlbums.size + favoriteTracks.size + 2 - 1).coerceAtLeast(0)
                    favoritesGridState.scrollToItem(saved.first.coerceIn(0, maxIdx), saved.second.coerceAtLeast(0))
                }
                "folders" -> {
                    val maxIdx = (filteredFolderSubDirs.size + filteredFolderAlbums.size + 2 - 1).coerceAtLeast(0)
                    folderGridState.scrollToItem(saved.first.coerceIn(0, maxIdx), saved.second.coerceAtLeast(0))
                }
                else -> {
                    val maxIdx = (displayedAlbums.size - 1).coerceAtLeast(0)
                    albumGridState.scrollToItem(saved.first.coerceIn(0, maxIdx), saved.second.coerceAtLeast(0))
                }
            }
        }
    }

    LaunchedEffect(libraryState.folderCurrentPath) {
        val pathChanged = libraryState.folderCurrentPath != lastObservedFolderPath
        lastObservedFolderPath = libraryState.folderCurrentPath
        if (pathChanged && libraryState.selectedAlbum == null && effectiveSubTab == "folders") {
            val saved = folderLevelScrollMemory[libraryState.folderCurrentPath]
            if (saved != null) {
                folderGridState.scrollToItem(saved.first.coerceAtLeast(0), saved.second.coerceAtLeast(0))
            } else {
                folderGridState.scrollToItem(0, 0)
            }
        }
    }

    LaunchedEffect(displayedAlbums, libraryState.pagedAlbumsLoading, pendingAlbumJumpBucket) {
        val target = pendingAlbumJumpBucket ?: return@LaunchedEffect
        if (libraryState.pagedAlbumsLoading) return@LaunchedEffect
        val idx = localAlbumAlphaIndexMap[target] ?: 0
        pendingAlbumJumpBucket = null
        if (displayedAlbums.isNotEmpty()) {
            albumGridState.scrollToItem(idx.coerceIn(0, displayedAlbums.lastIndex))
        }
    }

    LaunchedEffect(libraryState.artists, libraryState.artistsLoading, pendingArtistJumpBucket) {
        val target = pendingArtistJumpBucket ?: return@LaunchedEffect
        if (libraryState.artistsLoading) return@LaunchedEffect
        val localMap = PinyinAlphaIndexer.buildBucketFirstIndexMap(libraryState.artists) { it.name }
        val idx = localMap[target] ?: 0
        pendingArtistJumpBucket = null
        if (libraryState.artists.isNotEmpty()) {
            artistsListState.scrollToItem(idx.coerceIn(0, libraryState.artists.lastIndex))
        }
    }

    fun navigateToFolder(targetPath: String) {
        val currentPath = libraryState.folderCurrentPath
        putBoundedScrollMemory(
            folderLevelScrollMemory,
            currentPath,
            folderGridState.firstVisibleItemIndex to folderGridState.firstVisibleItemScrollOffset,
        )
        val normCur = currentPath.trim().replace('\\', '/').trimEnd('/')
        val normTarget = targetPath.trim().replace('\\', '/').trimEnd('/')
        if (normTarget.isNotEmpty() && (normCur.isEmpty() || normTarget.length > normCur.length)) {
            folderLevelScrollMemory.remove(targetPath)
        }
        viewModel.browseLibraryFolder(targetPath)
    }

    fun enterAlbumDetail(album: LocalAlbum) {
        albumDetailBackStack = emptyList()
        expectedInternalAlbumId = album.id
        subTabBeforeDetail = effectiveSubTab
        val activeGrid = when (effectiveSubTab) {
            "artists" -> artistDetailGridState
            "fav_playlists" -> favoritesGridState
            "folders" -> folderGridState
            else -> albumGridState
        }
        putBoundedScrollMemory(
            savedSubTabScroll,
            effectiveSubTab,
            activeGrid.firstVisibleItemIndex to activeGrid.firstVisibleItemScrollOffset,
        )
        if (effectiveSubTab == "folders") {
            putBoundedScrollMemory(
                folderLevelScrollMemory,
                libraryState.folderCurrentPath,
                folderGridState.firstVisibleItemIndex to folderGridState.firstVisibleItemScrollOffset,
            )
        }
        shouldRestoreSubTabScroll = true
        viewModel.openLocalAlbum(album)
    }

    fun openAlternateEdition(current: LocalAlbum, next: LocalAlbum) {
        if (current.id == next.id) return
        val trimmed = if (albumDetailBackStack.size >= 16) {
            albumDetailBackStack.takeLast(15)
        } else {
            albumDetailBackStack
        }
        albumDetailBackStack = trimmed + current
        expectedInternalAlbumId = next.id
        viewModel.openLocalAlbum(next)
    }

    fun exitAlbumDetail() {
        albumDetailBackStack = emptyList()
        expectedInternalAlbumId = null
        shouldRestoreSubTabScroll = true
        viewModel.closeLocalAlbum()
    }

    fun handleAlbumDetailBack() {
        if (libraryState.multiSelectActive) {
            viewModel.clearLibrarySelection()
            viewModel.setLibraryMultiSelect(false)
            return
        }
        if (albumDetailBackStack.isNotEmpty()) {
            val previous = albumDetailBackStack.last()
            albumDetailBackStack = albumDetailBackStack.dropLast(1)
            expectedInternalAlbumId = previous.id
            viewModel.openLocalAlbum(previous)
            return
        }
        val currentAlbumId = libraryState.selectedAlbum?.id
        val returnTarget = topNavReturnTarget
        if (returnTarget?.enteredLibraryAlbumId != null && currentAlbumId == returnTarget.enteredLibraryAlbumId) {
            if (viewModel.popNavReturnTarget()) {
                return
            }
        }
        exitAlbumDetail()
    }

    // Single-call folder prefix playback (replaces legacy 32-iteration delay loop)
    fun playFolderEntry(folderPath: String) {
        viewModel.playLibraryFolderPrefix(folderPath)
    }

    fun findCachedTrackForAlbum(albumId: String): LocalTrack? {
        if (libraryState.selectedAlbum?.id == albumId && libraryState.selectedAlbumTracks.isNotEmpty()) {
            return libraryState.selectedAlbumTracks.first()
        }
        return libraryState.pagedTracks.firstOrNull { it.albumId == albumId }
            ?: libraryState.selectedArtistTracks.firstOrNull { it.albumId == albumId }
            ?: libraryState.favoriteTracks.firstOrNull { it.albumId == albumId }
            ?: libraryState.activePlaylistTracks.firstOrNull { it.albumId == albumId }
    }

    fun openLosslessSplitForTrack(track: LocalTrack) {
        val cue = track.cuePath?.takeIf { it.isNotBlank() && !it.startsWith("sacd-iso://", ignoreCase = true) }
        val iso = resolveSacdIsoPath(track)
        when {
            cue != null -> viewModel.openCueSplitterWithPath(cue)
            iso != null -> viewModel.openSacdExtractorWithPath(iso)
            track.cuePath?.startsWith("sacd-iso://", ignoreCase = true) == true ->
                viewModel.openLosslessToolbox("sacd")
            else -> viewModel.openLosslessToolbox("cue")
        }
    }

    val activeFilterCount = (if (!libraryState.resTierFilter.equals("ALL", true) && libraryState.resTierFilter.isNotBlank()) 1 else 0) +
        (if (!libraryState.containerFilter.equals("ALL", true) && libraryState.containerFilter.isNotBlank()) 1 else 0)

    val displayedPagedTracks = remember(
        libraryState.pagedTracks,
        libraryState.resTierFilter,
        libraryState.containerFilter,
        activeFilterCount,
    ) {
        if (activeFilterCount == 0) {
            libraryState.pagedTracks
        } else {
            libraryState.pagedTracks.filter { track ->
                matchesResTierFilter(
                    rawFormat = track.format,
                    sampleRate = track.sampleRate,
                    bitDepth = track.bitDepth,
                    path = track.filePath,
                    cuePath = track.cuePath,
                    resTier = libraryState.resTierFilter,
                ) && matchesContainerFilter(
                    rawFormat = track.format,
                    path = track.filePath,
                    container = libraryState.containerFilter,
                )
            }
        }
    }
    val displayedTracksTotal = if (activeFilterCount == 0 || displayedPagedTracks.size == libraryState.pagedTracks.size) {
        libraryState.pagedTracksTotal.coerceAtLeast(displayedPagedTracks.size)
    } else {
        displayedPagedTracks.size
    }

    val trackOverflowCallbacks = remember(viewModel, albumsById) {
        TrackOverflowCallbacks(
            onPlayNext = { track -> viewModel.playNext(listOf(track)) },
            onAppendQueue = { track -> viewModel.appendToQueue(listOf(track)) },
            onToggleFavorite = { track -> viewModel.toggleTrackFavorite(track.id) },
            onAddToPlaylist = { track -> addToPlaylistTarget = AddToPlaylistTarget.SingleTrack(track) },
            onInspectPurity = { track ->
                viewModel.inspectPurity(
                    filePath = track.filePath,
                    trackTitle = track.title,
                    startSecs = track.startSecs.takeIf { it > 0.0 || track.endSecs != null },
                    endSecs = track.endSecs,
                )
            },
            onDeleteTrack = { track -> deleteConfirmTarget = DeleteConfirmTarget.Track(track) },
            onOpenMoreDialog = { track -> contextTarget = ContextTarget.Track(track, albumsById[track.albumId]) },
        )
    }

    // Layered BackHandler Stack:
    // 1. Multi-select -> 2. Album detail -> 3. Clear search text FIRST ->
    // 4. Collapse Search/Spec drawers -> 5. Artist detail -> 6. Active playlist ->
    // 7. Folder parent -> 8. Non-albums tab back to albums
    val isInArtistDetail = effectiveSubTab == "artists" && libraryState.selectedArtistName != null
    val isInActivePlaylist = effectiveSubTab == "fav_playlists" &&
        favPlaylistSegment == "playlists" &&
        playlistDetailOpen &&
        activePlaylist != null
    val isInSmartCollectionDetail = effectiveSubTab == "fav_playlists" &&
        favPlaylistSegment == "smart" &&
        smartCollectionsState.selectedCollection != null
    val canNavigateFolderUp = effectiveSubTab == "folders" &&
        (libraryState.folderCurrentPath.isNotEmpty() || libraryState.folderParentPath != null)
    val hasActiveSearch = searchDraft.isNotEmpty() || libraryState.searchQuery.isNotEmpty()

    val shouldInterceptBack = libraryState.multiSelectActive ||
        libraryState.selectedAlbum != null ||
        hasActiveSearch ||
        searchExpanded ||
        specMatrixExpanded ||
        isInArtistDetail ||
        isInActivePlaylist ||
        isInSmartCollectionDetail ||
        canNavigateFolderUp ||
        effectiveSubTab != "albums"

    BackHandler(enabled = shouldInterceptBack) {
        when {
            libraryState.multiSelectActive -> {
                viewModel.clearLibrarySelection()
                viewModel.setLibraryMultiSelect(false)
            }
            libraryState.selectedAlbum != null -> {
                handleAlbumDetailBack()
            }
            hasActiveSearch -> {
                searchDraft = ""
                viewModel.setLibrarySearchQuery("")
            }
            searchExpanded || specMatrixExpanded -> {
                searchExpanded = false
                specMatrixExpanded = false
            }
            isInArtistDetail -> {
                viewModel.closeLibraryArtist()
            }
            isInActivePlaylist -> {
                playlistDetailOpen = false
            }
            isInSmartCollectionDetail -> {
                viewModel.closeSmartCollectionDetail()
            }
            canNavigateFolderUp -> {
                navigateToFolder(libraryState.folderParentPath.orEmpty())
            }
            effectiveSubTab != "albums" -> {
                viewModel.setLibrarySubTab("albums")
            }
        }
    }

    val totalSelectedCount = libraryState.selectedAlbumIds.size + libraryState.selectedTrackIds.size
    val allVisibleSelected = remember(
        libraryState.multiSelectActive,
        libraryState.selectedAlbum,
        libraryState.selectedAlbumTracks,
        libraryState.selectedDiscNo,
        effectiveSubTab,
        favPlaylistSegment,
        libraryState.selectedAlbumIds,
        libraryState.selectedTrackIds,
        displayedAlbums,
        displayedPagedTracks,
        filteredFolderAlbums,
        favoriteAlbums,
        favoriteTracks,
        libraryState.activePlaylistTracks,
        isInActivePlaylist,
    ) {
        if (!libraryState.multiSelectActive || totalSelectedCount == 0) {
            false
        } else if (libraryState.selectedAlbum != null) {
            val discTracks = if (libraryState.selectedDiscNo == null) {
                libraryState.selectedAlbumTracks
            } else {
                libraryState.selectedAlbumTracks.filter { it.discNo.coerceIn(1, 64) == libraryState.selectedDiscNo }
            }
            discTracks.isNotEmpty() && discTracks.all { it.id in libraryState.selectedTrackIds }
        } else {
            when (effectiveSubTab) {
                "tracks" -> displayedPagedTracks.isNotEmpty() &&
                    displayedPagedTracks.all { it.id in libraryState.selectedTrackIds }
                "folders" -> filteredFolderAlbums.isNotEmpty() &&
                    filteredFolderAlbums.all { it.id in libraryState.selectedAlbumIds }
                "fav_playlists" -> if (favPlaylistSegment == "playlists") {
                    isInActivePlaylist &&
                        libraryState.activePlaylistTracks.isNotEmpty() &&
                        libraryState.activePlaylistTracks.all { it.id in libraryState.selectedTrackIds }
                } else {
                    (favoriteAlbums.isNotEmpty() || favoriteTracks.isNotEmpty()) &&
                        favoriteAlbums.all { it.id in libraryState.selectedAlbumIds } &&
                        favoriteTracks.all { it.id in libraryState.selectedTrackIds }
                }
                else -> displayedAlbums.isNotEmpty() &&
                    displayedAlbums.all { it.id in libraryState.selectedAlbumIds }
            }
        }
    }

    // 46dp Scroll-Away Toolbar state (collapses smoothly to 0dp on downward browse scroll)
    val density = LocalDensity.current
    val toolbarHeightPx = remember(density) { with(density) { 46.dp.toPx() } }
    var toolbarOffsetHeightPx by remember { mutableFloatStateOf(0f) }
    var toolbarSnapJob by remember { mutableStateOf<Job?>(null) }

    val toolbarPinnedOpen = uiPrefs.bottomThumbMode ||
        searchExpanded ||
        specMatrixExpanded ||
        libraryState.multiSelectActive ||
        isInArtistDetail ||
        isInActivePlaylist

    LaunchedEffect(
        effectiveSubTab,
        favPlaylistSegment,
        historySegment,
        toolbarPinnedOpen,
        uiPrefs.bottomThumbMode,
        libraryState.folderCurrentPath,
    ) {
        toolbarSnapJob?.cancel()
        toolbarOffsetHeightPx = 0f
    }

    val activeListCanScrollState = remember(
        effectiveSubTab,
        favPlaylistSegment,
        albumGridState,
        artistsListState,
        artistDetailGridState,
        allTracksListState,
        folderGridState,
        historyListState,
        favoritesGridState,
        playlistsOverviewListState,
        playlistTracksListState,
        isInArtistDetail,
        isInActivePlaylist,
    ) {
        derivedStateOf {
            when (effectiveSubTab) {
                "albums" -> albumGridState.canScrollForward || albumGridState.canScrollBackward
                "artists" -> if (isInArtistDetail) {
                    artistDetailGridState.canScrollForward || artistDetailGridState.canScrollBackward
                } else {
                    artistsListState.canScrollForward || artistsListState.canScrollBackward
                }
                "tracks" -> allTracksListState.canScrollForward || allTracksListState.canScrollBackward
                "folders" -> folderGridState.canScrollForward || folderGridState.canScrollBackward
                "history" -> historyListState.canScrollForward || historyListState.canScrollBackward
                "fav_playlists" -> when {
                    favPlaylistSegment == "favorites" ->
                        favoritesGridState.canScrollForward || favoritesGridState.canScrollBackward
                    isInActivePlaylist ->
                        playlistTracksListState.canScrollForward || playlistTracksListState.canScrollBackward
                    else ->
                        playlistsOverviewListState.canScrollForward || playlistsOverviewListState.canScrollBackward
                }
                else -> true
            }
        }
    }

    val libraryNestedScrollConnection = remember(toolbarHeightPx, toolbarPinnedOpen, coroutineScope, activeListCanScrollState) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (toolbarPinnedOpen || toolbarHeightPx <= 0f) return Offset.Zero
                val deltaY = available.y
                if (deltaY == 0f) return Offset.Zero
                if (deltaY < 0f && !activeListCanScrollState.value) return Offset.Zero
                toolbarSnapJob?.cancel()
                val prev = toolbarOffsetHeightPx
                val next = (prev + deltaY).coerceIn(-toolbarHeightPx, 0f)
                val consumed = next - prev
                if (consumed != 0f) {
                    toolbarOffsetHeightPx = next
                }
                return Offset(0f, consumed)
            }

            override suspend fun onPostFling(consumed: Velocity, available: Velocity): Velocity {
                if (!toolbarPinnedOpen && toolbarHeightPx > 0f) {
                    val cur = toolbarOffsetHeightPx
                    if (cur < 0f && cur > -toolbarHeightPx) {
                        val target = if (cur < -toolbarHeightPx * 0.5f) -toolbarHeightPx else 0f
                        toolbarSnapJob?.cancel()
                        toolbarSnapJob = coroutineScope.launch {
                            animate(
                                initialValue = cur,
                                targetValue = target,
                            ) { value, _ ->
                                toolbarOffsetHeightPx = value
                            }
                        }
                    }
                }
                return Velocity.Zero
            }
        }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(DapColors.bg)
            .imePadding(),
    ) {
        if (uiPrefs.splitDeckMode) {
            SplitDeckCompactTransport(
                viewModel = viewModel,
                fallbackAlbum = libraryState.selectedAlbum ?: displayedAlbums.firstOrNull(),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 136.dp),
            )
            HorizontalDivider(thickness = 1.dp, color = DapColors.border)
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            if (libraryState.selectedAlbum != null) {
                val album = libraryState.selectedAlbum!!
                val detailOverflowCallbacks = remember(trackOverflowCallbacks, album) {
                    trackOverflowCallbacks.copy(
                        onOpenMoreDialog = { track -> contextTarget = ContextTarget.Track(track, album) },
                    )
                }
                val matchesDirectNavReturn = albumDetailBackStack.isEmpty() &&
                    topNavReturnTarget?.enteredLibraryAlbumId != null &&
                    album.id == topNavReturnTarget?.enteredLibraryAlbumId
                val albumDetailBackLabel = when {
                    albumDetailBackStack.isNotEmpty() -> "返回上一版本"
                    matchesDirectNavReturn && topNavReturnTarget?.nowPlayingExpanded == true -> "返回播放页"
                    matchesDirectNavReturn && topNavReturnTarget?.tab == DapTab.DOWNLOADS -> "返回下载任务"
                    effectiveSubTab == "artists" -> "返回艺人"
                    effectiveSubTab == "folders" -> "返回目录"
                    effectiveSubTab == "fav_playlists" -> "返回收藏"
                    else -> "返回专辑列表"
                }
                HierarchicalAlbumDetailView(
                    album = album,
                    tracks = libraryState.selectedAlbumTracks,
                    alternateEditions = libraryState.selectedAlbumAlternateEditions,
                    selectedDiscNo = libraryState.selectedDiscNo,
                    playStat = libraryState.playStats[album.id],
                    currentPlayingTrackId = currentPlayingTrackId,
                    isPlaying = isPlaying,
                    multiSelectActive = libraryState.multiSelectActive,
                    selectedTrackIds = libraryState.selectedTrackIds,
                    backLabel = albumDetailBackLabel,
                    trackOverflowCallbacks = detailOverflowCallbacks,
                    onBack = ::handleAlbumDetailBack,
                    onSelectDisc = viewModel::selectAlbumDisc,
                    onPlayAlbum = { viewModel.playAlbumById(album.id) },
                    onPlayQueue = { queueTracks ->
                        queueTracks.firstOrNull()?.let { first ->
                            viewModel.playTrack(first, queueTracks)
                        }
                    },
                    onToggleAlbumFavorite = { viewModel.toggleAlbumFavorite(album.id) },
                    onToggleMultiSelect = {
                        val next = !libraryState.multiSelectActive
                        if (!next) viewModel.clearLibrarySelection()
                        viewModel.setLibraryMultiSelect(next)
                    },
                    onOpenAlbumContextMenu = { contextTarget = ContextTarget.Album(album) },
                    onPlayTrack = { track, queue -> viewModel.playTrack(track, queue) },
                    onToggleTrackSelection = viewModel::toggleTrackSelection,
                    onOpenAlternateEdition = { other -> openAlternateEdition(album, other) },
                    onCompareWithEdition = { other ->
                        viewModel.compareAlbumWithEdition(album, other)
                    },
                    onOpenCueSplit = viewModel::openCueSplitterWithPath,
                    onOpenSacdIso = viewModel::openSacdExtractorWithPath,
                    bottomContentPadding = bottomContentPadding,
                    modifier = Modifier.fillMaxSize(),
                )
            } else {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .then(
                            if (uiPrefs.bottomThumbMode && effectiveSubTab != "pc") {
                                Modifier
                            } else {
                                Modifier.nestedScroll(libraryNestedScrollConnection)
                            },
                        ),
                ) {
                    // Pinned 44dp 6-Tab Bar + 44dp Icon-Only Scan Button (fits 375dp with 0% clipping)
                    LibrarySubTabBar(
                        effectiveSubTab = effectiveSubTab,
                        isScanning = isScanning,
                        onSelectSubTab = { tab ->
                            toolbarSnapJob?.cancel()
                            toolbarOffsetHeightPx = 0f
                            if (tab == effectiveSubTab) return@LibrarySubTabBar
                            if (libraryState.multiSelectActive) {
                                viewModel.clearLibrarySelection()
                                viewModel.setLibraryMultiSelect(false)
                            }
                            if (tab == "fav_playlists") {
                                viewModel.setLibrarySubTab(favPlaylistSegment)
                            } else {
                                viewModel.setLibrarySubTab(tab)
                            }
                        },
                        onStartScan = { viewModel.scanLibrary(incremental = true) },
                        onCancelScan = viewModel::cancelLibraryScan,
                    )

                    LiveScanProgressStrip(
                        viewModel = viewModel,
                        onCancel = viewModel::cancelLibraryScan,
                    )

                    if (!hasAllFilesAccess && libraryState.albums.isEmpty() && displayedAlbums.isEmpty()) {
                        AllFilesAccessPromptStrip(
                            onRequestAccess = {
                                if (onRequestAllFilesAccess != null) {
                                    onRequestAllFilesAccess()
                                } else {
                                    viewModel.pushToast("请在系统设置中授予「所有文件访问权限」后重新扫描", ToastTone.WARNING)
                                }
                            },
                        )
                    }

                    // ONE 46dp Scroll-Away Toolbar (collapses cleanly to 0dp while browsing; hidden on PC wireless tab)
                    if (!uiPrefs.bottomThumbMode && effectiveSubTab != "pc") {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clipToBounds()
                                .layout { measurable, constraints ->
                                    val placeable = measurable.measure(constraints)
                                    val offsetPx = if (toolbarPinnedOpen) 0 else toolbarOffsetHeightPx.roundToInt()
                                    val visibleHeight = (placeable.height + offsetPx).coerceIn(0, placeable.height)
                                    layout(placeable.width, visibleHeight) {
                                        placeable.placeRelative(0, visibleHeight - placeable.height)
                                    }
                                },
                        ) {
                            LibraryScrollAwayToolbar(
                                libraryState = libraryState,
                                effectiveSubTab = effectiveSubTab,
                                normalizedSortMode = normalizedSortMode,
                                displayedAlbumsTotal = displayedAlbumsTotal,
                                displayedTracksTotal = displayedTracksTotal,
                                folderSubDirCount = filteredFolderSubDirs.size,
                                folderAlbumCount = filteredFolderAlbums.size,
                                favPlaylistSegment = favPlaylistSegment,
                                historySegment = historySegment,
                                isInActivePlaylist = isInActivePlaylist,
                                searchExpanded = searchExpanded,
                                hasActiveSearch = hasActiveSearch,
                                specMatrixExpanded = specMatrixExpanded,
                                activeFilterCount = activeFilterCount,
                                isBottomDocked = false,
                                onSelectFavPlaylistSegment = { seg ->
                                    favPlaylistSegment = seg
                                    if (seg == "favorites") viewModel.refreshFavoriteTracks()
                                    if (seg == "smart") viewModel.refreshSmartCollections()
                                },
                                onSelectHistorySegment = { historySegment = it },
                                onRefreshHistory = viewModel::refreshPlayHistory,
                                onToggleSearch = {
                                    toolbarSnapJob?.cancel()
                                    toolbarOffsetHeightPx = 0f
                                    searchExpanded = !searchExpanded
                                },
                                onToggleSpecMatrix = {
                                    toolbarSnapJob?.cancel()
                                    toolbarOffsetHeightPx = 0f
                                    specMatrixExpanded = !specMatrixExpanded
                                },
                                onOpenSortPicker = { showSortPicker = true },
                                onToggleGridColumns = {
                                    viewModel.setLibraryGridColumns(if (libraryState.gridColumns == 2) 3 else 2)
                                },
                                onToggleMultiSelect = {
                                    val next = !libraryState.multiSelectActive
                                    if (!next) viewModel.clearLibrarySelection()
                                    viewModel.setLibraryMultiSelect(next)
                                },
                                onOpenDedup = {
                                    viewModel.openLibraryDedupSheet(if (effectiveSubTab == "tracks") "tracks" else "albums")
                                },
                            )
                        }

                        if (effectiveSubTab != "history") {
                            LibraryExpandableSearchAndSpecDock(
                                query = searchDraft,
                                searchExpanded = searchExpanded,
                                specMatrixExpanded = specMatrixExpanded,
                                resTierFilter = libraryState.resTierFilter,
                                containerFilter = libraryState.containerFilter,
                                activeFilterCount = activeFilterCount,
                                onQueryChange = { searchDraft = it },
                                onCommitQuery = { viewModel.setLibrarySearchQuery(searchDraft) },
                                onCloseSearch = { searchExpanded = false },
                                onResTierChange = viewModel::setLibraryResTierFilter,
                                onContainerChange = viewModel::setLibraryContainerFilter,
                                onResetSpecFilters = viewModel::resetLibrarySpecFilters,
                                isBottomDocked = false,
                            )
                        }
                    }

                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f),
                    ) {
                        val showOmniSearch = libraryState.searchQuery.isNotBlank() &&
                            libraryState.selectedArtistName == null &&
                            !libraryState.multiSelectActive &&
                            effectiveSubTab != "history" &&
                            effectiveSubTab != "pc" &&
                            !(effectiveSubTab == "fav_playlists" && isInActivePlaylist)

                        if (showOmniSearch) {
                            LibraryOmniSearchResultsView(
                                omniState = omniSearchState,
                                currentPlayingTrackId = currentPlayingTrackId,
                                isPlaying = isPlaying,
                                trackOverflowCallbacks = trackOverflowCallbacks,
                                bottomContentPadding = bottomContentPadding,
                                onOpenArtist = { artist ->
                                    searchDraft = ""
                                    viewModel.setLibrarySearchQuery("")
                                    viewModel.setLibrarySubTab("artists")
                                    viewModel.openLibraryArtist(artist.name)
                                },
                                onOpenAlbum = ::enterAlbumDetail,
                                onPlayTrack = { track, allMatchedTracks ->
                                    viewModel.playTrack(track, allMatchedTracks)
                                },
                                onClearSearch = {
                                    searchDraft = ""
                                    viewModel.setLibrarySearchQuery("")
                                },
                            )
                        } else when (effectiveSubTab) {
                            "artists" -> {
                                val selectedArtist = libraryState.selectedArtistName
                                if (selectedArtist != null) {
                                    ArtistDetailView(
                                        artistName = selectedArtist,
                                        albums = libraryState.selectedArtistAlbums,
                                        tracks = libraryState.selectedArtistTracks,
                                        gridColumns = libraryState.gridColumns,
                                        gridState = artistDetailGridState,
                                        playStats = libraryState.playStats,
                                        currentPlayingTrackId = currentPlayingTrackId,
                                        isPlaying = isPlaying,
                                        multiSelectActive = libraryState.multiSelectActive,
                                        selectedAlbumIds = libraryState.selectedAlbumIds,
                                        selectedTrackIds = libraryState.selectedTrackIds,
                                        trackOverflowCallbacks = trackOverflowCallbacks,
                                        bottomContentPadding = bottomContentPadding,
                                        onBack = viewModel::closeLibraryArtist,
                                        onPlayAll = { viewModel.playArtistTracks(selectedArtist, null) },
                                        onOpenAlbum = ::enterAlbumDetail,
                                        onToggleAlbumSelection = viewModel::toggleAlbumSelection,
                                        onAlbumLongPress = { contextTarget = ContextTarget.Album(it) },
                                        onPlayTrack = { track -> viewModel.playArtistTracks(selectedArtist, track) },
                                        onToggleTrackSelection = viewModel::toggleTrackSelection,
                                    )
                                } else {
                                    ArtistsSubView(
                                        artists = libraryState.artists,
                                        artistDimension = libraryState.artistDimension,
                                        totalArtists = libraryState.artistsTotal,
                                        loading = libraryState.artistsLoading,
                                        hasMore = libraryState.hasMoreArtists,
                                        artistAlphaBuckets = libraryState.artistAlphaBuckets,
                                        activeAlphaBucket = activeArtistAlphaBucket,
                                        listState = artistsListState,
                                        bottomContentPadding = bottomContentPadding,
                                        onSelectDimension = { dim ->
                                            activeArtistAlphaBucket = null
                                            viewModel.setArtistDimension(dim)
                                        },
                                        onLoadMore = { viewModel.loadArtistsPage(reset = false) },
                                        onSelectAlphaBucket = { bucket ->
                                            activeArtistAlphaBucket = bucket
                                            val localMap = PinyinAlphaIndexer.buildBucketFirstIndexMap(libraryState.artists) { it.name }
                                            val localIdx = localMap[bucket]
                                            val sqlOffset = libraryState.artistAlphaBuckets[bucket]
                                            if (localIdx != null && (!libraryState.hasMoreArtists || sqlOffset == null || sqlOffset == localIdx)) {
                                                coroutineScope.launch { artistsListState.scrollToItem(localIdx) }
                                            } else {
                                                pendingArtistJumpBucket = bucket
                                                viewModel.jumpArtistsToAlphaBucket(bucket)
                                            }
                                        },
                                        onOpenArtist = { viewModel.openLibraryArtist(it.name) },
                                        onStartScan = { viewModel.scanLibrary(incremental = true) },
                                    )
                                }
                            }

                            "tracks" -> AllTracksPagedView(
                                tracks = displayedPagedTracks,
                                totalTracks = displayedTracksTotal,
                                loading = libraryState.pagedTracksLoading,
                                hasMore = libraryState.hasMoreTracks,
                                zeroImageMode = uiPrefs.zeroImageTrackMode,
                                sortMode = normalizedSortMode,
                                trackAlphaBuckets = libraryState.trackAlphaBuckets,
                                currentPlayingTrackId = currentPlayingTrackId,
                                isPlaying = isPlaying,
                                multiSelectActive = libraryState.multiSelectActive,
                                selectedTrackIds = libraryState.selectedTrackIds,
                                listState = allTracksListState,
                                trackOverflowCallbacks = trackOverflowCallbacks,
                                bottomContentPadding = bottomContentPadding,
                                onLoadMore = { viewModel.loadTracksPage(reset = false) },
                                onEnsureTitleSort = { viewModel.setLibrarySortMode("title") },
                                onJumpToAlphaBucket = viewModel::jumpTracksToAlphaBucket,
                                onPlayTrack = viewModel::playFilteredTracks,
                                onToggleTrackSelection = viewModel::toggleTrackSelection,
                            )

                            "folders" -> FoldersSubView(
                                currentPath = libraryState.folderCurrentPath,
                                parentPath = libraryState.folderParentPath,
                                subDirs = filteredFolderSubDirs,
                                folderAlbums = filteredFolderAlbums,
                                gridColumns = libraryState.gridColumns,
                                gridState = folderGridState,
                                playStats = libraryState.playStats,
                                multiSelectActive = libraryState.multiSelectActive,
                                selectedAlbumIds = libraryState.selectedAlbumIds,
                                bottomContentPadding = bottomContentPadding,
                                onNavigateFolder = ::navigateToFolder,
                                onPlayFolder = ::playFolderEntry,
                                onOpenAlbum = ::enterAlbumDetail,
                                onToggleAlbumSelection = viewModel::toggleAlbumSelection,
                                onAlbumLongPress = { contextTarget = ContextTarget.Album(it) },
                                onStartScan = { viewModel.scanLibrary(incremental = true) },
                            )

                            "history" -> HistorySubView(
                                segment = historySegment,
                                playHistory = libraryState.playHistory,
                                mostPlayedTracks = libraryState.mostPlayedTracks,
                                loading = libraryState.historyLoading,
                                listState = historyListState,
                                bottomContentPadding = bottomContentPadding,
                                onPlayHistoryEntry = viewModel::playHistoryEntry,
                                onPlayMostPlayed = viewModel::playMostPlayedTrack,
                            )

                            "fav_playlists" -> when (favPlaylistSegment) {
                                "favorites" -> FavoritesSubView(
                                    favoriteAlbums = favoriteAlbums,
                                    favoriteTracks = favoriteTracks,
                                    gridColumns = libraryState.gridColumns,
                                    gridState = favoritesGridState,
                                    playStats = libraryState.playStats,
                                    currentPlayingTrackId = currentPlayingTrackId,
                                    isPlaying = isPlaying,
                                    multiSelectActive = libraryState.multiSelectActive,
                                    selectedAlbumIds = libraryState.selectedAlbumIds,
                                    selectedTrackIds = libraryState.selectedTrackIds,
                                    trackOverflowCallbacks = trackOverflowCallbacks,
                                    bottomContentPadding = bottomContentPadding,
                                    onOpenAlbum = ::enterAlbumDetail,
                                    onToggleAlbumSelection = viewModel::toggleAlbumSelection,
                                    onAlbumLongPress = { contextTarget = ContextTarget.Album(it) },
                                    onPlayTrack = { track -> viewModel.playTrack(track, favoriteTracks) },
                                    onPlayAllFavoriteTracks = {
                                        favoriteTracks.firstOrNull()?.let { first ->
                                            viewModel.playTrack(first, favoriteTracks)
                                        }
                                    },
                                    onToggleTrackSelection = viewModel::toggleTrackSelection,
                                )

                                "smart" -> SmartCollectionsSubView(
                                    state = smartCollectionsState,
                                    gridColumns = libraryState.gridColumns,
                                    playStats = libraryState.playStats,
                                    bottomContentPadding = bottomContentPadding,
                                    onRefresh = viewModel::refreshSmartCollections,
                                    onOpenCollection = viewModel::openSmartCollection,
                                    onBackToList = viewModel::closeSmartCollectionDetail,
                                    onPlayCollection = viewModel::playSmartCollection,
                                    onOpenAlbum = ::enterAlbumDetail,
                                    onAlbumLongPress = { contextTarget = ContextTarget.Album(it) },
                                    onSaveCustomCollection = { name, rule ->
                                        viewModel.saveSmartCollection(name, rule)
                                    },
                                    onDeleteCustomCollection = viewModel::deleteSmartCollection,
                                )

                                else -> PlaylistsSubView(
                                    playlists = libraryState.playlists,
                                    activePlaylist = activePlaylist,
                                    playlistDetailOpen = playlistDetailOpen,
                                    activePlaylistTracks = libraryState.activePlaylistTracks,
                                    searchQuery = libraryState.searchQuery,
                                    resTierFilter = libraryState.resTierFilter,
                                    containerFilter = libraryState.containerFilter,
                                    currentPlayingTrackId = currentPlayingTrackId,
                                    isPlaying = isPlaying,
                                    multiSelectActive = libraryState.multiSelectActive,
                                    selectedTrackIds = libraryState.selectedTrackIds,
                                    overviewListState = playlistsOverviewListState,
                                    tracksListState = playlistTracksListState,
                                    trackOverflowCallbacks = trackOverflowCallbacks,
                                    bottomContentPadding = bottomContentPadding,
                                    onOpenPlaylist = { playlistId ->
                                        playlistDetailOpen = true
                                        viewModel.openPlaylist(playlistId)
                                    },
                                    onBackToOverview = { playlistDetailOpen = false },
                                    onCreatePlaylistClick = { showCreatePlaylistDialog = true },
                                    onSaveQueueAsPlaylist = {
                                        val label = "播放队列 ${libraryState.playlists.size + 1}"
                                        viewModel.saveQueueAsPlaylist(label)
                                    },
                                    onExportActiveOrQueueM3u8 = {
                                        viewModel.exportPlaylistM3u8(libraryState.activePlaylistId)
                                    },
                                    onExportPlaylistM3u8 = { playlistId ->
                                        viewModel.exportPlaylistM3u8(playlistId)
                                    },
                                    onRenamePlaylistClick = { pl -> renamePlaylistTarget = pl },
                                    onDeletePlaylistClick = { pl -> deletePlaylistTarget = pl },
                                    onPlayTrack = { track, queue -> viewModel.playTrack(track, queue) },
                                    onToggleTrackSelection = viewModel::toggleTrackSelection,
                                    onRemoveTrackFromPlaylist = { playlistId, trackId ->
                                        viewModel.removeTrackFromPlaylist(playlistId, trackId)
                                    },
                                )
                            }

                            "pc" -> PcHomeLibrarySubView(
                                viewModel = viewModel,
                                gridColumns = libraryState.gridColumns,
                                bottomContentPadding = bottomContentPadding,
                            )

                            else -> AlbumsGridWithAlphaRail(
                                albums = displayedAlbums,
                                totalAlbums = displayedAlbumsTotal,
                                loading = usePagedAlbums && libraryState.pagedAlbumsLoading,
                                hasMore = usePagedAlbums && libraryState.hasMoreAlbums,
                                gridColumns = libraryState.gridColumns,
                                gridState = albumGridState,
                                playStats = libraryState.playStats,
                                sortMode = normalizedSortMode,
                                sqlAlphaBuckets = libraryState.albumAlphaBuckets,
                                localAlphaIndexMap = localAlbumAlphaIndexMap,
                                activeAlphaBucket = activeAlbumAlphaBucket,
                                multiSelectActive = libraryState.multiSelectActive,
                                selectedAlbumIds = libraryState.selectedAlbumIds,
                                bottomContentPadding = bottomContentPadding,
                                onLoadMore = { if (usePagedAlbums) viewModel.loadAlbumsPage(reset = false) },
                                onSelectAlphaBucket = { bucket ->
                                    activeAlbumAlphaBucket = bucket
                                    val supportsAlpha = normalizedSortMode == "title" || normalizedSortMode == "artist"
                                    if (!supportsAlpha) {
                                        pendingAlbumJumpBucket = bucket
                                        viewModel.setLibrarySortMode("title")
                                    } else {
                                        val localIdx = localAlbumAlphaIndexMap[bucket]
                                        val sqlOffset = libraryState.albumAlphaBuckets[bucket]
                                        if (!usePagedAlbums ||
                                            (localIdx != null && (!libraryState.hasMoreAlbums || sqlOffset == null || sqlOffset == localIdx))
                                        ) {
                                            if (localIdx != null) {
                                                coroutineScope.launch { albumGridState.scrollToItem(localIdx) }
                                            }
                                        } else {
                                            pendingAlbumJumpBucket = bucket
                                            viewModel.jumpAlbumsToAlphaBucket(bucket)
                                        }
                                    }
                                },
                                onOpenAlbum = ::enterAlbumDetail,
                                onToggleAlbumSelection = viewModel::toggleAlbumSelection,
                                onAlbumLongPress = { contextTarget = ContextTarget.Album(it) },
                                onStartScan = { viewModel.scanLibrary(incremental = true) },
                            )
                        }
                    }

                    if (uiPrefs.bottomThumbMode && effectiveSubTab != "pc") {
                        if (!libraryState.multiSelectActive && effectiveSubTab != "history") {
                            LibraryExpandableSearchAndSpecDock(
                                query = searchDraft,
                                searchExpanded = searchExpanded,
                                specMatrixExpanded = specMatrixExpanded,
                                resTierFilter = libraryState.resTierFilter,
                                containerFilter = libraryState.containerFilter,
                                activeFilterCount = activeFilterCount,
                                onQueryChange = { searchDraft = it },
                                onCommitQuery = { viewModel.setLibrarySearchQuery(searchDraft) },
                                onCloseSearch = { searchExpanded = false },
                                onResTierChange = viewModel::setLibraryResTierFilter,
                                onContainerChange = viewModel::setLibraryContainerFilter,
                                onResetSpecFilters = viewModel::resetLibrarySpecFilters,
                                isBottomDocked = true,
                            )
                        }
                        LibraryScrollAwayToolbar(
                            libraryState = libraryState,
                            effectiveSubTab = effectiveSubTab,
                            normalizedSortMode = normalizedSortMode,
                            displayedAlbumsTotal = displayedAlbumsTotal,
                            displayedTracksTotal = displayedTracksTotal,
                            folderSubDirCount = filteredFolderSubDirs.size,
                            folderAlbumCount = filteredFolderAlbums.size,
                            favPlaylistSegment = favPlaylistSegment,
                            historySegment = historySegment,
                            isInActivePlaylist = isInActivePlaylist,
                            searchExpanded = searchExpanded,
                            hasActiveSearch = hasActiveSearch,
                            specMatrixExpanded = specMatrixExpanded,
                            activeFilterCount = activeFilterCount,
                            isBottomDocked = true,
                            onSelectFavPlaylistSegment = { seg ->
                                favPlaylistSegment = seg
                                if (seg == "favorites") viewModel.refreshFavoriteTracks()
                                if (seg == "smart") viewModel.refreshSmartCollections()
                            },
                            onSelectHistorySegment = { historySegment = it },
                            onRefreshHistory = viewModel::refreshPlayHistory,
                            onToggleSearch = {
                                toolbarSnapJob?.cancel()
                                toolbarOffsetHeightPx = 0f
                                searchExpanded = !searchExpanded
                            },
                            onToggleSpecMatrix = {
                                toolbarSnapJob?.cancel()
                                toolbarOffsetHeightPx = 0f
                                specMatrixExpanded = !specMatrixExpanded
                            },
                            onOpenSortPicker = { showSortPicker = true },
                            onToggleGridColumns = {
                                viewModel.setLibraryGridColumns(if (libraryState.gridColumns == 2) 3 else 2)
                            },
                            onToggleMultiSelect = {
                                val next = !libraryState.multiSelectActive
                                if (!next) viewModel.clearLibrarySelection()
                                viewModel.setLibraryMultiSelect(next)
                            },
                            onOpenDedup = {
                                viewModel.openLibraryDedupSheet(if (effectiveSubTab == "tracks") "tracks" else "albums")
                            },
                        )
                    }
                }
            }
        }

        if (libraryState.multiSelectActive) {
            MultiSelectBatchActionBar(
                selectedCount = totalSelectedCount,
                allVisibleSelected = allVisibleSelected,
                onToggleSelectAll = {
                    if (allVisibleSelected) {
                        viewModel.clearLibrarySelection()
                    } else {
                        viewModel.selectAllVisibleLibraryItems()
                    }
                },
                onPlaySelectedNow = {
                    if (totalSelectedCount > 0) {
                        viewModel.playSelectedLibraryItems(playNext = false)
                        viewModel.setLibraryMultiSelect(false)
                    }
                },
                onPlaySelectedNext = {
                    if (totalSelectedCount > 0) {
                        viewModel.playSelectedLibraryItems(playNext = true)
                        viewModel.setLibraryMultiSelect(false)
                    }
                },
                onAddSelectedToPlaylist = {
                    if (totalSelectedCount > 0) {
                        addToPlaylistTarget = AddToPlaylistTarget.Batch(
                            trackIds = libraryState.selectedTrackIds.toList(),
                            albumIds = libraryState.selectedAlbumIds.toList(),
                        )
                    }
                },
                onDeleteSelected = {
                    if (totalSelectedCount > 0) {
                        deleteConfirmTarget = DeleteConfirmTarget.Batch(
                            trackIds = libraryState.selectedTrackIds.toList(),
                            albumIds = libraryState.selectedAlbumIds.toList(),
                        )
                    }
                },
            )
        }
    }

    if (showSortPicker) {
        SortModePickerDialog(
            currentSortMode = normalizedSortMode,
            onDismiss = { showSortPicker = false },
            onSelect = { mode ->
                showSortPicker = false
                activeAlbumAlphaBucket = null
                activeArtistAlphaBucket = null
                viewModel.setLibrarySortMode(mode)
            },
        )
    }

    contextTarget?.let { target ->
        LibraryContextMenuDialog(
            target = target,
            onDismiss = { contextTarget = null },
            onPlayAlbumNow = {
                contextTarget = null
                if (target is ContextTarget.Album) {
                    viewModel.playAlbumById(target.album.id, playNext = false, appendQueue = false)
                }
            },
            onPlayNext = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> viewModel.playNext(listOf(target.track))
                    is ContextTarget.Album ->
                        viewModel.playAlbumById(target.album.id, playNext = true, appendQueue = false)
                }
            },
            onAppendQueue = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> viewModel.appendToQueue(listOf(target.track))
                    is ContextTarget.Album ->
                        viewModel.playAlbumById(target.album.id, playNext = false, appendQueue = true)
                }
            },
            onAddToPlaylist = {
                contextTarget = null
                addToPlaylistTarget = when (target) {
                    is ContextTarget.Track -> AddToPlaylistTarget.SingleTrack(target.track)
                    is ContextTarget.Album -> AddToPlaylistTarget.SingleAlbum(target.album)
                }
            },
            onSetAbSlotA = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> viewModel.setAbTrackA(target.track)
                    is ContextTarget.Album -> {
                        val cached = findCachedTrackForAlbum(target.album.id)
                        if (cached != null) {
                            viewModel.setAbTrackA(cached)
                        } else {
                            enterAlbumDetail(target.album)
                            viewModel.pushToast("请选择专辑内要装入对比槽 A 的曲目", ToastTone.INFO)
                        }
                    }
                }
            },
            onSetAbSlotB = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> viewModel.setAbTrackB(target.track)
                    is ContextTarget.Album -> {
                        val cached = findCachedTrackForAlbum(target.album.id)
                        if (cached != null) {
                            viewModel.setAbTrackB(cached)
                        } else {
                            enterAlbumDetail(target.album)
                            viewModel.pushToast("请选择专辑内要装入对比槽 B 的曲目", ToastTone.INFO)
                        }
                    }
                }
            },
            onInspectPurity = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> viewModel.inspectPurity(
                        filePath = target.track.filePath,
                        trackTitle = target.track.title,
                        startSecs = target.track.startSecs.takeIf { it > 0.0 || target.track.endSecs != null },
                        endSecs = target.track.endSecs,
                        folderPath = target.parentAlbum?.folderPath.orEmpty(),
                    )
                    is ContextTarget.Album -> {
                        val cached = findCachedTrackForAlbum(target.album.id)
                        when {
                            cached != null -> viewModel.inspectPurity(
                                filePath = cached.filePath,
                                trackTitle = "${target.album.title} - ${cached.title}",
                                startSecs = cached.startSecs.takeIf { it > 0.0 || cached.endSecs != null },
                                endSecs = cached.endSecs,
                                folderPath = target.album.folderPath,
                            )
                            target.album.folderPath.endsWith(".iso", ignoreCase = true) ->
                                viewModel.inspectPurity(
                                    filePath = target.album.folderPath,
                                    trackTitle = target.album.title,
                                    folderPath = target.album.folderPath,
                                )
                            else -> {
                                viewModel.inspectAlbumRipLogs(target.album)
                            }
                        }
                    }
                }
            },
            onInspectRipLogs = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Album -> viewModel.inspectAlbumRipLogs(target.album)
                    is ContextTarget.Track -> viewModel.inspectPurity(
                        filePath = target.track.filePath,
                        trackTitle = target.track.title,
                        startSecs = target.track.startSecs.takeIf { it > 0.0 || target.track.endSecs != null },
                        endSecs = target.track.endSecs,
                        initialTab = "riplog",
                        folderPath = target.parentAlbum?.folderPath.orEmpty(),
                        albumId = target.track.albumId,
                    )
                }
            },
            onMeasureAlbumDr = {
                contextTarget = null
                val album = when (target) {
                    is ContextTarget.Album -> target.album
                    is ContextTarget.Track -> target.parentAlbum ?: albumsById[target.track.albumId]
                }
                if (album != null) {
                    viewModel.openAlbumDrMeasurement(album)
                } else {
                    viewModel.pushToast("未找到所属本地专辑信息", ToastTone.WARNING)
                }
            },
            onOpenSingleTrackTags = {
                contextTarget = null
                if (target is ContextTarget.Track) {
                    viewModel.openTrackTagEditor(target.track)
                }
            },
            onOpenCoverAndTags = {
                contextTarget = null
                val album = when (target) {
                    is ContextTarget.Album -> target.album
                    is ContextTarget.Track -> target.parentAlbum ?: albumsById[target.track.albumId]
                }
                if (album != null) {
                    viewModel.openCoverManager(album)
                } else {
                    viewModel.pushToast("未找到所属本地专辑信息", ToastTone.WARNING)
                }
            },
            onUploadAlbumToPc = {
                contextTarget = null
                if (target is ContextTarget.Album) {
                    viewModel.uploadLocalAlbumToPc(target.album.id, target.album.title)
                }
            },
            onOpenLosslessToolbox = {
                contextTarget = null
                when (target) {
                    is ContextTarget.Track -> openLosslessSplitForTrack(target.track)
                    is ContextTarget.Album -> {
                        val cached = findCachedTrackForAlbum(target.album.id)
                        val folder = target.album.folderPath.trim()
                        when {
                            cached != null && isVirtualImageSingleTrack(cached) ->
                                openLosslessSplitForTrack(cached)
                            cached != null && cached.filePath.endsWith(".dff", ignoreCase = true) ->
                                viewModel.openDffRemuxWithPath(folder.ifBlank { cached.filePath })
                            folder.endsWith(".cue", ignoreCase = true) ->
                                viewModel.openCueSplitterWithPath(folder)
                            folder.endsWith(".iso", ignoreCase = true) ->
                                viewModel.openSacdExtractorWithPath(folder)
                            target.album.formatBadge.contains("DFF", ignoreCase = true) ->
                                viewModel.openDffRemuxWithPath(folder)
                            target.album.formatBadge.contains("ISO", ignoreCase = true) ->
                                viewModel.openLosslessToolbox("sacd")
                            else -> viewModel.openLosslessToolbox("cue")
                        }
                    }
                }
            },
            onEnterMultiSelect = {
                contextTarget = null
                viewModel.setLibraryMultiSelect(true)
                when (target) {
                    is ContextTarget.Album -> viewModel.toggleAlbumSelection(target.album.id)
                    is ContextTarget.Track -> viewModel.toggleTrackSelection(target.track.id)
                }
            },
            onDeleteRequest = {
                contextTarget = null
                deleteConfirmTarget = when (target) {
                    is ContextTarget.Album -> DeleteConfirmTarget.Album(target.album)
                    is ContextTarget.Track -> DeleteConfirmTarget.Track(target.track)
                }
            },
        )
    }

    addToPlaylistTarget?.let { target ->
        AddToPlaylistDialog(
            target = target,
            playlists = libraryState.playlists,
            onDismiss = { addToPlaylistTarget = null },
            onSelectPlaylist = { playlist ->
                addToPlaylistTarget = null
                when (target) {
                    is AddToPlaylistTarget.SingleTrack ->
                        viewModel.addTracksToPlaylist(playlist.id, listOf(target.track.id))
                    is AddToPlaylistTarget.SingleAlbum ->
                        viewModel.addAlbumToPlaylist(playlist.id, target.album.id)
                    is AddToPlaylistTarget.Batch -> {
                        if (target.trackIds.isNotEmpty()) {
                            viewModel.addTracksToPlaylist(playlist.id, target.trackIds)
                        }
                        for (albumId in target.albumIds) {
                            viewModel.addAlbumToPlaylist(playlist.id, albumId)
                        }
                        viewModel.clearLibrarySelection()
                        viewModel.setLibraryMultiSelect(false)
                    }
                }
            },
            onCreatePlaylistAndAdd = { newName ->
                addToPlaylistTarget = null
                val knownIds = libraryState.playlists.mapTo(HashSet()) { it.id }
                when (target) {
                    is AddToPlaylistTarget.SingleTrack -> {
                        viewModel.createPlaylist(newName, listOf(target.track.id))
                    }
                    is AddToPlaylistTarget.SingleAlbum -> {
                        pendingPlaylistAlbumAttach = PendingPlaylistAlbumAttach(
                            playlistName = newName,
                            knownPlaylistIds = knownIds,
                            albumIds = listOf(target.album.id),
                        )
                        viewModel.createPlaylist(newName)
                    }
                    is AddToPlaylistTarget.Batch -> {
                        if (target.albumIds.isNotEmpty()) {
                            pendingPlaylistAlbumAttach = PendingPlaylistAlbumAttach(
                                playlistName = newName,
                                knownPlaylistIds = knownIds,
                                albumIds = target.albumIds,
                            )
                        }
                        viewModel.createPlaylist(newName, target.trackIds)
                        viewModel.clearLibrarySelection()
                        viewModel.setLibraryMultiSelect(false)
                    }
                }
            },
        )
    }

    deleteConfirmTarget?.let { target ->
        LibraryDeleteConfirmDialog(
            target = target,
            preferPhysicalDelete = libraryState.preferPhysicalDelete,
            onPreferPhysicalDeleteChange = viewModel::setPreferPhysicalDelete,
            onNavigateToLosslessSplit = { virtualTrack ->
                deleteConfirmTarget = null
                openLosslessSplitForTrack(virtualTrack)
            },
            onDismiss = { deleteConfirmTarget = null },
            onConfirm = { deleteFiles ->
                deleteConfirmTarget = null
                when (target) {
                    is DeleteConfirmTarget.Album -> viewModel.deleteLocalAlbum(target.album.id, deleteFiles)
                    is DeleteConfirmTarget.Track -> viewModel.deleteLocalTrack(target.track.id, deleteFiles)
                    is DeleteConfirmTarget.Batch -> {
                        viewModel.deleteLibraryBatch(
                            trackIds = target.trackIds,
                            albumIds = target.albumIds,
                            deletePhysicalFiles = deleteFiles,
                        )
                        viewModel.setLibraryMultiSelect(false)
                    }
                }
            },
        )
    }

    if (showCreatePlaylistDialog) {
        PlaylistNameInputDialog(
            dialogTitle = "新建本地歌单",
            initialName = "",
            confirmLabel = "创建",
            onDismiss = { showCreatePlaylistDialog = false },
            onConfirm = { name ->
                showCreatePlaylistDialog = false
                viewModel.createPlaylist(name)
            },
        )
    }

    renamePlaylistTarget?.let { targetPl ->
        PlaylistNameInputDialog(
            dialogTitle = "重命名歌单",
            initialName = targetPl.name,
            confirmLabel = "保存",
            onDismiss = { renamePlaylistTarget = null },
            onConfirm = { newName ->
                renamePlaylistTarget = null
                viewModel.renamePlaylist(targetPl.id, newName)
            },
        )
    }

    deletePlaylistTarget?.let { targetPl ->
        DeletePlaylistConfirmDialog(
            playlist = targetPl,
            onDismiss = { deletePlaylistTarget = null },
            onConfirm = {
                val deletingActive = libraryState.activePlaylistId == targetPl.id
                deletePlaylistTarget = null
                if (deletingActive) playlistDetailOpen = false
                viewModel.deletePlaylist(targetPl.id)
            },
        )
    }

    if (mountModals) {
        MasterPurityDialog(viewModel = viewModel)
        CoverTagEditorSheet(viewModel = viewModel)
        LosslessToolboxDialog(viewModel = viewModel)
    }
}

// ============================================================================
// Split-Deck Compact Transport Deck
// ============================================================================

@Composable
private fun SplitDeckCompactTransport(
    viewModel: AppViewModel,
    fallbackAlbum: LocalAlbum?,
    modifier: Modifier = Modifier,
) {
    val playbackMeta by viewModel.playbackMeta.collectAsStateWithLifecycle()
    val isBuffering = playbackMeta.buffering
    val hasActiveTrack = playbackMeta.hasActiveTrack
    val coverSource = if (hasActiveTrack || isBuffering) {
        playbackMeta.activeCoverPathOrUrl
    } else {
        fallbackAlbum?.coverPath
    }
    val title = when {
        hasActiveTrack -> playbackMeta.activeTitle
        isBuffering -> "正在连接云端直链..."
        else -> fallbackAlbum?.title ?: "待机中"
    }
    val artist = when {
        isBuffering -> playbackMeta.bufferingText?.takeIf { it.isNotBlank() }
            ?: "正在缓冲云端音源 · 点停止取消"
        hasActiveTrack -> playbackMeta.activeArtist.ifBlank {
            playbackMeta.activeFolderFallbackLabel.ifBlank {
                if (playbackMeta.isAudition) "在线试听音轨" else "未知艺人"
            }
        }
        else -> fallbackAlbum?.artist ?: "轻触下方专辑开始直通播放"
    }
    val track = playbackMeta.currentTrack
    val effectiveDuration = playbackMeta.durationSecs.takeIf { it > 0.0 }
        ?: track?.durationSecs?.takeIf { it > 0.0 }
        ?: 0.0

    Surface(modifier = modifier, color = DapColors.surface) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                AlbumThumbImage(
                    pathOrUrl = coverSource,
                    sizeDp = 96.dp,
                    cornerRadius = 10.dp,
                    contentDescription = title,
                    modifier = Modifier
                        .size(96.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .clickable { viewModel.setNowPlayingExpanded(true) },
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
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { viewModel.setNowPlayingExpanded(true) },
                            verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
                        ) {
                            Text(
                                text = title,
                                color = DapColors.textPrimary,
                                fontSize = 13.sp,
                                lineHeight = 17.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = artist.ifBlank { "未知艺人" },
                                color = if (isBuffering) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                lineHeight = 14.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Spacer(modifier = Modifier.width(6.dp))
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .background(DapColors.elevated)
                                .clickable {
                                    val cur = playbackMeta.currentTrack
                                    if (isBuffering) {
                                        viewModel.pushToast("云端音源缓冲中，请稍候", ToastTone.INFO)
                                    } else if (cur != null) {
                                        viewModel.inspectPurity(
                                            filePath = cur.filePath,
                                            trackTitle = cur.title,
                                            startSecs = cur.startSecs.takeIf { it > 0.0 || cur.endSecs != null },
                                            endSecs = cur.endSecs,
                                        )
                                    } else {
                                        viewModel.pushToast("当前无正在播放的本地音轨", ToastTone.INFO)
                                    }
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.GraphicEq,
                                contentDescription = "音源分析",
                                tint = if (isBuffering) DapColors.textMuted else DapColors.gold,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }

                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                    ) {
                        AudioSpecBadgeRow(
                            format = track?.format ?: playbackMeta.codecInfo,
                            sampleRate = playbackMeta.sampleRate.takeIf { it > 0 } ?: (track?.sampleRate ?: 0),
                            bitDepth = playbackMeta.bitDepth.takeIf { it > 0 } ?: (track?.bitDepth ?: 0),
                            isExclusive = playbackMeta.exclusiveActive || playbackMeta.directHardwareActive,
                            isDop = playbackMeta.dopActive,
                            isUsbUac2 = playbackMeta.usbUac2Active,
                            showZeroDb = false,
                            compact = true,
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Surface(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(CircleShape)
                                .clickable(enabled = !isBuffering, onClick = viewModel::prevTrack),
                            shape = CircleShape,
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = Icons.Rounded.SkipPrevious,
                                    contentDescription = "上一首",
                                    tint = if (isBuffering) DapColors.textMuted else DapColors.textPrimary,
                                    modifier = Modifier.size(19.dp),
                                )
                            }
                        }

                        Surface(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(CircleShape)
                                .clickable {
                                    if (isBuffering) {
                                        viewModel.cancelCloudStream()
                                    } else {
                                        viewModel.togglePlay()
                                    }
                                },
                            shape = CircleShape,
                            color = if (isBuffering) DapColors.goldMuted else DapColors.gold,
                            border = if (isBuffering) BorderStroke(1.25.dp, DapColors.gold) else null,
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = when {
                                        isBuffering -> Icons.Rounded.Close
                                        playbackMeta.isPlaying -> Icons.Rounded.Pause
                                        else -> Icons.Rounded.PlayArrow
                                    },
                                    contentDescription = when {
                                        isBuffering -> "取消缓冲"
                                        playbackMeta.isPlaying -> "暂停"
                                        else -> "播放"
                                    },
                                    tint = if (isBuffering) DapColors.gold else DapColors.bg,
                                    modifier = Modifier.size(if (isBuffering) 20.dp else 22.dp),
                                )
                            }
                        }

                        Surface(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(CircleShape)
                                .clickable(enabled = !isBuffering, onClick = viewModel::nextTrack),
                            shape = CircleShape,
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = Icons.Rounded.SkipNext,
                                    contentDescription = "下一首",
                                    tint = if (isBuffering) DapColors.textMuted else DapColors.textPrimary,
                                    modifier = Modifier.size(19.dp),
                                )
                            }
                        }
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (isBuffering) {
                    SplitDeckBufferingPulseCanvas(
                        modifier = Modifier
                            .weight(1f)
                            .height(3.5.dp),
                    )
                    Text(
                        text = "缓冲中",
                        color = DapColors.gold,
                        style = DapTypography.tabularClock.copy(
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                        maxLines = 1,
                        softWrap = false,
                    )
                } else {
                    SplitDeckProgressCanvas(
                        progressProvider = { viewModel.playbackProgressRatio.floatValue },
                        modifier = Modifier
                            .weight(1f)
                            .height(3.5.dp),
                    )
                    SplitDeckTimeReadout(
                        positionProvider = { viewModel.playbackPositionSecs.doubleValue },
                        durationSecs = effectiveDuration,
                    )
                }
            }
        }
    }
}

@Composable
private fun SplitDeckBufferingPulseCanvas(
    modifier: Modifier = Modifier,
) {
    val trackColor = DapColors.elevated
    val pulseColor = DapColors.gold
    val highlightColor = DapColors.gold
    val transition = rememberInfiniteTransition(label = "split_deck_buffer_pulse")
    val phaseState = transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1050, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "split_deck_buffer_phase",
    )
    Canvas(modifier = modifier.clip(RoundedCornerShape(2.dp))) {
        drawRect(color = trackColor, size = size)
        val w = size.width
        val h = size.height
        if (w <= 0f || h <= 0f) return@Canvas
        val segW = w * 0.38f
        val rawStart = -segW + (w + segW) * phaseState.value
        val left = rawStart.coerceIn(0f, w)
        val right = (rawStart + segW).coerceIn(0f, w)
        val span = right - left
        if (span > 0f) {
            drawRect(
                color = pulseColor.copy(alpha = 0.55f),
                topLeft = Offset(left, 0f),
                size = Size(span, h),
            )
            val coreInset = span * 0.22f
            val coreW = (span - coreInset * 2f).coerceAtLeast(0f)
            if (coreW > 0f) {
                drawRect(
                    color = highlightColor,
                    topLeft = Offset(left + coreInset, 0f),
                    size = Size(coreW, h),
                )
            }
        }
    }
}

@Composable
private fun SplitDeckTimeReadout(
    positionProvider: () -> Double,
    durationSecs: Double,
) {
    val wholeSecond by remember(positionProvider) {
        derivedStateOf { positionProvider().toLong() }
    }
    Text(
        text = "${formatDurationClock(wholeSecond.toDouble())} / ${formatDurationClock(durationSecs)}",
        color = DapColors.textSecondary,
        style = DapTypography.tabularClock.copy(
            fontSize = 11.sp,
            lineHeight = 14.sp,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
        ),
        maxLines = 1,
        softWrap = false,
    )
}

@Composable
private fun SplitDeckProgressCanvas(
    progressProvider: () -> Float,
    modifier: Modifier = Modifier,
) {
    val trackColor = DapColors.elevated
    val activeColor = DapColors.gold
    Canvas(modifier = modifier.clip(RoundedCornerShape(2.dp))) {
        drawRect(color = trackColor, size = size)
        val fraction = progressProvider().coerceIn(0f, 1f)
        if (fraction > 0f) {
            drawRect(
                color = activeColor,
                topLeft = Offset.Zero,
                size = Size(size.width * fraction, size.height),
            )
        }
    }
}

// ============================================================================
// Pinned 44dp 6-Tab Bar + 46dp Scroll-Away Toolbar + On-Demand Search & Spec Matrix
// ============================================================================

@Composable
private fun LibrarySubTabBar(
    effectiveSubTab: String,
    isScanning: Boolean,
    onSelectSubTab: (String) -> Unit,
    onStartScan: () -> Unit,
    onCancelScan: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        // Pinned 44dp strip: 6 crisp 2-char equal-weight sub-tabs (~51.5dp each) + 44dp icon-only Scan
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .padding(start = 6.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for ((key, label) in LIBRARY_SUB_TABS) {
                    val selected = effectiveSubTab == key
                    Box(
                        modifier = Modifier
                            .widthIn(min = 44.dp)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable { onSelectSubTab(key) },
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            modifier = Modifier
                                .heightIn(min = 30.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = if (selected) DapColors.goldMuted else Color.Transparent,
                            border = if (selected) {
                                BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f))
                            } else {
                                null
                            },
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = label,
                                    color = if (selected) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 12.sp,
                                    lineHeight = 14.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                        }
                    }
                }
            }

            // 44dp Icon-Only Scan Trigger (spinning Sync while scanning, crisp Refresh when idle)
            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = if (isScanning) onCancelScan else onStartScan),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    modifier = Modifier.size(34.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = if (isScanning) DapColors.goldMuted else DapColors.elevated,
                    border = BorderStroke(
                        0.75.dp,
                        if (isScanning) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                    ),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        if (isScanning) {
                            SpinningScanIcon()
                        } else {
                            Icon(
                                imageVector = Icons.Rounded.Refresh,
                                contentDescription = "增量扫描曲库",
                                tint = DapColors.gold,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }
            }
        }
        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
    }
}

@Composable
private fun SpinningScanIcon() {
    val infiniteTransition = rememberInfiniteTransition(label = "library_scan_spin")
    val angle by infiniteTransition.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1100, easing = LinearEasing),
        ),
        label = "library_scan_rotation",
    )
    Icon(
        imageVector = Icons.Rounded.Sync,
        contentDescription = "停止扫描",
        tint = DapColors.gold,
        modifier = Modifier
            .size(18.dp)
            .graphicsLayer { rotationZ = angle },
    )
}

@Composable
private fun LibraryScrollAwayToolbar(
    libraryState: LibraryUiState,
    effectiveSubTab: String,
    normalizedSortMode: String,
    displayedAlbumsTotal: Int,
    displayedTracksTotal: Int,
    folderSubDirCount: Int,
    folderAlbumCount: Int,
    favPlaylistSegment: String,
    historySegment: String,
    isInActivePlaylist: Boolean,
    searchExpanded: Boolean,
    hasActiveSearch: Boolean,
    specMatrixExpanded: Boolean,
    activeFilterCount: Int,
    isBottomDocked: Boolean = false,
    onSelectFavPlaylistSegment: (String) -> Unit,
    onSelectHistorySegment: (String) -> Unit,
    onRefreshHistory: () -> Unit,
    onToggleSearch: () -> Unit,
    onToggleSpecMatrix: () -> Unit,
    onOpenSortPicker: () -> Unit,
    onToggleGridColumns: () -> Unit,
    onToggleMultiSelect: () -> Unit,
    onOpenDedup: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(46.dp)
            .background(DapColors.surface),
    ) {
        if (effectiveSubTab == "history") {
            Row(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(start = 8.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    CompactSegmentTab(
                        label = "最近 (${libraryState.playHistory.size})",
                        selected = historySegment == "recent",
                        onClick = { onSelectHistorySegment("recent") },
                        modifier = Modifier.weight(1f),
                    )
                    CompactSegmentTab(
                        label = "常听 (${libraryState.mostPlayedTracks.size})",
                        selected = historySegment == "most",
                        onClick = { onSelectHistorySegment("most") },
                        modifier = Modifier.weight(1f),
                    )
                }
                ToolbarIconButton(
                    icon = Icons.Rounded.Refresh,
                    contentDescription = "刷新播放历史",
                    tint = DapColors.gold,
                    active = false,
                    onClick = onRefreshHistory,
                )
            }
        } else {
            val isFavPlaylists = effectiveSubTab == "fav_playlists"
            val isArtistsOverview = effectiveSubTab == "artists" && libraryState.selectedArtistName == null
            val showSpecButton = !isArtistsOverview && (!isFavPlaylists || favPlaylistSegment == "favorites" || isInActivePlaylist)
            val showSortButton = !isFavPlaylists || favPlaylistSegment == "favorites"
            val showGridToggle = effectiveSubTab == "albums" ||
                effectiveSubTab == "folders" ||
                (isFavPlaylists && favPlaylistSegment == "favorites") ||
                (effectiveSubTab == "artists" && libraryState.selectedArtistName != null)
            val showMultiToggle = !isArtistsOverview && (!isFavPlaylists || favPlaylistSegment == "favorites" || isInActivePlaylist)
            // Dedup entry: tracks + albums tabs, never in history / multi-select. Worst-case width on
            // 375dp (albums, active spec pill): 44 + ~50 + ~53 + 44 + 44 + 44 = ~279dp, leaving ~78dp
            // for the weight(1f) ellipsized count text.
            val showDedupButton = !libraryState.multiSelectActive &&
                (effectiveSubTab == "tracks" || effectiveSubTab == "albums") &&
                showMultiToggle

            Row(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(start = if (isFavPlaylists) 6.dp else 10.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                if (isFavPlaylists && !libraryState.multiSelectActive) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        CompactSegmentTab(
                            label = "收藏",
                            selected = favPlaylistSegment == "favorites",
                            onClick = { onSelectFavPlaylistSegment("favorites") },
                            modifier = Modifier.widthIn(min = 46.dp),
                        )
                        CompactSegmentTab(
                            label = "歌单",
                            selected = favPlaylistSegment == "playlists",
                            onClick = { onSelectFavPlaylistSegment("playlists") },
                            modifier = Modifier.widthIn(min = 46.dp),
                        )
                        CompactSegmentTab(
                            label = "智能专题",
                            selected = favPlaylistSegment == "smart",
                            onClick = { onSelectFavPlaylistSegment("smart") },
                            modifier = Modifier.widthIn(min = 60.dp),
                        )
                    }
                    Spacer(modifier = Modifier.weight(1f))
                } else {
                    val selectedTotal = libraryState.selectedAlbumIds.size + libraryState.selectedTrackIds.size
                    val countSummary = if (libraryState.multiSelectActive) {
                        "已选 $selectedTotal 项"
                    } else {
                        when (effectiveSubTab) {
                            "artists" -> {
                                val total = libraryState.artistsTotal.coerceAtLeast(libraryState.artists.size)
                                "${String.format(Locale.US, "%,d", total)} 艺人"
                            }
                            "tracks" -> "${String.format(Locale.US, "%,d", displayedTracksTotal)} 曲目"
                            "folders" -> "${folderSubDirCount}目录 · ${folderAlbumCount}专"
                            else -> "${String.format(Locale.US, "%,d", displayedAlbumsTotal)} 专辑"
                        }
                    }
                    Text(
                        text = countSummary,
                        color = if (libraryState.multiSelectActive) DapColors.gold else DapColors.textSecondary,
                        style = DapTypography.tabularClock.copy(
                            fontSize = 11.sp,
                            fontWeight = if (libraryState.multiSelectActive) FontWeight.SemiBold else FontWeight.Medium,
                        ),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .weight(1f)
                            .padding(end = 4.dp),
                    )
                }

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    // On-demand Search toggle (44dp)
                    ToolbarIconButton(
                        icon = Icons.Rounded.Search,
                        contentDescription = if (searchExpanded) "收起搜索" else "展开搜索",
                        tint = if (searchExpanded || hasActiveSearch) DapColors.gold else DapColors.textSecondary,
                        active = searchExpanded || hasActiveSearch,
                        showDot = hasActiveSearch && !searchExpanded,
                        onClick = onToggleSearch,
                    )

                    // On-demand Spec Matrix toggle (44dp icon, or compact gold [规格·N] pill when active)
                    if (showSpecButton) {
                        if (activeFilterCount > 0) {
                            Box(
                                modifier = Modifier
                                    .height(44.dp)
                                    .widthIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable(onClick = onToggleSpecMatrix)
                                    .padding(horizontal = 2.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    modifier = Modifier.height(32.dp),
                                    shape = RoundedCornerShape(7.dp),
                                    color = DapColors.goldMuted,
                                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.6f)),
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 7.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(2.dp),
                                    ) {
                                        Text(
                                            text = "规格·$activeFilterCount",
                                            color = DapColors.gold,
                                            style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                    }
                                }
                            }
                        } else {
                            ToolbarIconButton(
                                icon = Icons.Rounded.FilterList,
                                contentDescription = if (specMatrixExpanded) "收起规格矩阵" else "展开规格矩阵",
                                tint = if (specMatrixExpanded) DapColors.gold else DapColors.textSecondary,
                                active = specMatrixExpanded,
                                onClick = onToggleSpecMatrix,
                            )
                        }
                    }

                    // Sort picker trigger (>= 44dp)
                    if (showSortButton) {
                        Box(
                            modifier = Modifier
                                .height(44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable(onClick = onOpenSortPicker)
                                .padding(horizontal = 2.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                modifier = Modifier.height(32.dp),
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.bg,
                                border = BorderStroke(0.75.dp, DapColors.border),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.SwapVert,
                                        contentDescription = "排序方式",
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(13.dp),
                                    )
                                    Text(
                                        text = sortModeToolbarLabel(normalizedSortMode),
                                        color = DapColors.textPrimary,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                        maxLines = 1,
                                        softWrap = false,
                                    )
                                }
                            }
                        }
                    }

                    // 2/3 Column Grid Toggle (44dp)
                    if (showGridToggle) {
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable(onClick = onToggleGridColumns),
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                modifier = Modifier.size(width = 36.dp, height = 32.dp),
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.bg,
                                border = BorderStroke(0.75.dp, DapColors.border),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.Center,
                                ) {
                                    Icon(
                                        imageVector = if (libraryState.gridColumns == 2) Icons.Rounded.GridView else Icons.Rounded.ViewComfy,
                                        contentDescription = "切换${if (libraryState.gridColumns == 2) 3 else 2}列",
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(13.dp),
                                    )
                                    Spacer(modifier = Modifier.width(2.dp))
                                    Text(
                                        text = "${libraryState.gridColumns}",
                                        color = DapColors.textPrimary,
                                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                    )
                                }
                            }
                        }
                    }

                    // Dedup / smart album match entry (44dp)
                    if (showDedupButton) {
                        ToolbarIconButton(
                            icon = Icons.AutoMirrored.Rounded.CompareArrows,
                            contentDescription = "歌曲去重与专辑智能匹配",
                            tint = DapColors.gold,
                            active = false,
                            onClick = onOpenDedup,
                        )
                    }

                    // Multi-Select Toggle (44dp)
                    if (showMultiToggle) {
                        ToolbarIconButton(
                            icon = if (libraryState.multiSelectActive) Icons.Rounded.Close else Icons.Rounded.Checklist,
                            contentDescription = if (libraryState.multiSelectActive) "退出多选" else "批量多选",
                            tint = if (libraryState.multiSelectActive) DapColors.gold else DapColors.textSecondary,
                            active = libraryState.multiSelectActive,
                            onClick = onToggleMultiSelect,
                        )
                    }
                }
            }
        }

        HorizontalDivider(
            thickness = 0.75.dp,
            color = DapColors.border,
            modifier = Modifier.align(if (isBottomDocked) Alignment.TopCenter else Alignment.BottomCenter),
        )
    }
}

@Composable
private fun CompactSegmentTab(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            modifier = Modifier.heightIn(min = 32.dp),
            shape = RoundedCornerShape(7.dp),
            color = if (selected) DapColors.goldMuted else DapColors.bg,
            border = BorderStroke(
                0.75.dp,
                if (selected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
            ),
        ) {
            Box(
                modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = label,
                    color = if (selected) DapColors.gold else DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

@Composable
private fun ToolbarIconButton(
    icon: ImageVector,
    contentDescription: String,
    tint: Color,
    active: Boolean,
    onClick: () -> Unit,
    showDot: Boolean = false,
) {
    Box(
        modifier = Modifier
            .size(44.dp)
            .clip(RoundedCornerShape(7.dp))
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Box(contentAlignment = Alignment.Center) {
            Surface(
                modifier = Modifier.size(32.dp),
                shape = RoundedCornerShape(7.dp),
                color = if (active) DapColors.goldMuted else DapColors.bg,
                border = BorderStroke(
                    0.75.dp,
                    if (active) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                ),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = icon,
                        contentDescription = contentDescription,
                        tint = tint,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
            if (showDot) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(2.dp)
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(DapColors.gold),
                )
            }
        }
    }
}

@Composable
private fun LiveScanProgressStrip(
    viewModel: AppViewModel,
    onCancel: () -> Unit,
) {
    val progress by viewModel.scanProgressState.collectAsStateWithLifecycle()
    if (!progress.running) return

    val ratio = when {
        progress.progress.isFinite() && progress.progress > 0.0 -> {
            (if (progress.progress > 1.0) progress.progress / 100.0 else progress.progress).toFloat().coerceIn(0f, 1f)
        }
        progress.filesTotal > 0 -> (progress.filesDone.toFloat() / progress.filesTotal.toFloat()).coerceIn(0f, 1f)
        progress.dirsTotal > 0 -> (progress.dirsDone.toFloat() / progress.dirsTotal.toFloat()).coerceIn(0f, 1f)
        else -> 0.15f
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.elevated)
            .padding(horizontal = 12.dp, vertical = 7.dp),
        verticalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "增量并发扫描 · ${progress.albumsIndexed} 专 / ${progress.tracksIndexed} 轨",
                color = DapColors.gold,
                style = DapTypography.tabularClock.copy(fontSize = 11.sp, fontWeight = FontWeight.SemiBold),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Text(
                text = "${(ratio * 100f).roundToInt()}%",
                color = DapColors.textPrimary,
                style = DapTypography.tabularClock,
            )
            Spacer(modifier = Modifier.width(6.dp))
            Box(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .widthIn(min = 44.dp)
                    .clickable(onClick = onCancel)
                    .padding(horizontal = 8.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "取消",
                    color = DapColors.danger,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(3.dp)
                .clip(RoundedCornerShape(2.dp))
                .background(DapColors.bg),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth(ratio)
                    .fillMaxHeight()
                    .background(DapColors.gold),
            )
        }

        if (progress.currentDir.isNotBlank()) {
            Text(
                text = progress.currentDir,
                color = DapColors.textMuted,
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
    HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
}

@Composable
private fun AllFilesAccessPromptStrip(
    onRequestAccess: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 10.dp, vertical = 6.dp),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.elevated,
        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 11.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.SdCard,
                contentDescription = null,
                tint = DapColors.gold,
                modifier = Modifier.size(20.dp),
            )
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = "需授予「所有文件访问权限」直读 TF 卡曲库",
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "开启后可直接索引 1TB MicroSD 与本机 DSD / ISO / CUE / FLAC 母带文件",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    lineHeight = 15.sp,
                    maxLines = 2,
                )
            }
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(7.dp))
                    .clickable(onClick = onRequestAccess),
                shape = RoundedCornerShape(7.dp),
                color = DapColors.gold,
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "去授权",
                        color = DapColors.bg,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }
}

@Composable
private fun LibraryExpandableSearchAndSpecDock(
    query: String,
    searchExpanded: Boolean,
    specMatrixExpanded: Boolean,
    resTierFilter: String,
    containerFilter: String,
    activeFilterCount: Int,
    onQueryChange: (String) -> Unit,
    onCommitQuery: () -> Unit,
    onCloseSearch: () -> Unit,
    onResTierChange: (String) -> Unit,
    onContainerChange: (String) -> Unit,
    onResetSpecFilters: () -> Unit,
    isBottomDocked: Boolean,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        if (isBottomDocked && (searchExpanded || specMatrixExpanded)) {
            HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
        }

        AnimatedVisibility(visible = searchExpanded) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                CompactInputBox(
                    value = query,
                    onValueChange = onQueryChange,
                    placeholder = "搜索专辑 / 艺人 / 目录 / 音轨",
                    leadingIcon = Icons.Rounded.Search,
                    imeAction = ImeAction.Search,
                    onImeAction = onCommitQuery,
                    modifier = Modifier
                        .weight(1f)
                        .height(44.dp),
                )
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onCloseSearch),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "收起搜索",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }

        AnimatedVisibility(visible = specMatrixExpanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 2.dp, bottom = 4.dp),
                verticalArrangement = Arrangement.spacedBy(0.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 10.dp, end = 10.dp, top = if (activeFilterCount > 0) 0.dp else 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "规格与容器筛选",
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                    if (activeFilterCount > 0) {
                        Box(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = onResetSpecFilters),
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = DapColors.goldMuted,
                                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.6f)),
                            ) {
                                Text(
                                    text = "重置 ($activeFilterCount)",
                                    color = DapColors.gold,
                                    style = DapTypography.tabularSpec.copy(
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    ),
                                    maxLines = 1,
                                    softWrap = false,
                                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                                )
                            }
                        }
                    }
                }
                SpecMatrixRow(
                    rowLabel = "解析",
                    pills = RES_TIER_PILLS,
                    selectedKey = resTierFilter.ifBlank { "ALL" },
                    onSelect = onResTierChange,
                )
                SpecMatrixRow(
                    rowLabel = "容器",
                    pills = CONTAINER_PILLS,
                    selectedKey = containerFilter.ifBlank { "ALL" },
                    onSelect = onContainerChange,
                )
            }
        }

        if (!isBottomDocked && (searchExpanded || specMatrixExpanded)) {
            HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
        }
    }
}

@Composable
private fun SpecMatrixRow(
    rowLabel: String,
    pills: List<Pair<String, String>>,
    selectedKey: String,
    onSelect: (String) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            text = rowLabel,
            color = DapColors.textMuted,
            fontSize = 11.sp,
            fontWeight = FontWeight.Medium,
            modifier = Modifier.width(24.dp),
        )
        LazyRow(
            modifier = Modifier.weight(1f),
            contentPadding = PaddingValues(end = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            items(
                items = pills,
                key = { (key, _) -> "${rowLabel}_$key" },
                contentType = { "spec_matrix_pill" },
            ) { (key, label) ->
                val selected = selectedKey.equals(key, ignoreCase = true)
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clickable { onSelect(key) },
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        modifier = Modifier.defaultMinSize(minWidth = 44.dp),
                        shape = RoundedCornerShape(6.dp),
                        color = if (selected) DapColors.gold else DapColors.bg,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) DapColors.gold else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = label,
                                color = if (selected) DapColors.bg else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                                softWrap = false,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun MultiSelectBatchActionBar(
    selectedCount: Int,
    allVisibleSelected: Boolean,
    onToggleSelectAll: () -> Unit,
    onPlaySelectedNow: () -> Unit,
    onPlaySelectedNext: () -> Unit,
    onAddSelectedToPlaylist: () -> Unit,
    onDeleteSelected: () -> Unit,
) {
    val hasSelection = selectedCount > 0
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.elevated),
    ) {
        HorizontalDivider(thickness = 1.dp, color = DapColors.gold.copy(alpha = 0.35f))
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 8.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BatchActionTile(
                icon = Icons.Rounded.DoneAll,
                label = if (allVisibleSelected) "取消全选" else "全选",
                enabled = true,
                accentColor = DapColors.gold,
                onClick = onToggleSelectAll,
                modifier = Modifier.weight(1f),
            )
            BatchActionTile(
                icon = Icons.Rounded.PlayArrow,
                label = "连播",
                enabled = hasSelection,
                accentColor = DapColors.gold,
                onClick = onPlaySelectedNow,
                modifier = Modifier.weight(0.92f),
            )
            BatchActionTile(
                icon = Icons.AutoMirrored.Rounded.PlaylistAdd,
                label = "下一首播",
                enabled = hasSelection,
                accentColor = DapColors.textPrimary,
                onClick = onPlaySelectedNext,
                modifier = Modifier.weight(1.05f),
            )
            BatchActionTile(
                icon = Icons.AutoMirrored.Rounded.QueueMusic,
                label = "加歌单",
                enabled = hasSelection,
                accentColor = DapColors.cyan,
                onClick = onAddSelectedToPlaylist,
                modifier = Modifier.weight(0.95f),
            )
            BatchActionTile(
                icon = Icons.Rounded.Delete,
                label = if (selectedCount > 0) "删除 ($selectedCount)" else "删除",
                enabled = hasSelection,
                accentColor = DapColors.danger,
                isDanger = true,
                onClick = onDeleteSelected,
                modifier = Modifier.weight(1.25f),
            )
        }
    }
}

@Composable
private fun BatchActionTile(
    icon: ImageVector,
    label: String,
    enabled: Boolean,
    accentColor: Color,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    isDanger: Boolean = false,
) {
    val bgColor = when {
        !enabled -> DapColors.surface.copy(alpha = 0.6f)
        isDanger -> DapColors.dangerMuted
        else -> DapColors.surface
    }
    val borderColor = when {
        !enabled -> DapColors.borderSubtle
        isDanger -> DapColors.danger.copy(alpha = 0.45f)
        else -> DapColors.border
    }
    val contentColor = if (enabled) accentColor else DapColors.textMuted

    Surface(
        modifier = modifier
            .heightIn(min = 48.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(8.dp),
        color = bgColor,
        border = BorderStroke(0.75.dp, borderColor),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 3.dp, vertical = 6.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = label,
                tint = contentColor,
                modifier = Modifier.size(16.dp),
            )
            Spacer(modifier = Modifier.height(2.dp))
            Text(
                text = label,
                color = if (enabled && !isDanger) DapColors.textPrimary else contentColor,
                style = DapTypography.tabularSpec.copy(
                    fontSize = 11.sp,
                    lineHeight = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                ),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun SelectionCheckBadge(
    selected: Boolean,
    modifier: Modifier = Modifier,
    sizeDp: Dp = 20.dp,
) {
    Box(
        modifier = modifier
            .size(sizeDp)
            .clip(RoundedCornerShape(5.dp))
            .background(if (selected) DapColors.gold else DapColors.surface.copy(alpha = 0.86f))
            .border(
                width = 1.dp,
                color = if (selected) DapColors.gold else DapColors.textSecondary.copy(alpha = 0.7f),
                shape = RoundedCornerShape(5.dp),
            ),
        contentAlignment = Alignment.Center,
    ) {
        if (selected) {
            Icon(
                imageVector = Icons.Rounded.Check,
                contentDescription = "已选中",
                tint = DapColors.bg,
                modifier = Modifier.size(13.dp),
            )
        }
    }
}

// ============================================================================
// Sub-View 1: Albums Grid (SQLite Paged + Precomputed AlphaIndexRail)
// ============================================================================

@Composable
private fun AlbumsGridWithAlphaRail(
    albums: List<LocalAlbum>,
    totalAlbums: Int,
    loading: Boolean,
    hasMore: Boolean,
    gridColumns: Int,
    gridState: LazyGridState,
    playStats: Map<String, AlbumPlayStat>,
    sortMode: String,
    sqlAlphaBuckets: Map<String, Int>,
    localAlphaIndexMap: Map<String, Int>,
    activeAlphaBucket: String?,
    multiSelectActive: Boolean,
    selectedAlbumIds: Set<String>,
    bottomContentPadding: Dp = 20.dp,
    onLoadMore: () -> Unit,
    onSelectAlphaBucket: (String) -> Unit,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onToggleAlbumSelection: (String) -> Unit,
    onAlbumLongPress: (LocalAlbum) -> Unit,
    onStartScan: () -> Unit,
) {
    val shouldLoadNext by remember(gridState, albums.size, hasMore, loading) {
        derivedStateOf {
            if (!hasMore || loading || albums.isEmpty()) return@derivedStateOf false
            val lastVisible = gridState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            lastVisible >= albums.lastIndex - 8
        }
    }
    LaunchedEffect(shouldLoadNext) {
        if (shouldLoadNext) onLoadMore()
    }

    if (albums.isEmpty() && !loading) {
        LibraryEmptyState(
            title = "本地曲库为空或无匹配结果",
            subtitle = "点击扫描本机存储与 MicroSD TF 卡中的无损专辑",
            actionLabel = "开始增量扫描",
            onAction = onStartScan,
        )
        return
    }

    val availableBuckets = remember(sqlAlphaBuckets, localAlphaIndexMap) {
        if (sqlAlphaBuckets.isNotEmpty()) sqlAlphaBuckets.keys else localAlphaIndexMap.keys
    }

    val currentBucket by remember(albums, gridState, sortMode) {
        derivedStateOf {
            if (albums.isEmpty()) {
                null
            } else {
                val firstIdx = gridState.firstVisibleItemIndex.coerceIn(0, albums.lastIndex)
                val key = if (sortMode == "artist") albums[firstIdx].artist else albums[firstIdx].title
                PinyinAlphaIndexer.getInitialBucket(key)
            }
        }
    }

    val keyedAlbums = remember(albums) {
        buildCollisionFreeKeyedItems(albums, "alb") { it.id }
    }

    Box(modifier = Modifier.fillMaxSize()) {
        LazyVerticalGrid(
            columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
            state = gridState,
            contentPadding = PaddingValues(start = 10.dp, end = 28.dp, top = 10.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            horizontalArrangement = Arrangement.spacedBy(9.dp),
            modifier = Modifier.fillMaxSize(),
        ) {
            items(
                items = keyedAlbums,
                key = { it.stableKey },
                contentType = { "local_album_card" },
            ) { entry ->
                val album = entry.item
                val isSelected = multiSelectActive && album.id in selectedAlbumIds
                LocalAlbumGridCard(
                    album = album,
                    compact = gridColumns >= 3,
                    playCount = playStats[album.id]?.playCount ?: album.playCount,
                    multiSelectActive = multiSelectActive,
                    isSelected = isSelected,
                    onClick = {
                        if (multiSelectActive) onToggleAlbumSelection(album.id) else onOpenAlbum(album)
                    },
                    onLongClick = { onAlbumLongPress(album) },
                )
            }

            if (loading || hasMore) {
                item(
                    span = { GridItemSpan(maxLineSpan) },
                    key = "albums_paged_footer",
                    contentType = "albums_footer",
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 12.dp),
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (loading) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                color = DapColors.gold,
                                strokeWidth = 2.dp,
                            )
                            Spacer(modifier = Modifier.width(8.dp))
                            Text(
                                text = "分页加载专辑中...",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                            )
                        } else {
                            Text(
                                text = "已加载 ${albums.size} / $totalAlbums 张专辑",
                                color = DapColors.textMuted,
                                style = DapTypography.tabularClock,
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clickable(onClick = onLoadMore)
                                    .padding(horizontal = 10.dp, vertical = 12.dp),
                            )
                        }
                    }
                }
            }
        }

        if (availableBuckets.isNotEmpty()) {
            AlphaIndexRail(
                availableBuckets = availableBuckets,
                activeBucket = activeAlphaBucket ?: currentBucket,
                onSelectBucket = onSelectAlphaBucket,
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(vertical = 6.dp),
            )
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun LocalAlbumGridCard(
    album: LocalAlbum,
    compact: Boolean,
    playCount: Int,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    multiSelectActive: Boolean = false,
    isSelected: Boolean = false,
) {
    val editionTag = remember(album.id, album.edition, album.editionTag) {
        album.edition.takeIf { it.isNotBlank() }
            ?: album.editionTag?.takeIf { it.isNotBlank() }
            ?: extractEditionTag(album.title, album.folderPath)
    }
    val boxsetBadge = if (album.discCount > 1) "${album.discCount}CD" else null

    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .combinedClickable(
                onClick = onClick,
                onLongClick = onLongClick,
            ),
        shape = RoundedCornerShape(10.dp),
        color = if (isSelected) DapColors.elevated else DapColors.surface,
        border = BorderStroke(
            width = if (isSelected) 1.25.dp else 0.75.dp,
            color = if (isSelected) DapColors.gold else DapColors.border,
        ),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(1f),
            ) {
                AlbumThumbImage(
                    pathOrUrl = album.coverPath,
                    sizeDp = Dp.Unspecified,
                    cornerRadius = 0.dp,
                    cacheBust = album.coverUpdatedAt,
                    contentDescription = album.title,
                    modifier = Modifier.fillMaxSize(),
                )

                // Cover Badge 1 (Bottom-Left): ultraCompact ("24/192k" / "DSD256") with darkScrim
                // Zero collision with Top-Right target & crisp contrast on bright covers
                Box(
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .padding(4.dp),
                ) {
                    AudioFormatBadge(
                        format = album.formatBadge,
                        sampleRate = album.sampleRate,
                        bitDepth = album.bitDepth,
                        ultraCompact = true,
                        darkScrim = true,
                    )
                }

                // Cover Badge 2 (Top-Right, max 2 cover badges total): Selection / Favorite / Multi-Disc or Edition
                if (multiSelectActive) {
                    SelectionCheckBadge(
                        selected = isSelected,
                        sizeDp = 22.dp,
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(4.dp),
                    )
                } else if (album.isFavorite) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(4.dp)
                            .size(22.dp)
                            .clip(CircleShape)
                            .background(DapColors.bg.copy(alpha = 0.86f))
                            .border(0.75.dp, DapColors.gold.copy(alpha = 0.55f), CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Favorite,
                            contentDescription = "已收藏",
                            tint = DapColors.gold,
                            modifier = Modifier.size(12.dp),
                        )
                    }
                } else {
                    val topRightChip = boxsetBadge ?: editionTag
                    if (topRightChip != null) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.TopEnd)
                                .padding(4.dp),
                        ) {
                            SpecBadgePill(
                                text = topRightChip,
                                tone = if (boxsetBadge != null) BadgeTone.GOLD else BadgeTone.NEUTRAL,
                                compact = true,
                                darkScrim = true,
                            )
                        }
                    }
                }
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = if (compact) 6.dp else 8.dp, vertical = if (compact) 6.dp else 7.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = album.title,
                    color = if (isSelected) DapColors.gold else DapColors.textPrimary,
                    fontSize = if (compact) 11.sp else 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = album.albumArtist.ifBlank { album.artist }.ifBlank { "未知艺人" },
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (!compact) {
                    val cardMetaLine = remember(
                        album.discCount,
                        album.trackCount,
                        album.totalDurationSecs,
                        album.officialDr,
                        playCount,
                    ) {
                        val discInfo = if (album.discCount > 1) "${album.discCount}碟 · " else ""
                        val drInfo = if (album.officialDr > 0) " · DR${album.officialDr}" else ""
                        val playInfo = if (playCount > 0) " · ${playCount}次" else ""
                        "$discInfo${album.trackCount}轨 · ${formatDurationClock(album.totalDurationSecs)}$drInfo$playInfo"
                    }
                    Text(
                        text = cardMetaLine,
                        color = DapColors.textMuted,
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

// ============================================================================
// Album Detail View (Disc 1..N Boxset Headers + Alternate Masterings Strip)
// ============================================================================

@Composable
private fun HierarchicalAlbumDetailView(
    album: LocalAlbum,
    tracks: List<LocalTrack>,
    alternateEditions: List<LocalAlbum>,
    selectedDiscNo: Int?,
    playStat: AlbumPlayStat?,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    multiSelectActive: Boolean,
    selectedTrackIds: Set<String>,
    backLabel: String,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    onBack: () -> Unit,
    onSelectDisc: (Int?) -> Unit,
    onPlayAlbum: () -> Unit,
    onPlayQueue: (List<LocalTrack>) -> Unit,
    onToggleAlbumFavorite: () -> Unit,
    onToggleMultiSelect: () -> Unit,
    onOpenAlbumContextMenu: () -> Unit,
    onPlayTrack: (LocalTrack, List<LocalTrack>) -> Unit,
    onToggleTrackSelection: (String) -> Unit,
    onOpenAlternateEdition: (LocalAlbum) -> Unit,
    onCompareWithEdition: (LocalAlbum) -> Unit,
    onOpenCueSplit: (String) -> Unit,
    onOpenSacdIso: (String) -> Unit,
    bottomContentPadding: Dp = 20.dp,
    modifier: Modifier = Modifier,
) {
    val editionTag = remember(album.id, album.edition, album.editionTag) {
        album.edition.takeIf { it.isNotBlank() }
            ?: album.editionTag?.takeIf { it.isNotBlank() }
            ?: extractEditionTag(album.title, album.folderPath)
    }
    val playCount = playStat?.playCount ?: album.playCount

    val groupedByDisc = remember(tracks) {
        tracks.groupBy { it.discNo.coerceIn(1, 64) }.toSortedMap()
    }
    val availableDiscs = remember(groupedByDisc) { groupedByDisc.keys.toList() }
    val isMultiDisc = album.discCount > 1 || availableDiscs.size > 1
    val isScopedDisc = isMultiDisc && selectedDiscNo != null

    val displayedTracks = remember(tracks, selectedDiscNo) {
        if (selectedDiscNo == null) tracks else tracks.filter { it.discNo.coerceIn(1, 64) == selectedDiscNo }
    }
    val keyedAlternateEditions = remember(alternateEditions) {
        buildCollisionFreeKeyedItems(alternateEditions, "alt_ed") { it.id }
    }
    val keyedGroupedByDisc = remember(groupedByDisc, album.id) {
        groupedByDisc.mapValues { (discNo, discTracks) ->
            buildCollisionFreeKeyedItems(discTracks, "disc_${album.id}_$discNo") { it.id }
        }
    }
    val keyedDisplayedTracks = remember(displayedTracks, album.id) {
        buildCollisionFreeKeyedItems(displayedTracks, "alb_trk_${album.id}") { it.id }
    }

    val detectedCuePath = remember(tracks) {
        tracks.firstOrNull {
            !it.cuePath.isNullOrBlank() && !it.cuePath.startsWith("sacd-iso://", ignoreCase = true)
        }?.cuePath
    }
    val detectedIsoPath = remember(tracks, album.folderPath) {
        tracks.firstNotNullOfOrNull { resolveSacdIsoPath(it) }
            ?: album.folderPath.takeIf { it.endsWith(".iso", ignoreCase = true) }
    }

    val detailListState = key(album.id) { rememberLazyListState() }

    Column(modifier = modifier.background(DapColors.bg)) {
        // Top Return Bar (>= 44dp touch targets)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.surface)
                .padding(horizontal = 4.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onBack)
                    .padding(horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = backLabel,
                    tint = DapColors.gold,
                    modifier = Modifier.size(18.dp),
                )
                Text(
                    text = backLabel,
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onToggleMultiSelect)
                        .padding(horizontal = 6.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(7.dp),
                        color = if (multiSelectActive) DapColors.goldMuted else DapColors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (multiSelectActive) DapColors.gold.copy(alpha = 0.6f) else DapColors.border,
                        ),
                    ) {
                        Text(
                            text = if (multiSelectActive) "退出多选" else "多选",
                            color = if (multiSelectActive) DapColors.gold else DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                        )
                    }
                }
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onToggleAlbumFavorite),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = if (album.isFavorite) Icons.Rounded.Favorite else Icons.Rounded.FavoriteBorder,
                        contentDescription = "收藏专辑",
                        tint = if (album.isFavorite) DapColors.gold else DapColors.textSecondary,
                        modifier = Modifier.size(20.dp),
                    )
                }
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onOpenAlbumContextMenu),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.MoreVert,
                        contentDescription = "专辑更多操作",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        LazyColumn(
            state = detailListState,
            contentPadding = PaddingValues(bottom = bottomContentPadding),
            modifier = Modifier.fillMaxSize(),
        ) {
            item(key = "album_hero_${album.id}", contentType = "album_hero") {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.surface)
                        .padding(horizontal = 12.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        AlbumThumbImage(
                            pathOrUrl = album.coverPath,
                            sizeDp = 96.dp,
                            cornerRadius = 10.dp,
                            cacheBust = album.coverUpdatedAt,
                            contentDescription = album.title,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Text(
                                text = album.title,
                                color = DapColors.textPrimary,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = album.albumArtist.ifBlank { album.artist }.ifBlank { "未知艺人" },
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )

                            val heroSpecLine = remember(
                                album.sampleRate,
                                album.bitDepth,
                                album.formatBadge,
                                album.discCount,
                                album.releaseYear,
                            ) {
                                buildList {
                                    add(
                                        formatAudioSpecShort(
                                            sampleRate = album.sampleRate,
                                            bitDepth = album.bitDepth,
                                            format = album.formatBadge,
                                        ),
                                    )
                                    if (album.discCount > 1) add("${album.discCount}CD")
                                    album.releaseYear?.takeIf { it > 1900 }?.let { add(it.toString()) }
                                }.joinToString(" · ")
                            }

                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                if (editionTag != null) {
                                    SpecBadgePill(
                                        text = editionTag,
                                        tone = BadgeTone.GOLD,
                                        compact = true,
                                    )
                                }
                                if (album.officialDr > 0) {
                                    SpecBadgePill(
                                        text = "DR${album.officialDr}",
                                        tone = if (album.officialDr >= 12) BadgeTone.EMERALD else BadgeTone.GOLD,
                                        compact = true,
                                    )
                                }
                                Text(
                                    text = heroSpecLine,
                                    color = DapColors.textSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                )
                            }

                            val trackStatsLine = buildString {
                                append("${tracks.size.coerceAtLeast(album.trackCount)} 首 · ${formatDurationClock(album.totalDurationSecs)}")
                                if (playCount > 0) append(" · 已播 $playCount 次")
                            }
                            Text(
                                text = trackStatsLine,
                                color = DapColors.textMuted,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )

                            val classicalLine = buildList {
                                if (album.composer.isNotBlank()) add("作曲 ${album.composer}")
                                if (album.label.isNotBlank()) add(album.label)
                                if (album.catalogNo.isNotBlank()) add(album.catalogNo)
                            }.joinToString(" · ")
                            if (classicalLine.isNotBlank()) {
                                Text(
                                    text = classicalLine,
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Surface(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .clickable {
                                    if (isScopedDisc && displayedTracks.isNotEmpty()) {
                                        onPlayQueue(displayedTracks)
                                    } else {
                                        onPlayAlbum()
                                    }
                                },
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.gold,
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.PlayArrow,
                                    contentDescription = null,
                                    tint = DapColors.bg,
                                    modifier = Modifier.size(19.dp),
                                )
                                Spacer(modifier = Modifier.width(4.dp))
                                Text(
                                    text = if (isScopedDisc) "播放 Disc $selectedDiscNo" else "播放专辑",
                                    color = DapColors.bg,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }

                        val canShuffle = displayedTracks.isNotEmpty()
                        Surface(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(9.dp))
                                .clickable(enabled = canShuffle) {
                                    onPlayQueue(displayedTracks.shuffled())
                                },
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(
                                0.75.dp,
                                if (canShuffle) DapColors.border else DapColors.borderSubtle,
                            ),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Shuffle,
                                    contentDescription = "随机播放",
                                    tint = if (canShuffle) DapColors.gold else DapColors.textMuted,
                                    modifier = Modifier.size(16.dp),
                                )
                                Text(
                                    text = "随机",
                                    color = if (canShuffle) DapColors.textPrimary else DapColors.textMuted,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    softWrap = false,
                                )
                            }
                        }

                        if (detectedCuePath != null) {
                            Surface(
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(9.dp))
                                    .clickable { onOpenCueSplit(detectedCuePath) },
                                shape = RoundedCornerShape(9.dp),
                                color = DapColors.elevated,
                                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.ContentCut,
                                        contentDescription = null,
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(14.dp),
                                    )
                                    Text(
                                        text = "CUE 分轨",
                                        color = DapColors.gold,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                        softWrap = false,
                                    )
                                }
                            }
                        } else if (detectedIsoPath != null) {
                            Surface(
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(9.dp))
                                    .clickable { onOpenSacdIso(detectedIsoPath) },
                                shape = RoundedCornerShape(9.dp),
                                color = DapColors.elevated,
                                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Album,
                                        contentDescription = null,
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(14.dp),
                                    )
                                    Text(
                                        text = "提取 DSF",
                                        color = DapColors.gold,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                        softWrap = false,
                                    )
                                }
                            }
                        }
                    }

                    // Alternate Masterings Strip ("同专辑其他母带版本") for 1-tap jump / A/B compare
                    if (alternateEditions.isNotEmpty()) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.AutoMirrored.Rounded.CompareArrows,
                                    contentDescription = null,
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = "同专辑其他母带版本 (${alternateEditions.size})",
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                            LazyRow(
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                items(
                                    items = keyedAlternateEditions,
                                    key = { it.stableKey },
                                    contentType = { "alternate_edition_card" },
                                ) { entry ->
                                    val other = entry.item
                                    AlternateEditionCard(
                                        edition = other,
                                        onOpen = { onOpenAlternateEdition(other) },
                                        onCompareAb = { onCompareWithEdition(other) },
                                    )
                                }
                            }
                        }
                    }

                    if (isMultiDisc && availableDiscs.size > 1) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            DiscFilterPill(
                                label = "全部 (${availableDiscs.size}碟)",
                                selected = selectedDiscNo == null,
                                onClick = { onSelectDisc(null) },
                            )
                            for (disc in availableDiscs) {
                                DiscFilterPill(
                                    label = "Disc $disc",
                                    selected = selectedDiscNo == disc,
                                    onClick = { onSelectDisc(disc) },
                                )
                            }
                        }
                    }
                }
                HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
            }

            if (displayedTracks.isEmpty()) {
                item(key = "album_tracks_loading", contentType = "loading_spinner") {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 32.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(22.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                    }
                }
            } else if (isMultiDisc && selectedDiscNo == null && groupedByDisc.size > 1) {
                // Multi-disc Boxset rendering with crisp Disc 1..N section headers
                for ((discNo, discTracks) in groupedByDisc) {
                    val discDuration = discTracks.sumOf { it.durationSecs }
                    val keyedDiscTracks = keyedGroupedByDisc[discNo].orEmpty()
                    item(key = "disc_header_${album.id}_$discNo", contentType = "disc_section_header") {
                        DiscSectionHeader(
                            discNo = discNo,
                            trackCount = discTracks.size,
                            totalDurationSecs = discDuration,
                            onPlayDisc = { onPlayQueue(discTracks) },
                        )
                    }
                    items(
                        items = keyedDiscTracks,
                        key = { it.stableKey },
                        contentType = { "album_track_row" },
                    ) { entry ->
                        val track = entry.item
                        val isCurrent = track.id == currentPlayingTrackId
                        val isSelected = multiSelectActive && track.id in selectedTrackIds
                        AlbumDetailTrackRow(
                            track = track,
                            showDiscPrefix = false,
                            isCurrent = isCurrent,
                            isPlaying = isCurrent && isPlaying,
                            multiSelectActive = multiSelectActive,
                            isSelected = isSelected,
                            overflowCallbacks = trackOverflowCallbacks,
                            onClick = {
                                if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track, displayedTracks)
                            },
                            onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                        )
                        HorizontalDivider(
                            thickness = 0.5.dp,
                            color = DapColors.borderSubtle,
                            modifier = Modifier.padding(horizontal = 12.dp),
                        )
                    }
                }
            } else {
                items(
                    items = keyedDisplayedTracks,
                    key = { it.stableKey },
                    contentType = { "album_track_row" },
                ) { entry ->
                    val track = entry.item
                    val isCurrent = track.id == currentPlayingTrackId
                    val isSelected = multiSelectActive && track.id in selectedTrackIds
                    AlbumDetailTrackRow(
                        track = track,
                        showDiscPrefix = isMultiDisc && selectedDiscNo == null,
                        isCurrent = isCurrent,
                        isPlaying = isCurrent && isPlaying,
                        multiSelectActive = multiSelectActive,
                        isSelected = isSelected,
                        overflowCallbacks = trackOverflowCallbacks,
                        onClick = {
                            if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track, displayedTracks)
                        },
                        onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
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

@Composable
private fun AlternateEditionCard(
    edition: LocalAlbum,
    onOpen: () -> Unit,
    onCompareAb: () -> Unit,
) {
    val tag = remember(edition.id, edition.edition, edition.editionTag) {
        edition.edition.takeIf { it.isNotBlank() }
            ?: edition.editionTag?.takeIf { it.isNotBlank() }
            ?: extractEditionTag(edition.title, edition.folderPath)
    }
    Surface(
        modifier = Modifier
            .widthIn(min = 190.dp, max = 240.dp)
            .clip(RoundedCornerShape(9.dp))
            .clickable(onClick = onOpen),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.elevated,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Row(
            modifier = Modifier.padding(8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            AlbumThumbImage(
                pathOrUrl = edition.coverPath,
                sizeDp = 42.dp,
                cornerRadius = 6.dp,
                contentDescription = edition.title,
            )
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                val editionSpecText = remember(edition.sampleRate, edition.bitDepth, edition.formatBadge) {
                    formatAudioSpecShort(
                        sampleRate = edition.sampleRate,
                        bitDepth = edition.bitDepth,
                        format = edition.formatBadge,
                    )
                }
                Text(
                    text = editionSpecText,
                    color = DapColors.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                )
                Text(
                    text = tag ?: edition.title,
                    color = DapColors.textPrimary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Surface(
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onCompareAb),
                shape = RoundedCornerShape(6.dp),
                color = DapColors.goldMuted,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "A/B",
                        color = DapColors.gold,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    )
                }
            }
        }
    }
}

@Composable
private fun DiscSectionHeader(
    discNo: Int,
    trackCount: Int,
    totalDurationSecs: Double,
    onPlayDisc: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxWidth()) {
        HorizontalDivider(thickness = 0.75.dp, color = DapColors.borderSubtle)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.elevated)
                .padding(start = 10.dp, end = 6.dp, top = 2.dp, bottom = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .width(2.5.dp)
                        .height(14.dp)
                        .background(DapColors.gold, RoundedCornerShape(2.dp)),
                )
                Text(
                    text = "Disc $discNo",
                    color = DapColors.gold,
                    style = DapTypography.tabularSpec.copy(
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    ),
                )
                Text(
                    text = "$trackCount 首 · ${formatDurationClock(totalDurationSecs)}",
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )
            }
            Box(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onPlayDisc)
                    .padding(horizontal = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.PlayArrow,
                        contentDescription = "播放 Disc $discNo",
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "播放本碟",
                        color = DapColors.gold,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
    }
}

@Composable
private fun DiscFilterPill(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .heightIn(min = 44.dp)
            .widthIn(min = 44.dp)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = if (selected) DapColors.gold else DapColors.bg,
            border = BorderStroke(0.75.dp, if (selected) DapColors.gold else DapColors.border),
        ) {
            Text(
                text = label,
                color = if (selected) DapColors.bg else DapColors.textSecondary,
                style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
            )
        }
    }
}

@Composable
private fun TrackOverflowMenuButton(
    track: LocalTrack,
    callbacks: TrackOverflowCallbacks,
    onRemoveFromPlaylist: (() -> Unit)? = null,
) {
    var menuExpanded by remember { mutableStateOf(false) }

    Box(modifier = Modifier.size(44.dp), contentAlignment = Alignment.Center) {
        Box(
            modifier = Modifier
                .size(44.dp)
                .clip(RoundedCornerShape(7.dp))
                .clickable { menuExpanded = true },
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Rounded.MoreVert,
                contentDescription = "曲目操作菜单",
                tint = DapColors.textSecondary,
                modifier = Modifier.size(18.dp),
            )
        }

        DropdownMenu(
            expanded = menuExpanded,
            onDismissRequest = { menuExpanded = false },
            containerColor = DapColors.elevated,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(0.75.dp, DapColors.border),
            shadowElevation = 0.dp,
            tonalElevation = 0.dp,
        ) {
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("下一首播放", color = DapColors.textPrimary, fontSize = 13.sp) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.PlaylistAdd,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onPlayNext(track)
                },
            )
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("加入队列", color = DapColors.textPrimary, fontSize = 13.sp) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.QueueMusic,
                        contentDescription = null,
                        tint = DapColors.textPrimary,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onAppendQueue(track)
                },
            )
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = {
                    Text(
                        text = if (track.isFavorite) "取消收藏" else "收藏",
                        color = if (track.isFavorite) DapColors.gold else DapColors.textPrimary,
                        fontSize = 13.sp,
                    )
                },
                leadingIcon = {
                    Icon(
                        imageVector = if (track.isFavorite) Icons.Rounded.Favorite else Icons.Rounded.FavoriteBorder,
                        contentDescription = null,
                        tint = if (track.isFavorite) DapColors.gold else DapColors.textSecondary,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onToggleFavorite(track)
                },
            )
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("加入歌单", color = DapColors.textPrimary, fontSize = 13.sp) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.Rounded.Add,
                        contentDescription = null,
                        tint = DapColors.cyan,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onAddToPlaylist(track)
                },
            )
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("音源分析", color = DapColors.textPrimary, fontSize = 13.sp) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.Rounded.GraphicEq,
                        contentDescription = null,
                        tint = DapColors.emerald,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onInspectPurity(track)
                },
            )
            if (onRemoveFromPlaylist != null) {
                DropdownMenuItem(
                    modifier = Modifier.heightIn(min = 44.dp),
                    text = { Text("从歌单移除", color = DapColors.amber, fontSize = 13.sp) },
                    leadingIcon = {
                        Icon(
                            imageVector = Icons.Rounded.RemoveCircleOutline,
                            contentDescription = null,
                            tint = DapColors.amber,
                            modifier = Modifier.size(17.dp),
                        )
                    },
                    onClick = {
                        menuExpanded = false
                        onRemoveFromPlaylist()
                    },
                )
            }
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("更多工具...", color = DapColors.textSecondary, fontSize = 13.sp) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.Rounded.Edit,
                        contentDescription = null,
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(16.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onOpenMoreDialog(track)
                },
            )
            HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
            DropdownMenuItem(
                modifier = Modifier.heightIn(min = 44.dp),
                text = { Text("删除曲目", color = DapColors.danger, fontSize = 13.sp, fontWeight = FontWeight.Medium) },
                leadingIcon = {
                    Icon(
                        imageVector = Icons.Rounded.Delete,
                        contentDescription = null,
                        tint = DapColors.danger,
                        modifier = Modifier.size(17.dp),
                    )
                },
                onClick = {
                    menuExpanded = false
                    callbacks.onDeleteTrack(track)
                },
            )
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun AlbumDetailTrackRow(
    track: LocalTrack,
    showDiscPrefix: Boolean,
    isCurrent: Boolean,
    isPlaying: Boolean,
    overflowCallbacks: TrackOverflowCallbacks,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    multiSelectActive: Boolean = false,
    isSelected: Boolean = false,
    onRemoveFromPlaylist: (() -> Unit)? = null,
) {
    val trackNoLabel = if (showDiscPrefix) {
        String.format(Locale.US, "D%02d-%02d", track.discNo.coerceIn(1, 64), track.trackNo)
    } else {
        String.format(Locale.US, "%02d", track.trackNo)
    }

    val rowBg = when {
        isSelected -> DapColors.goldMuted.copy(alpha = 0.36f)
        isCurrent -> DapColors.goldMuted.copy(alpha = 0.45f)
        else -> Color.Transparent
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .background(rowBg)
            .combinedClickable(
                onClick = onClick,
                onLongClick = onLongClick,
            )
            .padding(start = 10.dp, end = 2.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (multiSelectActive) {
            SelectionCheckBadge(selected = isSelected, sizeDp = 19.dp)
        } else {
            Box(
                modifier = Modifier.width(if (showDiscPrefix) 44.dp else 22.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                if (isCurrent && isPlaying) {
                    Icon(
                        imageVector = Icons.Rounded.PlayArrow,
                        contentDescription = "正在播放",
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                } else {
                    Text(
                        text = trackNoLabel,
                        color = if (isCurrent) DapColors.gold else DapColors.textMuted,
                        style = DapTypography.tabularClock,
                    )
                }
            }
        }

        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = track.title,
                color = if (isCurrent || isSelected) DapColors.gold else DapColors.textPrimary,
                fontSize = 13.sp,
                lineHeight = 16.sp,
                fontWeight = if (isCurrent) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            val compactSpec = remember(track.sampleRate, track.bitDepth, track.format) {
                formatAudioSpecUltraCompact(
                    sampleRate = track.sampleRate,
                    bitDepth = track.bitDepth,
                    format = track.format,
                )
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Text(
                    text = track.artist.ifBlank { "未知艺人" },
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                Text(
                    text = "· $compactSpec",
                    color = DapColors.textMuted,
                    maxLines = 1,
                    softWrap = false,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                )
            }
        }

        if (track.isFavorite) {
            Icon(
                imageVector = Icons.Rounded.Favorite,
                contentDescription = "已收藏",
                tint = DapColors.gold,
                modifier = Modifier.size(11.dp),
            )
        }

        TabularTimestampText(
            seconds = track.durationSecs,
            color = DapColors.textMuted,
            fontSize = 11.sp,
        )

        TrackOverflowMenuButton(
            track = track,
            callbacks = overflowCallbacks,
            onRemoveFromPlaylist = onRemoveFromPlaylist,
        )
    }
}

// ============================================================================
// Sub-View 2: Artists (`艺人`) + Artist Drill-Down View
// ============================================================================

@Composable
private fun ArtistsSubView(
    artists: List<LibraryArtistSummary>,
    artistDimension: String = "artist",
    totalArtists: Int,
    loading: Boolean,
    hasMore: Boolean,
    artistAlphaBuckets: Map<String, Int>,
    activeAlphaBucket: String?,
    listState: LazyListState,
    bottomContentPadding: Dp = 20.dp,
    onSelectDimension: (String) -> Unit = {},
    onLoadMore: () -> Unit,
    onSelectAlphaBucket: (String) -> Unit,
    onOpenArtist: (LibraryArtistSummary) -> Unit,
    onStartScan: () -> Unit,
) {
    val shouldLoadNext by remember(listState, artists.size, hasMore, loading) {
        derivedStateOf {
            if (!hasMore || loading || artists.isEmpty()) return@derivedStateOf false
            val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            lastVisible >= artists.lastIndex - 10
        }
    }
    LaunchedEffect(shouldLoadNext) {
        if (shouldLoadNext) onLoadMore()
    }

    val dims = remember {
        listOf(
            "artist" to "演出者",
            "composer" to "作曲家",
            "label" to "厂牌",
        )
    }

    Column(modifier = Modifier.fillMaxSize()) {
        // 3-Segment Classical & Audiophile Dimension Switcher
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            dims.forEach { (key, label) ->
                val active = artistDimension == key
                Surface(
                    onClick = { onSelectDimension(key) },
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 36.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = if (active) DapColors.goldMuted else DapColors.surface,
                    border = BorderStroke(
                        0.75.dp,
                        if (active) DapColors.gold.copy(alpha = 0.6f) else DapColors.border,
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

        if (artists.isEmpty() && !loading) {
            val (emptyTitle, emptySub) = when (artistDimension) {
                "composer" -> "暂无作曲家索引" to "扫描带 COMPOSER / SONGWRITER 标签的无损曲库后自动归类"
                "label" -> "暂无厂牌索引" to "扫描带 LABEL / PUBLISHER 标签的无损曲库后自动归类"
                else -> "暂无演出者索引" to "扫描本地曲库后将自动聚合演出者专辑与曲目数量"
            }
            Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                LibraryEmptyState(
                    title = emptyTitle,
                    subtitle = emptySub,
                    actionLabel = "开始增量扫描",
                    onAction = onStartScan,
                )
            }
        } else {

        val localMap = remember(artists) {
            PinyinAlphaIndexer.buildBucketFirstIndexMap(artists) { it.name }
        }
        val availableBuckets = remember(artistAlphaBuckets, localMap) {
            if (artistAlphaBuckets.isNotEmpty()) artistAlphaBuckets.keys else localMap.keys
        }
        val currentBucket by remember(artists, listState) {
            derivedStateOf {
                if (artists.isEmpty()) null else PinyinAlphaIndexer.getInitialBucket(artists[listState.firstVisibleItemIndex.coerceIn(0, artists.lastIndex)].name)
            }
        }

        val keyedArtists = remember(artists) {
            buildCollisionFreeKeyedItems(artists, "artist_$artistDimension") { it.name }
        }

        Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
        LazyColumn(
            state = listState,
            contentPadding = PaddingValues(start = 10.dp, end = 28.dp, top = 8.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(7.dp),
            modifier = Modifier.fillMaxSize(),
        ) {
            items(
                items = keyedArtists,
                key = { it.stableKey },
                contentType = { "artist_row" },
            ) { entry ->
                val artist = entry.item
                Surface(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 58.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .clickable { onOpenArtist(artist) },
                    shape = RoundedCornerShape(10.dp),
                    color = DapColors.surface,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        if (!artist.coverPath.isNullOrBlank()) {
                            AlbumThumbImage(
                                pathOrUrl = artist.coverPath,
                                sizeDp = 42.dp,
                                cornerRadius = 21.dp,
                                contentDescription = artist.name,
                            )
                        } else {
                            Surface(
                                modifier = Modifier.size(42.dp),
                                shape = CircleShape,
                                color = DapColors.elevated,
                                border = BorderStroke(0.75.dp, DapColors.border),
                            ) {
                                Box(contentAlignment = Alignment.Center) {
                                    Icon(
                                        imageVector = Icons.Rounded.Person,
                                        contentDescription = null,
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(20.dp),
                                    )
                                }
                            }
                        }

                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = artist.name.ifBlank { "未知艺人" },
                                color = DapColors.textPrimary,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = "${artist.albumCount} 张专辑 · ${artist.trackCount} 首曲目",
                                color = DapColors.textSecondary,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }

                        Icon(
                            imageVector = Icons.Rounded.ChevronRight,
                            contentDescription = "查看艺人详情",
                            tint = DapColors.textMuted,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
            }

            if (loading || hasMore) {
                item(key = "artists_footer", contentType = "artists_footer") {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 10.dp),
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (loading) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                color = DapColors.gold,
                                strokeWidth = 2.dp,
                            )
                            Spacer(modifier = Modifier.width(8.dp))
                            Text("加载艺人索引中...", color = DapColors.textSecondary, fontSize = 11.sp)
                        } else {
                            Text(
                                text = "已加载 ${artists.size} / $totalArtists 位艺人",
                                color = DapColors.textMuted,
                                style = DapTypography.tabularClock,
                            )
                        }
                    }
                }
            }
        }

        if (availableBuckets.isNotEmpty()) {
            AlphaIndexRail(
                availableBuckets = availableBuckets,
                activeBucket = activeAlphaBucket ?: currentBucket,
                onSelectBucket = onSelectAlphaBucket,
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(vertical = 6.dp),
            )
        }
        }
        }
    }
}

@Composable
private fun ArtistDetailView(
    artistName: String,
    albums: List<LocalAlbum>,
    tracks: List<LocalTrack>,
    gridColumns: Int,
    gridState: LazyGridState,
    playStats: Map<String, AlbumPlayStat>,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    multiSelectActive: Boolean,
    selectedAlbumIds: Set<String>,
    selectedTrackIds: Set<String>,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    bottomContentPadding: Dp = 20.dp,
    onBack: () -> Unit,
    onPlayAll: () -> Unit,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onToggleAlbumSelection: (String) -> Unit,
    onAlbumLongPress: (LocalAlbum) -> Unit,
    onPlayTrack: (LocalTrack) -> Unit,
    onToggleTrackSelection: (String) -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.surface)
                .padding(horizontal = 6.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onBack)
                    .padding(horizontal = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = "返回艺人列表",
                    tint = DapColors.gold,
                    modifier = Modifier.size(18.dp),
                )
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = artistName,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${albums.size} 张专辑 · ${tracks.size} 首曲目",
                        color = DapColors.textMuted,
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    )
                }
            }

            if (tracks.isNotEmpty()) {
                Surface(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onPlayAll),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.gold,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = null,
                            tint = DapColors.bg,
                            modifier = Modifier.size(16.dp),
                        )
                        Text(
                            text = "播放全部",
                            color = DapColors.bg,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        val keyedArtistAlbums = remember(albums) {
            buildCollisionFreeKeyedItems(albums, "artist_alb") { it.id }
        }
        val keyedArtistTracks = remember(tracks) {
            buildCollisionFreeKeyedItems(tracks, "artist_trk") { it.id }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
            state = gridState,
            contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(9.dp),
            horizontalArrangement = Arrangement.spacedBy(9.dp),
            modifier = Modifier.fillMaxSize(),
        ) {
            if (keyedArtistAlbums.isNotEmpty()) {
                item(
                    span = { GridItemSpan(maxLineSpan) },
                    key = "artist_albums_header",
                    contentType = "section_header",
                ) {
                    Text(
                        text = "专辑 (${albums.size})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    )
                }
                items(
                    items = keyedArtistAlbums,
                    key = { it.stableKey },
                    contentType = { "local_album_card" },
                ) { entry ->
                    val album = entry.item
                    LocalAlbumGridCard(
                        album = album,
                        compact = gridColumns >= 3,
                        playCount = playStats[album.id]?.playCount ?: album.playCount,
                        multiSelectActive = multiSelectActive,
                        isSelected = multiSelectActive && album.id in selectedAlbumIds,
                        onClick = {
                            if (multiSelectActive) onToggleAlbumSelection(album.id) else onOpenAlbum(album)
                        },
                        onLongClick = { onAlbumLongPress(album) },
                    )
                }
            }

            if (keyedArtistTracks.isNotEmpty()) {
                item(
                    span = { GridItemSpan(maxLineSpan) },
                    key = "artist_tracks_header",
                    contentType = "section_header",
                ) {
                    Text(
                        text = "全部曲目 (${tracks.size})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                        modifier = Modifier.padding(top = if (albums.isNotEmpty()) 6.dp else 0.dp),
                    )
                }
                items(
                    items = keyedArtistTracks,
                    span = { GridItemSpan(maxLineSpan) },
                    key = { it.stableKey },
                    contentType = { "album_track_row" },
                ) { entry ->
                    val track = entry.item
                    val isCurrent = track.id == currentPlayingTrackId
                    val isSelected = multiSelectActive && track.id in selectedTrackIds
                    Column(modifier = Modifier.fillMaxWidth()) {
                        AlbumDetailTrackRow(
                            track = track,
                            showDiscPrefix = false,
                            isCurrent = isCurrent,
                            isPlaying = isCurrent && isPlaying,
                            multiSelectActive = multiSelectActive,
                            isSelected = isSelected,
                            overflowCallbacks = trackOverflowCallbacks,
                            onClick = {
                                if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track)
                            },
                            onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                        )
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                }
            }
        }
    }
}

// ============================================================================
// Sub-View 3: All Tracks (SQLite Paged + Precomputed AlphaIndexRail)
// ============================================================================

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun AllTracksPagedView(
    tracks: List<LocalTrack>,
    totalTracks: Int,
    loading: Boolean,
    hasMore: Boolean,
    zeroImageMode: Boolean,
    sortMode: String,
    trackAlphaBuckets: Map<String, Int>,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    multiSelectActive: Boolean,
    selectedTrackIds: Set<String>,
    listState: LazyListState,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    bottomContentPadding: Dp = 20.dp,
    onLoadMore: () -> Unit,
    onEnsureTitleSort: () -> Unit,
    onJumpToAlphaBucket: (String) -> Unit,
    onPlayTrack: (LocalTrack) -> Unit,
    onToggleTrackSelection: (String) -> Unit,
) {
    val shouldLoadNext by remember(listState, tracks.size, hasMore, loading) {
        derivedStateOf {
            if (!hasMore || loading || tracks.isEmpty()) return@derivedStateOf false
            val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            lastVisible >= tracks.lastIndex - 12
        }
    }
    LaunchedEffect(shouldLoadNext) {
        if (shouldLoadNext) onLoadMore()
    }

    if (tracks.isEmpty() && !loading) {
        LibraryEmptyState(
            title = "暂无匹配的本地曲目",
            subtitle = "切换规格矩阵筛选条件或执行增量扫描加载音轨",
        )
        return
    }

    val coroutineScope = rememberCoroutineScope()
    var activeAlphaBucket by remember { mutableStateOf<String?>(null) }
    var pendingJumpBucket by remember { mutableStateOf<String?>(null) }
    var jumpBaseTracksRef by remember { mutableStateOf<List<LocalTrack>?>(null) }
    var sawLoadingForJump by remember { mutableStateOf(false) }

    val localTrackAlphaMap = remember(tracks) {
        PinyinAlphaIndexer.buildBucketFirstIndexMap(tracks) { it.title }
    }
    val availableBuckets = remember(trackAlphaBuckets, localTrackAlphaMap) {
        if (trackAlphaBuckets.isNotEmpty()) trackAlphaBuckets.keys else localTrackAlphaMap.keys
    }
    val currentBucket by remember(tracks, listState) {
        derivedStateOf {
            if (tracks.isEmpty()) null else PinyinAlphaIndexer.getInitialBucket(tracks[listState.firstVisibleItemIndex.coerceIn(0, tracks.lastIndex)].title)
        }
    }

    LaunchedEffect(listState.isScrollInProgress) {
        if (listState.isScrollInProgress) activeAlphaBucket = null
    }
    LaunchedEffect(tracks, loading, pendingJumpBucket) {
        val targetBucket = pendingJumpBucket ?: return@LaunchedEffect
        if (loading) {
            sawLoadingForJump = true
            return@LaunchedEffect
        }
        if (tracks.isNotEmpty() && (tracks !== jumpBaseTracksRef || sawLoadingForJump)) {
            val idx = localTrackAlphaMap[targetBucket] ?: 0
            pendingJumpBucket = null
            jumpBaseTracksRef = null
            sawLoadingForJump = false
            listState.scrollToItem(idx.coerceIn(0, tracks.lastIndex))
        }
    }

    val hasAlphaRail = availableBuckets.isNotEmpty()
    val trailingPad = if (hasAlphaRail) 44.dp else 4.dp
    val keyedTracks = remember(tracks) {
        buildCollisionFreeKeyedItems(tracks, "trk") { it.id }
    }

    Box(modifier = Modifier.fillMaxSize()) {
        LazyColumn(
            state = listState,
            contentPadding = PaddingValues(bottom = bottomContentPadding),
            modifier = Modifier.fillMaxSize(),
        ) {
            items(
                items = keyedTracks,
                key = { it.stableKey },
                contentType = { if (zeroImageMode) "track_zero_img" else "track_with_thumb" },
            ) { entry ->
                val track = entry.item
                val isCurrent = track.id == currentPlayingTrackId
                val isSelected = multiSelectActive && track.id in selectedTrackIds
                val rowBg = when {
                    isSelected -> DapColors.goldMuted.copy(alpha = 0.36f)
                    isCurrent -> DapColors.goldMuted.copy(alpha = 0.45f)
                    else -> Color.Transparent
                }

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 52.dp)
                        .background(rowBg)
                        .combinedClickable(
                            onClick = {
                                if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track)
                            },
                            onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                        )
                        .padding(start = 10.dp, end = trailingPad, top = 6.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    if (multiSelectActive) {
                        SelectionCheckBadge(selected = isSelected, sizeDp = 19.dp)
                    } else if (!zeroImageMode) {
                        AlbumThumbImage(
                            pathOrUrl = track.coverPath,
                            sizeDp = 38.dp,
                            cornerRadius = 6.dp,
                            contentDescription = track.title,
                        )
                    } else if (isCurrent && isPlaying) {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = "正在播放",
                            tint = DapColors.gold,
                            modifier = Modifier.size(15.dp),
                        )
                    }

                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = track.title,
                            color = if (isCurrent || isSelected) DapColors.gold else DapColors.textPrimary,
                            fontSize = 13.sp,
                            lineHeight = 16.sp,
                            fontWeight = if (isCurrent) FontWeight.SemiBold else FontWeight.Medium,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val compactSpec = remember(track.sampleRate, track.bitDepth, track.format) {
                            formatAudioSpecUltraCompact(
                                sampleRate = track.sampleRate,
                                bitDepth = track.bitDepth,
                                format = track.format,
                            )
                        }
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Text(
                                text = track.artist.ifBlank { "未知艺人" },
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false),
                            )
                            Text(
                                text = "· $compactSpec",
                                color = DapColors.textMuted,
                                maxLines = 1,
                                softWrap = false,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }
                    }

                    if (track.isFavorite) {
                        Icon(
                            imageVector = Icons.Rounded.Favorite,
                            contentDescription = "已收藏",
                            tint = DapColors.gold,
                            modifier = Modifier.size(11.dp),
                        )
                    }

                    TabularTimestampText(
                        seconds = track.durationSecs,
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                    )

                    TrackOverflowMenuButton(
                        track = track,
                        callbacks = trackOverflowCallbacks,
                    )
                }
                HorizontalDivider(
                    thickness = 0.5.dp,
                    color = DapColors.borderSubtle,
                    modifier = Modifier.padding(start = 10.dp, end = trailingPad),
                )
            }

            item(key = "paged_tracks_footer", contentType = "tracks_footer") {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 12.dp, end = trailingPad, top = 12.dp, bottom = 12.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    when {
                        loading -> {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                color = DapColors.gold,
                                strokeWidth = 2.dp,
                            )
                            Spacer(modifier = Modifier.width(8.dp))
                            Text(
                                text = "正在加载更多曲目...",
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                            )
                        }
                        hasMore -> {
                            Text(
                                text = "已加载 ${tracks.size} / $totalTracks 首 · 继续下滑加载",
                                color = DapColors.textMuted,
                                style = DapTypography.tabularClock,
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clickable(onClick = onLoadMore)
                                    .padding(horizontal = 8.dp, vertical = 12.dp),
                            )
                        }
                        else -> {
                            Text(
                                text = "已显示全部 ${tracks.size} 首无损曲目",
                                color = DapColors.textMuted,
                                style = DapTypography.tabularClock,
                            )
                        }
                    }
                }
            }
        }

        if (hasAlphaRail) {
            AlphaIndexRail(
                availableBuckets = availableBuckets,
                activeBucket = activeAlphaBucket ?: currentBucket,
                onSelectBucket = { bucket ->
                    activeAlphaBucket = bucket
                    val isTitleSort = sortMode == "title" || sortMode == "alpha"
                    if (!isTitleSort) onEnsureTitleSort()
                    val localIdx = localTrackAlphaMap[bucket]
                    val sqlOffset = trackAlphaBuckets[bucket]
                    if (isTitleSort && localIdx != null && (!hasMore || sqlOffset == null || sqlOffset == localIdx)) {
                        coroutineScope.launch { listState.scrollToItem(localIdx) }
                    } else {
                        jumpBaseTracksRef = tracks
                        sawLoadingForJump = false
                        pendingJumpBucket = bucket
                        onJumpToAlphaBucket(bucket)
                    }
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .padding(vertical = 6.dp),
            )
        }
    }
}

// ============================================================================
// Sub-View 4: Folders (Breadcrumbs + Prefix-Play Single Call)
// ============================================================================

@Composable
private fun FoldersSubView(
    currentPath: String,
    parentPath: String?,
    subDirs: List<LibraryFolderEntry>,
    folderAlbums: List<LocalAlbum>,
    gridColumns: Int,
    gridState: LazyGridState,
    playStats: Map<String, AlbumPlayStat>,
    multiSelectActive: Boolean,
    selectedAlbumIds: Set<String>,
    bottomContentPadding: Dp = 20.dp,
    onNavigateFolder: (String) -> Unit,
    onPlayFolder: (String) -> Unit,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onToggleAlbumSelection: (String) -> Unit,
    onAlbumLongPress: (LocalAlbum) -> Unit,
    onStartScan: () -> Unit,
) {
    val breadcrumbs = remember(currentPath) { buildFolderBreadcrumbs(currentPath) }
    val breadcrumbScroll = rememberScrollState()
    LaunchedEffect(currentPath) { breadcrumbScroll.scrollTo(breadcrumbScroll.maxValue) }

    val isAtRoot = currentPath.isBlank() && parentPath == null

    Column(modifier = Modifier.fillMaxSize()) {
        if (!isAtRoot) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(DapColors.surface)
                    .padding(horizontal = 8.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clickable { onNavigateFolder(parentPath.orEmpty()) },
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Icon(
                                imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                                contentDescription = "返回上级目录",
                                tint = DapColors.gold,
                                modifier = Modifier.size(13.dp),
                            )
                            Text(
                                text = "上级",
                                color = DapColors.textPrimary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                }

                Row(
                    modifier = Modifier
                        .weight(1f)
                        .horizontalScroll(breadcrumbScroll),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    breadcrumbs.forEachIndexed { index, seg ->
                        val isLast = index == breadcrumbs.lastIndex
                        Box(
                            modifier = Modifier
                                .heightIn(min = 44.dp)
                                .clickable(enabled = !isLast) { onNavigateFolder(seg.path) }
                                .padding(horizontal = 5.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = seg.label,
                                color = if (isLast) DapColors.gold else DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = if (isLast) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                        if (!isLast) {
                            Icon(
                                imageVector = Icons.Rounded.ChevronRight,
                                contentDescription = null,
                                tint = DapColors.textMuted,
                                modifier = Modifier.size(14.dp),
                            )
                        }
                    }
                }
            }
            HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
        }

        if (subDirs.isEmpty() && folderAlbums.isEmpty()) {
            LibraryEmptyState(
                title = if (isAtRoot) "尚未索引到音频文件夹" else "此目录下没有匹配的子目录或专辑",
                subtitle = if (isAtRoot) "扫描本机存储与 MicroSD TF 卡以构建目录树" else "点击上方路径面包屑可快速返回上级目录",
                actionLabel = if (isAtRoot) "开始增量扫描" else "返回全部存储",
                onAction = { if (isAtRoot) onStartScan() else onNavigateFolder("") },
            )
            return
        }

        val keyedSubDirs = remember(subDirs) {
            buildCollisionFreeKeyedItems(subDirs, "dir") { it.path }
        }
        val keyedFolderAlbums = remember(folderAlbums) {
            buildCollisionFreeKeyedItems(folderAlbums, "folder_album") { it.id }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
            state = gridState,
            contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(9.dp),
            horizontalArrangement = Arrangement.spacedBy(9.dp),
            modifier = Modifier.fillMaxSize(),
        ) {
            if (keyedSubDirs.isNotEmpty()) {
                item(
                    span = { GridItemSpan(maxLineSpan) },
                    key = "folder_subdirs_header",
                    contentType = "section_header",
                ) {
                    Text(
                        text = if (isAtRoot) "存储卷与音乐目录 (${subDirs.size})" else "子文件夹 (${subDirs.size})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    )
                }
                items(
                    items = keyedSubDirs,
                    span = { GridItemSpan(maxLineSpan) },
                    key = { it.stableKey },
                    contentType = { "folder_dir_card" },
                ) { entry ->
                    val dir = entry.item
                    FolderDirectoryCard(
                        entry = dir,
                        onOpen = { onNavigateFolder(dir.path) },
                        onPlay = { onPlayFolder(dir.path) },
                    )
                }
            }

            if (folderAlbums.isNotEmpty()) {
                item(
                    span = { GridItemSpan(maxLineSpan) },
                    key = "folder_albums_header",
                    contentType = "section_header",
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = if (subDirs.isNotEmpty()) 6.dp else 0.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "本目录已入库专辑 (${folderAlbums.size})",
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                        )
                        if (currentPath.isNotBlank()) {
                            Surface(
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable { onPlayFolder(currentPath) },
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.goldMuted,
                                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.PlayArrow,
                                        contentDescription = null,
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(14.dp),
                                    )
                                    Text(
                                        text = "连播本目录",
                                        color = DapColors.gold,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                            }
                        }
                    }
                }
                items(
                    items = keyedFolderAlbums,
                    key = { it.stableKey },
                    contentType = { "local_album_card" },
                ) { entry ->
                    val album = entry.item
                    LocalAlbumGridCard(
                        album = album,
                        compact = gridColumns >= 3,
                        playCount = playStats[album.id]?.playCount ?: album.playCount,
                        multiSelectActive = multiSelectActive,
                        isSelected = multiSelectActive && album.id in selectedAlbumIds,
                        onClick = {
                            if (multiSelectActive) onToggleAlbumSelection(album.id) else onOpenAlbum(album)
                        },
                        onLongClick = { onAlbumLongPress(album) },
                    )
                }
            }
        }
    }
}

@Composable
private fun FolderDirectoryCard(
    entry: LibraryFolderEntry,
    onOpen: () -> Unit,
    onPlay: () -> Unit,
) {
    val statsLabel = remember(entry.subFolderCount, entry.albumCount, entry.trackCount) {
        buildList {
            if (entry.subFolderCount > 0) add("${entry.subFolderCount} 子目录")
            add("${entry.albumCount} 专辑")
            add("${entry.trackCount} 曲目")
        }.joinToString(" · ")
    }

    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 62.dp)
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onOpen),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (!entry.coverPath.isNullOrBlank()) {
                Box(modifier = Modifier.size(46.dp)) {
                    AlbumThumbImage(
                        pathOrUrl = entry.coverPath,
                        sizeDp = 46.dp,
                        cornerRadius = 8.dp,
                        contentDescription = entry.name,
                    )
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomEnd)
                            .size(16.dp)
                            .clip(RoundedCornerShape(topStart = 5.dp, bottomEnd = 8.dp))
                            .background(DapColors.bg.copy(alpha = 0.86f)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Folder,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(11.dp),
                        )
                    }
                }
            } else {
                Surface(
                    modifier = Modifier.size(46.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.elevated,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.Folder,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(22.dp),
                        )
                    }
                }
            }

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Text(
                    text = entry.name.ifBlank { entry.path.substringAfterLast('/').ifBlank { "存储目录" } },
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = statsLabel,
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            if (entry.albumCount > 0 || entry.trackCount > 0) {
                Surface(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(CircleShape)
                        .clickable(onClick = onPlay),
                    shape = CircleShape,
                    color = DapColors.goldMuted,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = "播放该文件夹专辑",
                            tint = DapColors.gold,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
            } else {
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = "进入目录",
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(18.dp),
                )
            }
        }
    }
}

// ============================================================================
// Sub-View 5: History (`历史` — Recent Play Log + Most-Played Stats)
// ============================================================================

@Composable
private fun HistorySubView(
    segment: String,
    playHistory: List<PlayHistoryEntry>,
    mostPlayedTracks: List<TrackPlayStat>,
    loading: Boolean,
    listState: LazyListState,
    bottomContentPadding: Dp = 20.dp,
    onPlayHistoryEntry: (PlayHistoryEntry) -> Unit,
    onPlayMostPlayed: (TrackPlayStat) -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        if (loading && playHistory.isEmpty() && mostPlayedTracks.isEmpty()) {
            Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(modifier = Modifier.size(22.dp), color = DapColors.gold, strokeWidth = 2.dp)
            }
            return
        }

        if (segment == "recent") {
            if (playHistory.isEmpty()) {
                LibraryEmptyState(
                    title = "暂无最近播放记录",
                    subtitle = "播放本地音轨后将自动记录时间、格式与收听时长",
                )
                return
            }
            val keyedHistory = remember(playHistory) {
                buildCollisionFreeKeyedItems(playHistory, "hist") { "${it.id}_${it.playedAt}_${it.filePath}" }
            }
            LazyColumn(
                state = listState,
                contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 8.dp, bottom = bottomContentPadding),
                verticalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.fillMaxSize(),
            ) {
                items(
                    items = keyedHistory,
                    key = { it.stableKey },
                    contentType = { "history_entry_row" },
                ) { item ->
                    val entry = item.item
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 58.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .clickable { onPlayHistoryEntry(entry) },
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(9.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.History,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(18.dp),
                            )
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Text(
                                    text = entry.title.ifBlank { entry.filePath.substringAfterLast('/') },
                                    color = DapColors.textPrimary,
                                    fontSize = 13.sp,
                                    lineHeight = 16.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        text = listOf(entry.artist, entry.albumTitle).filter { it.isNotBlank() }.joinToString(" · ").ifBlank { "未知艺人" },
                                        color = DapColors.textSecondary,
                                        fontSize = 11.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f, fill = false),
                                    )
                                    if (entry.format.isNotBlank() || entry.sampleRate > 0) {
                                        val compactSpec = remember(entry.sampleRate, entry.bitDepth, entry.format) {
                                            formatAudioSpecUltraCompact(
                                                sampleRate = entry.sampleRate,
                                                bitDepth = entry.bitDepth,
                                                format = entry.format,
                                            )
                                        }
                                        Text(
                                            text = "· $compactSpec",
                                            color = DapColors.textMuted,
                                            maxLines = 1,
                                            softWrap = false,
                                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                        )
                                    }
                                }
                            }
                            Column(horizontalAlignment = Alignment.End) {
                                Text(
                                    text = formatHistoryTime(entry.playedAt),
                                    color = DapColors.textMuted,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                )
                                if (entry.listenedSecs >= 1.0) {
                                    Text(
                                        text = "听 ${formatDurationClock(entry.listenedSecs)}",
                                        color = DapColors.textSecondary,
                                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                    )
                                }
                            }
                        }
                    }
                }
            }
        } else {
            if (mostPlayedTracks.isEmpty()) {
                LibraryEmptyState(
                    title = "暂无播放次数统计",
                    subtitle = "反复聆听的曲目将按累计播放次数排行显示",
                )
                return
            }
            val keyedMostPlayed = remember(mostPlayedTracks) {
                buildCollisionFreeKeyedItems(mostPlayedTracks, "top") { it.trackKey.ifBlank { it.filePath } }
            }
            LazyColumn(
                state = listState,
                contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 8.dp, bottom = bottomContentPadding),
                verticalArrangement = Arrangement.spacedBy(6.dp),
                modifier = Modifier.fillMaxSize(),
            ) {
                items(
                    items = keyedMostPlayed,
                    key = { it.stableKey },
                    contentType = { "most_played_row" },
                ) { entry ->
                    val stat = entry.item
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 58.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .clickable { onPlayMostPlayed(stat) },
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(9.dp),
                        ) {
                            Text(
                                text = "${stat.playCount}次",
                                color = DapColors.gold,
                                style = DapTypography.tabularClock.copy(
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                ),
                            )
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Text(
                                    text = stat.title.ifBlank { stat.filePath.substringAfterLast('/') },
                                    color = DapColors.textPrimary,
                                    fontSize = 13.sp,
                                    lineHeight = 16.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = listOf(stat.artist, stat.albumTitle).filter { it.isNotBlank() }.joinToString(" · ").ifBlank { "未知艺人" },
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Column(horizontalAlignment = Alignment.End) {
                                Text(
                                    text = formatDurationClock(stat.totalListenedSecs),
                                    color = DapColors.textPrimary,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                )
                                if (stat.lastPlayedAt > 0L) {
                                    Text(
                                        text = formatHistoryTime(stat.lastPlayedAt),
                                        color = DapColors.textMuted,
                                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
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

// ============================================================================
// Sub-View 6a: Favorites (`收藏`)
// ============================================================================

@Composable
private fun FavoritesSubView(
    favoriteAlbums: List<LocalAlbum>,
    favoriteTracks: List<LocalTrack>,
    gridColumns: Int,
    gridState: LazyGridState,
    playStats: Map<String, AlbumPlayStat>,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    multiSelectActive: Boolean,
    selectedAlbumIds: Set<String>,
    selectedTrackIds: Set<String>,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    bottomContentPadding: Dp = 20.dp,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onToggleAlbumSelection: (String) -> Unit,
    onAlbumLongPress: (LocalAlbum) -> Unit,
    onPlayTrack: (LocalTrack) -> Unit,
    onPlayAllFavoriteTracks: () -> Unit,
    onToggleTrackSelection: (String) -> Unit,
) {
    if (favoriteAlbums.isEmpty() && favoriteTracks.isEmpty()) {
        LibraryEmptyState(
            title = "还没有收藏的专辑或曲目",
            subtitle = "点亮专辑或音轨旁的心形图标即可跨全库收录至此",
        )
        return
    }

    val keyedFavAlbums = remember(favoriteAlbums) {
        buildCollisionFreeKeyedItems(favoriteAlbums, "fav_album") { it.id }
    }
    val keyedFavTracks = remember(favoriteTracks) {
        buildCollisionFreeKeyedItems(favoriteTracks, "fav_track") { it.id }
    }

    LazyVerticalGrid(
        columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
        state = gridState,
        contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
        verticalArrangement = Arrangement.spacedBy(10.dp),
        horizontalArrangement = Arrangement.spacedBy(9.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        if (keyedFavAlbums.isNotEmpty()) {
            item(
                span = { GridItemSpan(maxLineSpan) },
                key = "fav_albums_header",
                contentType = "section_header",
            ) {
                Text(
                    text = "我喜欢的专辑 (${favoriteAlbums.size})",
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                )
            }
            items(
                items = keyedFavAlbums,
                key = { it.stableKey },
                contentType = { "local_album_card" },
            ) { entry ->
                val album = entry.item
                LocalAlbumGridCard(
                    album = album,
                    compact = gridColumns >= 3,
                    playCount = playStats[album.id]?.playCount ?: album.playCount,
                    multiSelectActive = multiSelectActive,
                    isSelected = multiSelectActive && album.id in selectedAlbumIds,
                    onClick = {
                        if (multiSelectActive) onToggleAlbumSelection(album.id) else onOpenAlbum(album)
                    },
                    onLongClick = { onAlbumLongPress(album) },
                )
            }
        }

        if (favoriteTracks.isNotEmpty()) {
            item(
                span = { GridItemSpan(maxLineSpan) },
                key = "fav_tracks_header",
                contentType = "section_header",
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = if (favoriteAlbums.isNotEmpty()) 6.dp else 0.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "我喜欢的曲目 (${favoriteTracks.size})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                    )
                    Surface(
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable(onClick = onPlayAllFavoriteTracks),
                        shape = RoundedCornerShape(7.dp),
                        color = DapColors.goldMuted,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.PlayArrow,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(14.dp),
                            )
                            Text(
                                text = "连播收藏",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
            items(
                items = keyedFavTracks,
                span = { GridItemSpan(maxLineSpan) },
                key = { it.stableKey },
                contentType = { "album_track_row" },
            ) { entry ->
                val track = entry.item
                val isCurrent = track.id == currentPlayingTrackId
                val isSelected = multiSelectActive && track.id in selectedTrackIds
                Column(modifier = Modifier.fillMaxWidth()) {
                    AlbumDetailTrackRow(
                        track = track,
                        showDiscPrefix = false,
                        isCurrent = isCurrent,
                        isPlaying = isCurrent && isPlaying,
                        multiSelectActive = multiSelectActive,
                        isSelected = isSelected,
                        overflowCallbacks = trackOverflowCallbacks,
                        onClick = {
                            if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track)
                        },
                        onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                    )
                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                }
            }
        }
    }
}

// ============================================================================
// Sub-View 6b: Playlists (.m3u8)
// ============================================================================

@Composable
private fun PlaylistsSubView(
    playlists: List<Playlist>,
    activePlaylist: Playlist?,
    playlistDetailOpen: Boolean,
    activePlaylistTracks: List<LocalTrack>,
    searchQuery: String,
    resTierFilter: String,
    containerFilter: String,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    multiSelectActive: Boolean,
    selectedTrackIds: Set<String>,
    overviewListState: LazyListState,
    tracksListState: LazyListState,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    bottomContentPadding: Dp = 20.dp,
    onOpenPlaylist: (String) -> Unit,
    onBackToOverview: () -> Unit,
    onCreatePlaylistClick: () -> Unit,
    onSaveQueueAsPlaylist: () -> Unit,
    onExportActiveOrQueueM3u8: () -> Unit,
    onExportPlaylistM3u8: (String?) -> Unit,
    onRenamePlaylistClick: (Playlist) -> Unit,
    onDeletePlaylistClick: (Playlist) -> Unit,
    onPlayTrack: (LocalTrack, List<LocalTrack>) -> Unit,
    onToggleTrackSelection: (String) -> Unit,
    onRemoveTrackFromPlaylist: (playlistId: String, trackId: String) -> Unit,
) {
    val q = remember(searchQuery) { searchQuery.trim().lowercase(Locale.ROOT) }

    if (playlistDetailOpen && activePlaylist != null) {
        val displayedTracks = remember(activePlaylistTracks, q, resTierFilter, containerFilter) {
            activePlaylistTracks.filter { track ->
                matchesResTierFilter(track.format, track.sampleRate, track.bitDepth, track.filePath, track.cuePath, resTierFilter) &&
                    matchesContainerFilter(track.format, track.filePath, containerFilter) &&
                    (q.isEmpty() ||
                        track.title.lowercase(Locale.ROOT).contains(q) ||
                        track.artist.lowercase(Locale.ROOT).contains(q) ||
                        track.format.lowercase(Locale.ROOT).contains(q))
            }
        }

        Column(modifier = Modifier.fillMaxSize()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(DapColors.surface)
                    .padding(horizontal = 6.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Row(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onBackToOverview)
                        .padding(horizontal = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "返回歌单列表",
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text("歌单", color = DapColors.textPrimary, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                }

                Column(modifier = Modifier.weight(1f).padding(horizontal = 4.dp)) {
                    Text(
                        text = activePlaylist.name,
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${activePlaylistTracks.size} 首曲目",
                        color = DapColors.textMuted,
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    )
                }

                if (displayedTracks.isNotEmpty()) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { onPlayTrack(displayedTracks.first(), displayedTracks) },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = "播放歌单",
                            tint = DapColors.gold,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onRenamePlaylistClick(activePlaylist) },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Edit,
                        contentDescription = "重命名歌单",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(17.dp),
                    )
                }
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onExportPlaylistM3u8(activePlaylist.id) },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Upload,
                        contentDescription = "导出 .m3u8",
                        tint = DapColors.cyan,
                        modifier = Modifier.size(17.dp),
                    )
                }
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onDeletePlaylistClick(activePlaylist) },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Delete,
                        contentDescription = "删除歌单",
                        tint = DapColors.danger,
                        modifier = Modifier.size(17.dp),
                    )
                }
            }
            HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

            if (displayedTracks.isEmpty()) {
                LibraryEmptyState(
                    title = if (activePlaylistTracks.isEmpty()) "该歌单暂无曲目" else "歌单内无匹配的筛选曲目",
                    subtitle = "在专辑或曲目上长按选择「添加到歌单」，或点击多选批量加入",
                )
            } else {
                val keyedPlaylistTracks = remember(displayedTracks, activePlaylist.id) {
                    buildCollisionFreeKeyedItems(displayedTracks, "pl_${activePlaylist.id}") { it.id }
                }
                LazyColumn(
                    state = tracksListState,
                    contentPadding = PaddingValues(bottom = bottomContentPadding),
                    modifier = Modifier.fillMaxSize(),
                ) {
                    items(
                        items = keyedPlaylistTracks,
                        key = { it.stableKey },
                        contentType = { "playlist_track_row" },
                    ) { entry ->
                        val track = entry.item
                        val isCurrent = track.id == currentPlayingTrackId
                        val isSelected = multiSelectActive && track.id in selectedTrackIds
                        AlbumDetailTrackRow(
                            track = track,
                            showDiscPrefix = false,
                            isCurrent = isCurrent,
                            isPlaying = isCurrent && isPlaying,
                            multiSelectActive = multiSelectActive,
                            isSelected = isSelected,
                            overflowCallbacks = trackOverflowCallbacks,
                            onClick = {
                                if (multiSelectActive) onToggleTrackSelection(track.id) else onPlayTrack(track, displayedTracks)
                            },
                            onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                            onRemoveFromPlaylist = { onRemoveTrackFromPlaylist(activePlaylist.id, track.id) },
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
        return
    }

    val displayedPlaylists = remember(playlists, q) {
        if (q.isEmpty()) playlists else playlists.filter { it.name.lowercase(Locale.ROOT).contains(q) }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Surface(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onCreatePlaylistClick),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.gold,
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Add,
                        contentDescription = null,
                        tint = DapColors.bg,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text(
                        text = "新建歌单",
                        color = DapColors.bg,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onSaveQueueAsPlaylist),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.PlaylistAdd,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text("存队列", color = DapColors.textPrimary, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                }
            }
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onExportActiveOrQueueM3u8),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Upload,
                        contentDescription = null,
                        tint = DapColors.cyan,
                        modifier = Modifier.size(14.dp),
                    )
                    Text("导出.m3u8", color = DapColors.textPrimary, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                }
            }
        }
        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        if (displayedPlaylists.isEmpty()) {
            LibraryEmptyState(
                title = if (playlists.isEmpty()) "暂无本地歌单 (.m3u8)" else "没有匹配的歌单",
                subtitle = "新建歌单，或在任意专辑 / 曲目上长按一键加入并导出标准 UTF-8 M3U8",
                actionLabel = "新建歌单",
                onAction = onCreatePlaylistClick,
            )
            return
        }

        val keyedPlaylists = remember(displayedPlaylists) {
            buildCollisionFreeKeyedItems(displayedPlaylists, "playlist_card") { it.id }
        }

        LazyColumn(
            state = overviewListState,
            contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(8.dp),
            modifier = Modifier.fillMaxSize(),
        ) {
            items(
                items = keyedPlaylists,
                key = { it.stableKey },
                contentType = { "playlist_card" },
            ) { entry ->
                val playlist = entry.item
                val isCurrentActive = playlist.id == activePlaylist?.id
                var playlistMenuOpen by remember(playlist.id) { mutableStateOf(false) }
                Surface(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .clickable { onOpenPlaylist(playlist.id) },
                    shape = RoundedCornerShape(10.dp),
                    color = DapColors.surface,
                    border = BorderStroke(
                        0.75.dp,
                        if (isCurrentActive) DapColors.gold.copy(alpha = 0.45f) else DapColors.border,
                    ),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 12.dp, end = 4.dp, top = 6.dp, bottom = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Surface(
                            modifier = Modifier.size(40.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = Icons.AutoMirrored.Rounded.QueueMusic,
                                    contentDescription = null,
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(19.dp),
                                )
                            }
                        }

                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = playlist.name,
                                color = DapColors.textPrimary,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = "${playlist.trackCount} 首曲目 · 标准 M3U8",
                                color = DapColors.textSecondary,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }

                        Box(modifier = Modifier.size(44.dp), contentAlignment = Alignment.Center) {
                            Box(
                                modifier = Modifier
                                    .size(44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable { playlistMenuOpen = true },
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.MoreVert,
                                    contentDescription = "歌单操作菜单",
                                    tint = DapColors.textSecondary,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                            DropdownMenu(
                                expanded = playlistMenuOpen,
                                onDismissRequest = { playlistMenuOpen = false },
                                containerColor = DapColors.elevated,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(0.75.dp, DapColors.border),
                                shadowElevation = 0.dp,
                                tonalElevation = 0.dp,
                            ) {
                                DropdownMenuItem(
                                    modifier = Modifier.heightIn(min = 44.dp),
                                    text = { Text("重命名歌单", color = DapColors.textPrimary, fontSize = 13.sp) },
                                    leadingIcon = {
                                        Icon(Icons.Rounded.Edit, contentDescription = null, tint = DapColors.textSecondary, modifier = Modifier.size(16.dp))
                                    },
                                    onClick = {
                                        playlistMenuOpen = false
                                        onRenamePlaylistClick(playlist)
                                    },
                                )
                                DropdownMenuItem(
                                    modifier = Modifier.heightIn(min = 44.dp),
                                    text = { Text("导出 .m3u8", color = DapColors.textPrimary, fontSize = 13.sp) },
                                    leadingIcon = {
                                        Icon(Icons.Rounded.Upload, contentDescription = null, tint = DapColors.cyan, modifier = Modifier.size(16.dp))
                                    },
                                    onClick = {
                                        playlistMenuOpen = false
                                        onExportPlaylistM3u8(playlist.id)
                                    },
                                )
                                HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
                                DropdownMenuItem(
                                    modifier = Modifier.heightIn(min = 44.dp),
                                    text = { Text("删除歌单", color = DapColors.danger, fontSize = 13.sp) },
                                    leadingIcon = {
                                        Icon(Icons.Rounded.Delete, contentDescription = null, tint = DapColors.danger, modifier = Modifier.size(16.dp))
                                    },
                                    onClick = {
                                        playlistMenuOpen = false
                                        onDeletePlaylistClick(playlist)
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Dialogs: Sort Picker, Context Menu, Add-To-Playlist, Safe Delete, Playlists
// ============================================================================

@Composable
private fun SortModePickerDialog(
    currentSortMode: String,
    onDismiss: () -> Unit,
    onSelect: (String) -> Unit,
) {
    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(300.dp, 580.dp)
    Dialog(onDismissRequest = onDismiss) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.bg)
                        .padding(start = 14.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "排序方式",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable(onClick = onDismiss),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭",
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
                        .verticalScroll(rememberScrollState()),
                ) {
                    for ((key, label) in SORT_OPTIONS) {
                        val selected = currentSortMode == key
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 48.dp)
                                .background(if (selected) DapColors.goldMuted else Color.Transparent)
                                .clickable { onSelect(key) }
                                .padding(horizontal = 16.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = label,
                                color = if (selected) DapColors.gold else DapColors.textPrimary,
                                fontSize = 13.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            )
                            if (selected) {
                                Icon(
                                    imageVector = Icons.Rounded.Check,
                                    contentDescription = "当前排序",
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                }
            }
        }
    }
}

@Composable
private fun LibraryContextMenuDialog(
    target: ContextTarget,
    onDismiss: () -> Unit,
    onPlayAlbumNow: () -> Unit,
    onPlayNext: () -> Unit,
    onAppendQueue: () -> Unit,
    onAddToPlaylist: () -> Unit,
    onSetAbSlotA: () -> Unit,
    onSetAbSlotB: () -> Unit,
    onInspectPurity: () -> Unit,
    onInspectRipLogs: () -> Unit,
    onMeasureAlbumDr: () -> Unit,
    onOpenSingleTrackTags: () -> Unit,
    onOpenCoverAndTags: () -> Unit,
    onUploadAlbumToPc: () -> Unit = {},
    onOpenLosslessToolbox: () -> Unit,
    onEnterMultiSelect: () -> Unit,
    onDeleteRequest: () -> Unit,
) {
    val headerTitle = when (target) {
        is ContextTarget.Album -> target.album.title
        is ContextTarget.Track -> target.track.title
    }
    val headerSubtitle = when (target) {
        is ContextTarget.Album -> "${target.album.artist.ifBlank { "未知艺人" }} · ${target.album.trackCount} 轨"
        is ContextTarget.Track -> "${target.track.artist.ifBlank { "未知艺人" }} · ${formatDurationClock(target.track.durationSecs)}"
    }

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(320.dp, 620.dp)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.90f)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.elevated,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(DapColors.surface)
                        .padding(start = 14.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = headerTitle,
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = headerSubtitle,
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable(onClick = onDismiss),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭菜单",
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
                        .verticalScroll(rememberScrollState()),
                ) {
                    if (target is ContextTarget.Album) {
                        ContextMenuRow(
                            icon = Icons.Rounded.PlayArrow,
                            label = "立即整专直通播放",
                            iconTint = DapColors.gold,
                            onClick = onPlayAlbumNow,
                        )
                        ContextMenuRow(
                            icon = Icons.Rounded.Upload,
                            label = "归档回传至电脑",
                            iconTint = DapColors.gold,
                            onClick = onUploadAlbumToPc,
                        )
                    }
                    ContextMenuRow(
                        icon = Icons.AutoMirrored.Rounded.PlaylistAdd,
                        label = "下一首插队播放",
                        iconTint = DapColors.gold,
                        onClick = onPlayNext,
                    )
                    ContextMenuRow(
                        icon = Icons.AutoMirrored.Rounded.QueueMusic,
                        label = "加入队列尾部",
                        iconTint = DapColors.textPrimary,
                        onClick = onAppendQueue,
                    )
                    ContextMenuRow(
                        icon = Icons.Rounded.Add,
                        label = "添加到歌单...",
                        iconTint = DapColors.cyan,
                        onClick = onAddToPlaylist,
                    )

                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .padding(horizontal = 14.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.CompareArrows,
                            contentDescription = null,
                            tint = DapColors.cyan,
                            modifier = Modifier.size(18.dp),
                        )
                        Text(
                            text = "设为 A/B 母带对比",
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            modifier = Modifier.weight(1f),
                        )
                        Surface(
                            modifier = Modifier
                                .widthIn(min = 48.dp)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = onSetAbSlotA),
                            shape = RoundedCornerShape(6.dp),
                            color = DapColors.goldMuted,
                            border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                        ) {
                            Box(modifier = Modifier.padding(horizontal = 12.dp), contentAlignment = Alignment.Center) {
                                Text("槽 A", color = DapColors.gold, style = DapTypography.tabularSpec)
                            }
                        }
                        Surface(
                            modifier = Modifier
                                .widthIn(min = 48.dp)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = onSetAbSlotB),
                            shape = RoundedCornerShape(6.dp),
                            color = DapColors.cyanMuted,
                            border = BorderStroke(0.75.dp, DapColors.cyan.copy(alpha = 0.5f)),
                        ) {
                            Box(modifier = Modifier.padding(horizontal = 12.dp), contentAlignment = Alignment.Center) {
                                Text("槽 B", color = DapColors.cyan, style = DapTypography.tabularSpec)
                            }
                        }
                    }

                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                    ContextMenuRow(
                        icon = Icons.Rounded.GraphicEq,
                        label = "音源分析",
                        iconTint = DapColors.emerald,
                        onClick = onInspectPurity,
                    )
                    ContextMenuRow(
                        icon = Icons.Rounded.GraphicEq,
                        label = "整专声学测量",
                        iconTint = DapColors.gold,
                        onClick = onMeasureAlbumDr,
                    )
                    ContextMenuRow(
                        icon = Icons.Rounded.Description,
                        label = "抓轨日志",
                        iconTint = DapColors.gold,
                        onClick = onInspectRipLogs,
                    )
                    if (target is ContextTarget.Track) {
                        ContextMenuRow(
                            icon = Icons.Rounded.Edit,
                            label = "单曲标签编辑",
                            iconTint = DapColors.gold,
                            onClick = onOpenSingleTrackTags,
                        )
                        ContextMenuRow(
                            icon = Icons.Rounded.Image,
                            label = "所属专辑封面与标签",
                            iconTint = DapColors.textSecondary,
                            onClick = onOpenCoverAndTags,
                        )
                    } else {
                        ContextMenuRow(
                            icon = Icons.Rounded.Edit,
                            label = "封面与标签编辑",
                            iconTint = DapColors.gold,
                            onClick = onOpenCoverAndTags,
                        )
                    }
                    ContextMenuRow(
                        icon = Icons.Rounded.ContentCut,
                        label = "分轨与镜像提取",
                        iconTint = DapColors.cyan,
                        onClick = onOpenLosslessToolbox,
                    )
                    ContextMenuRow(
                        icon = Icons.Rounded.Checklist,
                        label = "批量多选管理",
                        iconTint = DapColors.textSecondary,
                        onClick = onEnterMultiSelect,
                    )

                    HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

                    ContextMenuRow(
                        icon = Icons.Rounded.Delete,
                        label = "删除",
                        iconTint = DapColors.danger,
                        labelColor = DapColors.danger,
                        onClick = onDeleteRequest,
                    )
                }
            }
        }
    }
}

@Composable
private fun ContextMenuRow(
    icon: ImageVector,
    label: String,
    iconTint: Color,
    onClick: () -> Unit,
    labelColor: Color = DapColors.textPrimary,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 46.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = iconTint,
            modifier = Modifier.size(18.dp),
        )
        Text(
            text = label,
            color = labelColor,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun AddToPlaylistDialog(
    target: AddToPlaylistTarget,
    playlists: List<Playlist>,
    onDismiss: () -> Unit,
    onSelectPlaylist: (Playlist) -> Unit,
    onCreatePlaylistAndAdd: (String) -> Unit,
) {
    var creatingNew by remember { mutableStateOf(playlists.isEmpty()) }
    var newNameInput by remember { mutableStateOf("") }

    val subtitle = when (target) {
        is AddToPlaylistTarget.SingleTrack -> "收录曲目「${target.track.title}」"
        is AddToPlaylistTarget.SingleAlbum -> "收录整张专辑「${target.album.title}」(${target.album.trackCount} 轨)"
        is AddToPlaylistTarget.Batch -> "批量收录已选 ${target.albumIds.size + target.trackIds.size} 项 (${target.albumIds.size} 专 / ${target.trackIds.size} 曲)"
    }

    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(300.dp, 580.dp)
    val keyedPlaylists = remember(playlists) {
        buildCollisionFreeKeyedItems(playlists, "pick_pl") { it.id }
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.90f)
                .imePadding()
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "添加到歌单",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = subtitle,
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(7.dp))
                            .clickable(onClick = onDismiss),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                if (!creatingNew) {
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { creatingNew = true },
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.goldMuted,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(Icons.Rounded.Add, contentDescription = null, tint = DapColors.gold, modifier = Modifier.size(16.dp))
                            Text("新建歌单并加入", color = DapColors.gold, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                } else {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("新建歌单并加入", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            CompactInputBox(
                                value = newNameInput,
                                onValueChange = { newNameInput = it },
                                placeholder = "输入新歌单名称",
                                imeAction = ImeAction.Done,
                                onImeAction = { if (newNameInput.isNotBlank()) onCreatePlaylistAndAdd(newNameInput.trim()) },
                                modifier = Modifier.weight(1f),
                            )
                            val canSubmit = newNameInput.isNotBlank()
                            Surface(
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(8.dp))
                                    .clickable(enabled = canSubmit) { onCreatePlaylistAndAdd(newNameInput.trim()) },
                                shape = RoundedCornerShape(8.dp),
                                color = if (canSubmit) DapColors.gold else DapColors.elevated,
                            ) {
                                Box(modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp), contentAlignment = Alignment.Center) {
                                    Text(
                                        text = "创建并加入",
                                        color = if (canSubmit) DapColors.bg else DapColors.textMuted,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                            }
                        }
                    }
                }

                if (keyedPlaylists.isNotEmpty()) {
                    HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
                    LazyColumn(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f, fill = false)
                            .heightIn(max = 250.dp),
                    ) {
                        items(
                            items = keyedPlaylists,
                            key = { it.stableKey },
                            contentType = { "playlist_picker_row" },
                        ) { entry ->
                            val pl = entry.item
                            Column(modifier = Modifier.fillMaxWidth()) {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = 46.dp)
                                        .clip(RoundedCornerShape(6.dp))
                                        .clickable { onSelectPlaylist(pl) }
                                        .padding(horizontal = 8.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Row(
                                        modifier = Modifier.weight(1f),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Icon(Icons.AutoMirrored.Rounded.QueueMusic, contentDescription = null, tint = DapColors.gold, modifier = Modifier.size(16.dp))
                                        Text(pl.name, color = DapColors.textPrimary, fontSize = 13.sp, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    Text("${pl.trackCount} 首", color = DapColors.textMuted, style = DapTypography.tabularClock.copy(fontSize = 11.sp))
                                }
                                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LibraryDeleteConfirmDialog(
    target: DeleteConfirmTarget,
    preferPhysicalDelete: Boolean,
    onPreferPhysicalDeleteChange: (Boolean) -> Unit,
    onNavigateToLosslessSplit: (LocalTrack) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: (deleteFiles: Boolean) -> Unit,
) {
    val virtualSingleTrack: LocalTrack? = (target as? DeleteConfirmTarget.Track)?.track?.takeIf { isVirtualImageSingleTrack(it) }
    val isVirtualSingleTrack = virtualSingleTrack != null
    var alsoDeleteFiles by remember(target, isVirtualSingleTrack) {
        mutableStateOf(if (isVirtualSingleTrack) false else preferPhysicalDelete)
    }

    val titleText = when (target) {
        is DeleteConfirmTarget.Album -> "确认删除专辑"
        is DeleteConfirmTarget.Track -> "确认删除曲目"
        is DeleteConfirmTarget.Batch -> "确认批量删除 (${target.albumIds.size + target.trackIds.size} 项)"
    }
    val descText = when (target) {
        is DeleteConfirmTarget.Album -> "将从本地曲库索引移除专辑「${target.album.title}」。"
        is DeleteConfirmTarget.Track -> "将从本地曲库索引移除曲目「${target.track.title}」。"
        is DeleteConfirmTarget.Batch -> "将从本地曲库移除已选的 ${target.albumIds.size} 张专辑与 ${target.trackIds.size} 首曲目。"
    }
    val effectivePhysicalDelete = !isVirtualSingleTrack && alsoDeleteFiles

    Dialog(onDismissRequest = onDismiss) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .imePadding(),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text(
                    text = titleText,
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                Text(
                    text = descText,
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    lineHeight = 17.sp,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )

                if (virtualSingleTrack != null) {
                    Surface(
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.amberMuted,
                        border = BorderStroke(0.75.dp, DapColors.amber.copy(alpha = 0.5f)),
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(10.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = "该曲目属于未分轨的整轨母带镜像 (.cue / .iso)。为保护整张母带镜像不被误删，单曲模式下已禁用物理删盘（仅从曲库索引移除该分轨）。",
                                color = DapColors.amber,
                                fontSize = 11.sp,
                                lineHeight = 16.sp,
                            )
                            Surface(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable { onNavigateToLosslessSplit(virtualSingleTrack) },
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.gold,
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.Center,
                                ) {
                                    Icon(Icons.Rounded.ContentCut, contentDescription = null, tint = DapColors.bg, modifier = Modifier.size(14.dp))
                                    Spacer(modifier = Modifier.width(5.dp))
                                    Text("前往无损分轨", color = DapColors.bg, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                                }
                            }
                        }
                    }
                } else {
                    CompactCheckRow(
                        label = "同时永久删除存储卡上的源文件",
                        checked = alsoDeleteFiles,
                        onToggle = {
                            val next = !alsoDeleteFiles
                            alsoDeleteFiles = next
                            onPreferPhysicalDeleteChange(next)
                        },
                    )
                    if (alsoDeleteFiles) {
                        Text(
                            text = "警告：将从存储介质彻底擦除对应无损音频源文件，不可恢复。",
                            color = DapColors.danger,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                        )
                    }
                }

                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onDismiss),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("取消", color = DapColors.textPrimary, fontSize = 13.sp)
                        }
                    }
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { onConfirm(effectivePhysicalDelete) },
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.danger,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = if (effectivePhysicalDelete) "彻底删除文件" else "仅移出曲库",
                                color = DapColors.textPrimary,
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

@Composable
private fun PlaylistNameInputDialog(
    dialogTitle: String,
    initialName: String,
    confirmLabel: String,
    onDismiss: () -> Unit,
    onConfirm: (String) -> Unit,
) {
    var nameInput by remember(initialName) { mutableStateOf(initialName) }

    Dialog(onDismissRequest = onDismiss) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .imePadding(),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(dialogTitle, color = DapColors.textPrimary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                CompactInputBox(
                    value = nameInput,
                    onValueChange = { nameInput = it },
                    placeholder = "输入歌单名称",
                    imeAction = ImeAction.Done,
                    onImeAction = { if (nameInput.isNotBlank()) onConfirm(nameInput.trim()) },
                )
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onDismiss),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("取消", color = DapColors.textPrimary, fontSize = 13.sp)
                        }
                    }
                    val canSubmit = nameInput.isNotBlank()
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(enabled = canSubmit) { onConfirm(nameInput.trim()) },
                        shape = RoundedCornerShape(8.dp),
                        color = if (canSubmit) DapColors.gold else DapColors.elevated,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = confirmLabel,
                                color = if (canSubmit) DapColors.bg else DapColors.textMuted,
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

@Composable
private fun DeletePlaylistConfirmDialog(
    playlist: Playlist,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    Dialog(onDismissRequest = onDismiss) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .imePadding(),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            shadowElevation = 0.dp,
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text("删除歌单", color = DapColors.textPrimary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                Text(
                    text = "确定删除本地歌单「${playlist.name}」吗？（不会删除曲库中的音频源文件）",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    lineHeight = 17.sp,
                )
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onDismiss),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("取消", color = DapColors.textPrimary, fontSize = 13.sp)
                        }
                    }
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onConfirm),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.danger,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("删除歌单", color = DapColors.textPrimary, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LibraryEmptyState(
    title: String,
    subtitle: String,
    actionLabel: String? = null,
    onAction: (() -> Unit)? = null,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(
            imageVector = Icons.Rounded.MusicNote,
            contentDescription = null,
            tint = DapColors.textMuted,
            modifier = Modifier.size(34.dp),
        )
        Spacer(modifier = Modifier.height(10.dp))
        Text(title, color = DapColors.textPrimary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        Spacer(modifier = Modifier.height(4.dp))
        Text(subtitle, color = DapColors.textSecondary, fontSize = 12.sp)
        if (actionLabel != null && onAction != null) {
            Spacer(modifier = Modifier.height(14.dp))
            Surface(
                modifier = Modifier
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onAction),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.gold,
            ) {
                Box(modifier = Modifier.padding(horizontal = 18.dp, vertical = 10.dp), contentAlignment = Alignment.Center) {
                    Text(actionLabel, color = DapColors.bg, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}

// ============================================================================
// Pure Helper Functions
// ============================================================================

private const val MAX_SCROLL_MEMORY_ENTRIES = 32

private val SCROLL_MEMORY_SAVER: Saver<LinkedHashMap<String, Pair<Int, Int>>, ArrayList<String>> = Saver(
    save = { map ->
        val out = ArrayList<String>(map.size.coerceAtMost(MAX_SCROLL_MEMORY_ENTRIES))
        val entries = map.entries.toList()
        val start = (entries.size - MAX_SCROLL_MEMORY_ENTRIES).coerceAtLeast(0)
        for (i in start until entries.size) {
            val (k, v) = entries[i]
            out.add("${v.first}:${v.second}:$k")
        }
        out
    },
    restore = { saved ->
        val restored = LinkedHashMap<String, Pair<Int, Int>>(saved.size.coerceAtMost(MAX_SCROLL_MEMORY_ENTRIES))
        val start = (saved.size - MAX_SCROLL_MEMORY_ENTRIES).coerceAtLeast(0)
        for (i in start until saved.size) {
            val parts = saved[i].split(':', limit = 3)
            if (parts.size == 3) {
                val idx = parts[0].toIntOrNull() ?: continue
                val off = parts[1].toIntOrNull() ?: continue
                restored[parts[2]] = idx.coerceAtLeast(0) to off.coerceAtLeast(0)
            }
        }
        restored
    },
)

private fun putBoundedScrollMemory(
    map: LinkedHashMap<String, Pair<Int, Int>>,
    key: String,
    value: Pair<Int, Int>,
) {
    map.remove(key)
    map[key] = value
    while (map.size > MAX_SCROLL_MEMORY_ENTRIES) {
        val oldestKey = map.entries.firstOrNull()?.key ?: break
        map.remove(oldestKey)
    }
}

private fun normalizeSortMode(mode: String): String = when (mode.trim().lowercase(Locale.US)) {
    "artist" -> "artist"
    "added", "recent" -> "added"
    "recent_played" -> "recent_played"
    "most_played" -> "most_played"
    "spec_desc", "spec", "quality" -> "spec_desc"
    else -> "title"
}

private fun sortModeToolbarLabel(mode: String): String = when (mode) {
    "artist" -> "艺人"
    "added" -> "入库"
    "recent_played" -> "最近"
    "most_played" -> "常听"
    "spec_desc" -> "规格"
    else -> "标题"
}

private fun filterAndSortAlbums(
    albums: List<LocalAlbum>,
    searchQuery: String,
    resTierFilter: String,
    containerFilter: String,
    sortMode: String,
): List<LocalAlbum> {
    val q = searchQuery.trim().lowercase(Locale.ROOT)
    val filtered = albums.filter { album ->
        val matchesUnplayed = !resTierFilter.equals("unplayed", ignoreCase = true) || album.playCount <= 0
        matchesUnplayed &&
            matchesResTierFilter(album.formatBadge, album.sampleRate, album.bitDepth, album.folderPath, null, resTierFilter) &&
            matchesContainerFilter(album.formatBadge, album.folderPath, containerFilter) &&
            (q.isEmpty() ||
                album.title.lowercase(Locale.ROOT).contains(q) ||
                album.artist.lowercase(Locale.ROOT).contains(q) ||
                album.albumArtist.lowercase(Locale.ROOT).contains(q) ||
                album.formatBadge.lowercase(Locale.ROOT).contains(q))
    }
    return when (sortMode) {
        "artist" -> filtered.sortedWith { a, b ->
            val cmp = PinyinAlphaIndexer.compareForAlphaSort(
                a.albumArtist.ifBlank { a.artist },
                b.albumArtist.ifBlank { b.artist },
            )
            if (cmp != 0) cmp else PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title)
        }
        "added" -> filtered.sortedByDescending { it.addedAt }
        "recent_played" -> filtered.sortedByDescending { it.lastPlayedAt }
        "most_played" -> filtered.sortedByDescending { it.playCount }
        "spec_desc" -> filtered.sortedWith(
            compareByDescending<LocalAlbum> { computeAlbumQualityScore(it) }
                .thenComparator { a, b -> PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title) },
        )
        else -> filtered.sortedWith { a, b -> PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title) }
    }
}

private fun filterAndSortTracks(
    tracks: List<LocalTrack>,
    searchQuery: String,
    resTierFilter: String,
    containerFilter: String,
    sortMode: String,
): List<LocalTrack> {
    val q = searchQuery.trim().lowercase(Locale.ROOT)
    val filtered = tracks.filter { track ->
        matchesResTierFilter(track.format, track.sampleRate, track.bitDepth, track.filePath, track.cuePath, resTierFilter) &&
            matchesContainerFilter(track.format, track.filePath, containerFilter) &&
            (q.isEmpty() ||
                track.title.lowercase(Locale.ROOT).contains(q) ||
                track.artist.lowercase(Locale.ROOT).contains(q) ||
                track.format.lowercase(Locale.ROOT).contains(q))
    }
    return when (sortMode) {
        "artist" -> filtered.sortedWith { a, b ->
            val cmp = PinyinAlphaIndexer.compareForAlphaSort(a.artist, b.artist)
            if (cmp != 0) cmp else PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title)
        }
        "spec_desc" -> filtered.sortedWith(
            compareByDescending<LocalTrack> { computeTrackQualityScore(it) }
                .thenComparator { a, b -> PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title) },
        )
        "added", "recent_played", "most_played" -> filtered
        else -> filtered.sortedWith { a, b -> PinyinAlphaIndexer.compareForAlphaSort(a.title, b.title) }
    }
}

private fun matchesResTierFilter(
    rawFormat: String?,
    sampleRate: Int,
    bitDepth: Int,
    path: String?,
    cuePath: String?,
    resTier: String,
): Boolean {
    if (resTier.isBlank() || resTier.equals("ALL", ignoreCase = true)) return true
    val fmt = rawFormat.orEmpty().uppercase(Locale.US)
    val p = path.orEmpty().lowercase(Locale.US)
    val c = cuePath.orEmpty().lowercase(Locale.US)
    val isIso = fmt.contains("SACD") || fmt.contains("ISO") || p.endsWith(".iso") ||
        p.startsWith("sacd-iso://") || c.startsWith("sacd-iso://") || c.startsWith("sacd://")
    val isCue = (!cuePath.isNullOrBlank() && !c.startsWith("sacd-iso://") && !c.startsWith("sacd://")) ||
        p.endsWith(".cue") || fmt.contains("CUE")
    val isDsd = isIso || fmt.contains("DSD") || fmt.contains("DSF") || fmt.contains("DFF") ||
        fmt.contains("DST") || p.endsWith(".dsf") || p.endsWith(".dff") || sampleRate >= 2_822_400

    return when (resTier.lowercase(Locale.US)) {
        "dsd_native" -> isDsd
        "hires_96_plus" -> isDsd || sampleRate >= 96_000
        "unplayed" -> true
        "sacd_iso" -> isIso
        "cue" -> isCue
        "dsd256_plus" -> isDsd && !isIso && (sampleRate >= 11_289_600 || fmt.contains("DSD256") || fmt.contains("DSD512") || fmt.contains("DSD1024"))
        "dsd128" -> isDsd && !isIso && ((sampleRate in 5_644_800..11_289_599) || fmt.contains("DSD128"))
        "dsd64" -> isDsd && !isIso && ((sampleRate in 2_822_400..5_644_799) || fmt.contains("DSD64"))
        "dxd" -> !isDsd && !isIso && (sampleRate >= 352_800 || fmt.contains("DXD"))
        "ultra" -> !isDsd && !isIso && sampleRate in 176_400..352_799
        "hires" -> !isDsd && !isIso && (sampleRate >= 88_200 || bitDepth >= 24) && sampleRate < 176_400
        "cd" -> !isDsd && !isIso && sampleRate <= 48_000 && bitDepth <= 16
        else -> true
    }
}

private fun matchesContainerFilter(
    rawFormat: String?,
    path: String?,
    container: String,
): Boolean {
    if (container.isBlank() || container.equals("ALL", ignoreCase = true)) return true
    val fmt = rawFormat.orEmpty().uppercase(Locale.US)
    val p = path.orEmpty().lowercase(Locale.US)
    val isIso = fmt.contains("DST") || fmt.contains("SACD") || fmt.contains("ISO") ||
        p.endsWith(".iso") || p.startsWith("sacd-iso://")
    return when (container.lowercase(Locale.US)) {
        "flac" -> fmt.contains("FLAC") || p.endsWith(".flac")
        "wav_aiff" -> fmt.contains("WAV") || fmt.contains("AIFF") || fmt.contains("AIF") ||
            fmt.contains("DXD") || fmt.contains("RF64") || fmt.contains("BW64") || fmt.contains("PCM") ||
            p.endsWith(".wav") || p.endsWith(".aiff") || p.endsWith(".aif")
        "dsf_dff" -> fmt.contains("DSF") || fmt.contains("DFF") || p.endsWith(".dsf") || p.endsWith(".dff") ||
            (fmt.contains("DSD") && !isIso)
        "sacd_dst" -> isIso
        "alac_m4a" -> fmt.contains("ALAC") || fmt.contains("M4A") || fmt.contains("MP4") ||
            p.endsWith(".m4a") || p.endsWith(".alac")
        "lossy" -> fmt.contains("MP3") || fmt.contains("AAC") || fmt.contains("OGG") ||
            fmt.contains("OPUS") || fmt.contains("WMA") ||
            p.endsWith(".mp3") || p.endsWith(".aac") || p.endsWith(".ogg") || p.endsWith(".opus") || p.endsWith(".wma")
        else -> true
    }
}

private fun buildFolderBreadcrumbs(rawCurrentPath: String): List<FolderBreadcrumbSegment> {
    val segments = ArrayList<FolderBreadcrumbSegment>()
    segments.add(FolderBreadcrumbSegment(label = "全部存储", path = ""))

    val cleaned = rawCurrentPath.trim().replace('\\', '/').trimEnd('/')
    if (cleaned.isEmpty()) return segments

    val emulatedPrefix = "/storage/emulated/0"
    if (cleaned.equals(emulatedPrefix, ignoreCase = true) || cleaned.startsWith("$emulatedPrefix/")) {
        segments.add(FolderBreadcrumbSegment(label = "内置存储", path = emulatedPrefix))
        val rest = cleaned.removePrefix(emulatedPrefix).trimStart('/')
        if (rest.isNotEmpty()) {
            var acc = emulatedPrefix
            for (part in rest.split('/').filter { it.isNotEmpty() }) {
                acc = "$acc/$part"
                segments.add(FolderBreadcrumbSegment(label = part, path = acc))
            }
        }
        return segments
    }

    if (cleaned.startsWith("/storage/")) {
        val parts = cleaned.removePrefix("/storage/").split('/').filter { it.isNotEmpty() }
        if (parts.isNotEmpty()) {
            var acc = "/storage/${parts[0]}"
            segments.add(FolderBreadcrumbSegment(label = parts[0], path = acc))
            for (i in 1 until parts.size) {
                acc = "$acc/${parts[i]}"
                segments.add(FolderBreadcrumbSegment(label = parts[i], path = acc))
            }
            return segments
        }
    }

    val isLeadingSlash = cleaned.startsWith("/")
    val parts = cleaned.trimStart('/').split('/').filter { it.isNotEmpty() }
    var acc = ""
    for ((idx, part) in parts.withIndex()) {
        acc = when {
            idx == 0 && isLeadingSlash -> "/$part"
            idx == 0 -> part
            else -> "$acc/$part"
        }
        segments.add(FolderBreadcrumbSegment(label = part, path = acc))
    }
    return segments
}

private fun isVirtualImageSingleTrack(track: LocalTrack): Boolean =
    !track.cuePath.isNullOrBlank() ||
        track.filePath.startsWith("sacd-iso://", ignoreCase = true) ||
        track.filePath.endsWith(".iso", ignoreCase = true)

private fun resolveSacdIsoPath(track: LocalTrack): String? {
    val fp = track.filePath.trim()
    if (fp.startsWith("sacd-iso://", ignoreCase = true)) {
        val body = fp.substringAfter("://").substringBefore('#').substringBefore('?').trim()
        if (body.endsWith(".iso", ignoreCase = true)) {
            return if (body.startsWith("/")) body else "/$body"
        }
    }
    if (fp.endsWith(".iso", ignoreCase = true)) {
        return fp
    }
    return null
}

private fun computeAlbumQualityScore(album: LocalAlbum): Long {
    val fmt = album.formatBadge.uppercase(Locale.US)
    val dsdBonus = if (fmt.contains("DSD") || fmt.contains("DSF") || fmt.contains("DFF") || fmt.contains("ISO")) 100_000_000L else 0L
    return dsdBonus + album.sampleRate.toLong() * 10L + album.bitDepth.toLong()
}

private fun computeTrackQualityScore(track: LocalTrack): Long {
    val fmt = track.format.uppercase(Locale.US)
    val dsdBonus = if (fmt.contains("DSD") || fmt.contains("DSF") || fmt.contains("DFF") || fmt.contains("ISO")) 100_000_000L else 0L
    return dsdBonus + track.sampleRate.toLong() * 10L + track.bitDepth.toLong()
}

private fun formatHistoryTime(epochSecs: Long): String {
    if (epochSecs <= 0L) return "--"
    val ms = if (epochSecs > 1_000_000_000_000L) epochSecs else epochSecs * 1000L
    return SimpleDateFormat("MM-dd HH:mm", Locale.US).format(Date(ms))
}

// ============================================================================
// v8.0 Cross-Dimensional Aggregated Library Search (Artists + Albums + Tracks)
// ============================================================================

@Composable
private fun LibraryOmniSearchResultsView(
    omniState: OmniSearchUiState,
    currentPlayingTrackId: String?,
    isPlaying: Boolean,
    trackOverflowCallbacks: TrackOverflowCallbacks,
    bottomContentPadding: Dp,
    onOpenArtist: (LibraryArtistSummary) -> Unit,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onPlayTrack: (LocalTrack, List<LocalTrack>) -> Unit,
    onClearSearch: () -> Unit,
) {
    var selectedScope by rememberSaveable { mutableStateOf("all") }
    val showArtists = (selectedScope == "all" || selectedScope == "artists") && omniState.artists.isNotEmpty()
    val showAlbums = (selectedScope == "all" || selectedScope == "albums") && omniState.albums.isNotEmpty()
    val showTracks = (selectedScope == "all" || selectedScope == "tracks") && omniState.tracks.isNotEmpty()
    val totalMatched = omniState.artistsTotal + omniState.albumsTotal + omniState.tracksTotal

    val scopeChips = remember(omniState.artistsTotal, omniState.albumsTotal, omniState.tracksTotal, totalMatched) {
        listOf(
            Triple("all", "全部", totalMatched),
            Triple("artists", "艺人", omniState.artistsTotal),
            Triple("albums", "专辑", omniState.albumsTotal),
            Triple("tracks", "单曲", omniState.tracksTotal),
        )
    }

    Column(modifier = Modifier.fillMaxSize()) {
        LazyRow(
            modifier = Modifier
                .fillMaxWidth()
                .background(DapColors.surface)
                .padding(vertical = 4.dp),
            contentPadding = PaddingValues(horizontal = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            items(
                items = scopeChips,
                key = { it.first },
                contentType = { "omni_scope_chip" },
            ) { (scopeKey, label, count) ->
                val selected = selectedScope == scopeKey
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable { selectedScope = scopeKey },
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(7.dp),
                        color = if (selected) DapColors.gold else DapColors.elevated,
                        border = BorderStroke(
                            0.75.dp,
                            if (selected) DapColors.gold else DapColors.border,
                        ),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                text = label,
                                color = if (selected) DapColors.bg else DapColors.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                maxLines = 1,
                            )
                            Text(
                                text = count.toString(),
                                color = if (selected) DapColors.bg.copy(alpha = 0.72f) else DapColors.textMuted,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                maxLines = 1,
                            )
                        }
                    }
                }
            }
        }

        HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)

        if (omniState.loading && totalMatched == 0) {
            Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(
                    color = DapColors.gold,
                    strokeWidth = 2.dp,
                    modifier = Modifier.size(22.dp),
                )
            }
            return
        }

        if (!showArtists && !showAlbums && !showTracks) {
            LibraryEmptyState(
                title = "未在本地曲库找到「${omniState.query}」",
                subtitle = "支持按艺人、专辑标题、曲目名称及文件路径跨维度检索",
                actionLabel = "清除搜索",
                onAction = onClearSearch,
            )
            return
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 8.dp, bottom = bottomContentPadding),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (showArtists) {
                item(key = "omni_artists_header", contentType = "omni_section_header") {
                    Text(
                        text = "艺人 (${omniState.artistsTotal})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                        modifier = Modifier.padding(vertical = 2.dp),
                    )
                }
                items(
                    items = omniState.artists,
                    key = { "omni_artist_${it.name}" },
                    contentType = { "omni_artist_row" },
                ) { artist ->
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 52.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .clickable { onOpenArtist(artist) },
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.borderSubtle),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            AlbumThumbImage(
                                pathOrUrl = artist.coverPath,
                                sizeDp = 38.dp,
                                isFullStage = false,
                                cornerRadius = 19.dp,
                                contentDescription = artist.name,
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = artist.name,
                                    color = DapColors.textPrimary,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = "${artist.albumCount} 张专辑 · ${artist.trackCount} 首曲目",
                                    color = DapColors.textMuted,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                )
                            }
                            Icon(
                                imageVector = Icons.Rounded.ChevronRight,
                                contentDescription = null,
                                tint = DapColors.textMuted,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }
            }

            if (showAlbums) {
                item(key = "omni_albums_header", contentType = "omni_section_header") {
                    Text(
                        text = "专辑 (${omniState.albumsTotal})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                        modifier = Modifier.padding(top = if (showArtists) 6.dp else 0.dp, bottom = 2.dp),
                    )
                }
                items(
                    items = omniState.albums,
                    key = { "omni_album_${it.id}" },
                    contentType = { "omni_album_row" },
                ) { album ->
                    val compactSpec = remember(album.sampleRate, album.bitDepth, album.formatBadge) {
                        formatAudioSpecUltraCompact(
                            sampleRate = album.sampleRate,
                            bitDepth = album.bitDepth,
                            format = album.formatBadge,
                        )
                    }
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 58.dp)
                            .clip(RoundedCornerShape(9.dp))
                            .clickable { onOpenAlbum(album) },
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.borderSubtle),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            AlbumThumbImage(
                                pathOrUrl = album.coverPath,
                                sizeDp = 42.dp,
                                isFullStage = false,
                                cornerRadius = 6.dp,
                                contentDescription = album.title,
                            )
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Text(
                                    text = album.title,
                                    color = DapColors.textPrimary,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = "${album.artist.ifBlank { "未知艺人" }} · $compactSpec · ${album.trackCount} 首",
                                    color = DapColors.textSecondary,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Icon(
                                imageVector = Icons.Rounded.ChevronRight,
                                contentDescription = null,
                                tint = DapColors.textMuted,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }
            }

            if (showTracks) {
                item(key = "omni_tracks_header", contentType = "omni_section_header") {
                    Text(
                        text = "单曲 (${omniState.tracksTotal})",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                        modifier = Modifier.padding(top = if (showArtists || showAlbums) 6.dp else 0.dp, bottom = 2.dp),
                    )
                }
                val keyedOmniTracks = buildCollisionFreeKeyedItems(omniState.tracks, "omni_trk") { it.id }
                items(
                    items = keyedOmniTracks,
                    key = { it.stableKey },
                    contentType = { "omni_track_row" },
                ) { entry ->
                    val track = entry.item
                    val isCurrent = track.id == currentPlayingTrackId
                    Column(modifier = Modifier.fillMaxWidth()) {
                        AlbumDetailTrackRow(
                            track = track,
                            showDiscPrefix = false,
                            isCurrent = isCurrent,
                            isPlaying = isCurrent && isPlaying,
                            multiSelectActive = false,
                            isSelected = false,
                            overflowCallbacks = trackOverflowCallbacks,
                            onClick = { onPlayTrack(track, omniState.tracks) },
                            onLongClick = { trackOverflowCallbacks.onOpenMoreDialog(track) },
                        )
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    }
                }
            }
        }
    }
}

@Composable
private fun SmartCollectionsSubView(
    state: SmartCollectionsUiState,
    gridColumns: Int,
    playStats: Map<String, AlbumPlayStat>,
    bottomContentPadding: Dp,
    onRefresh: () -> Unit,
    onOpenCollection: (SmartCollectionSummary) -> Unit,
    onBackToList: () -> Unit,
    onPlayCollection: (SmartCollectionSummary) -> Unit,
    onOpenAlbum: (LocalAlbum) -> Unit,
    onAlbumLongPress: (LocalAlbum) -> Unit,
    onSaveCustomCollection: (name: String, rule: SmartCollectionRule) -> Unit,
    onDeleteCustomCollection: (id: String) -> Unit,
) {
    var showCreateDialog by rememberSaveable { mutableStateOf(false) }

    val selected = state.selectedCollection
    if (selected != null) {
        Column(modifier = Modifier.fillMaxSize()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(DapColors.surface)
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onBackToList),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "返回智能专题",
                        tint = DapColors.textPrimary,
                        modifier = Modifier.size(20.dp),
                    )
                }
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = selected.name,
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${state.selectedAlbums.size} 专辑 · ${state.selectedTracks.size} 曲目",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                        maxLines = 1,
                    )
                }
                Surface(
                    onClick = { onPlayCollection(selected) },
                    enabled = state.selectedTracks.isNotEmpty(),
                    modifier = Modifier.heightIn(min = 38.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.gold,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = null,
                            tint = DapColors.onGold,
                            modifier = Modifier.size(16.dp),
                        )
                        Text(
                            text = "整组连播",
                            color = DapColors.onGold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
            HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

            if (state.detailLoading) {
                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(24.dp),
                        color = DapColors.gold,
                        strokeWidth = 2.dp,
                    )
                }
            } else if (state.selectedAlbums.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(24.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "当前规则下暂无匹配专辑",
                        color = DapColors.textSecondary,
                        fontSize = 13.sp,
                    )
                }
            } else {
                LazyVerticalGrid(
                    columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(
                        start = 10.dp,
                        end = 10.dp,
                        top = 10.dp,
                        bottom = bottomContentPadding + 12.dp,
                    ),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    items(
                        items = state.selectedAlbums,
                        key = { "smart_alb_${it.id}" },
                        contentType = { "smart_album_card" },
                    ) { alb ->
                        LocalAlbumGridCard(
                            album = alb,
                            compact = gridColumns >= 3,
                            playCount = playStats[alb.id]?.playCount ?: alb.playCount,
                            onClick = { onOpenAlbum(alb) },
                            onLongClick = { onAlbumLongPress(alb) },
                        )
                    }
                }
            }
        }
        return
    }

    Column(modifier = Modifier.fillMaxSize()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "动态发烧专题 (${state.items.size})",
                color = DapColors.textSecondary,
                style = DapTypography.tabularClock.copy(fontSize = 12.sp),
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Surface(
                    onClick = onRefresh,
                    modifier = Modifier.size(38.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.elevated,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = "刷新智能专题",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
                Surface(
                    onClick = { showCreateDialog = true },
                    modifier = Modifier.heightIn(min = 38.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.gold,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Add,
                            contentDescription = null,
                            tint = DapColors.onGold,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = "新建专题",
                            color = DapColors.onGold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }

        if (state.loading && state.items.isEmpty()) {
            Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(
                    modifier = Modifier.size(24.dp),
                    color = DapColors.gold,
                    strokeWidth = 2.dp,
                )
            }
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(
                    start = 12.dp,
                    end = 12.dp,
                    top = 2.dp,
                    bottom = bottomContentPadding + 16.dp,
                ),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(
                    items = state.items,
                    key = { "smart_item_${it.id}" },
                    contentType = { "smart_collection_card" },
                ) { item ->
                    Surface(
                        onClick = { onOpenCollection(item) },
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(10.dp),
                        color = DapColors.surface,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 12.dp, vertical = 11.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        text = item.name,
                                        color = DapColors.textPrimary,
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f, fill = false),
                                    )
                                    SpecBadgePill(
                                        text = if (item.builtIn) "内置" else "自定义",
                                        tone = if (item.builtIn) BadgeTone.GOLD else BadgeTone.NEUTRAL,
                                        compact = true,
                                    )
                                }
                                if (item.subtitle.isNotBlank()) {
                                    Text(
                                        text = item.subtitle,
                                        color = DapColors.textSecondary,
                                        fontSize = 11.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                Text(
                                    text = "${item.matchingAlbums} 专辑 · ${item.matchingTracks} 曲目",
                                    color = DapColors.textMuted,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                )
                            }

                            Surface(
                                onClick = { onPlayCollection(item) },
                                enabled = item.matchingTracks > 0,
                                modifier = Modifier.heightIn(min = 38.dp),
                                shape = RoundedCornerShape(8.dp),
                                color = DapColors.goldMuted,
                                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.PlayArrow,
                                        contentDescription = null,
                                        tint = DapColors.gold,
                                        modifier = Modifier.size(15.dp),
                                    )
                                    Text(
                                        text = "连播",
                                        color = DapColors.gold,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                            }

                            if (!item.builtIn) {
                                Box(
                                    modifier = Modifier
                                        .size(38.dp)
                                        .clip(RoundedCornerShape(8.dp))
                                        .clickable { onDeleteCustomCollection(item.id) },
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Delete,
                                        contentDescription = "删除自定义专题",
                                        tint = DapColors.textMuted,
                                        modifier = Modifier.size(17.dp),
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showCreateDialog) {
        CreateSmartCollectionDialog(
            saving = state.saving,
            onDismiss = { showCreateDialog = false },
            onConfirm = { name, rule ->
                onSaveCustomCollection(name, rule)
                showCreateDialog = false
            },
        )
    }
}

@Composable
private fun CreateSmartCollectionDialog(
    saving: Boolean,
    onDismiss: () -> Unit,
    onConfirm: (name: String, rule: SmartCollectionRule) -> Unit,
) {
    var name by rememberSaveable { mutableStateOf("") }
    var minDr by rememberSaveable { mutableIntStateOf(0) }
    var minSampleRate by rememberSaveable { mutableIntStateOf(0) }
    var includeDsd by rememberSaveable { mutableStateOf(false) }
    var favoritesOnly by rememberSaveable { mutableStateOf(false) }
    var unplayedOnly by rememberSaveable { mutableStateOf(false) }
    var composerKeyword by rememberSaveable { mutableStateOf("") }
    var labelKeyword by rememberSaveable { mutableStateOf("") }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.92f)
                .imePadding(),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
        ) {
            Column(
                modifier = Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "新建动态智能专题",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(onClick = onDismiss),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("专题名称", fontSize = 12.sp) },
                    placeholder = { Text("例如：DG 古典高动态母带", fontSize = 12.sp) },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = DapColors.gold,
                        unfocusedBorderColor = DapColors.border,
                        focusedTextColor = DapColors.textPrimary,
                        unfocusedTextColor = DapColors.textPrimary,
                        focusedLabelColor = DapColors.gold,
                        unfocusedLabelColor = DapColors.textSecondary,
                    ),
                )

                Text("动态范围门限 (DR)", color = DapColors.textSecondary, fontSize = 11.sp)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    listOf(0 to "不限", 10 to "DR10+", 12 to "DR12+", 14 to "DR14+").forEach { (v, label) ->
                        val active = minDr == v
                        Surface(
                            onClick = { minDr = v },
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 36.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(0.75.dp, if (active) DapColors.gold else DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(
                                    text = label,
                                    color = if (active) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                )
                            }
                        }
                    }
                }

                Text("解析度与 DSD", color = DapColors.textSecondary, fontSize = 11.sp)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    listOf(0 to "不限", 88200 to "88.2k+", 96000 to "96k+", 192000 to "192k+").forEach { (v, label) ->
                        val active = minSampleRate == v
                        Surface(
                            onClick = { minSampleRate = v },
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 36.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(0.75.dp, if (active) DapColors.gold else DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(
                                    text = label,
                                    color = if (active) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                )
                            }
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    listOf(
                        Triple("含 DSD", includeDsd) { includeDsd = !includeDsd },
                        Triple("仅收藏", favoritesOnly) { favoritesOnly = !favoritesOnly },
                        Triple("仅未听", unplayedOnly) { unplayedOnly = !unplayedOnly },
                    ).forEach { (label, active, toggle) ->
                        Surface(
                            onClick = toggle,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 36.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(0.75.dp, if (active) DapColors.gold else DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(
                                    text = label,
                                    color = if (active) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                )
                            }
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    OutlinedTextField(
                        value = composerKeyword,
                        onValueChange = { composerKeyword = it },
                        label = { Text("作曲家关键词", fontSize = 11.sp) },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = DapColors.gold,
                            unfocusedBorderColor = DapColors.border,
                            focusedTextColor = DapColors.textPrimary,
                            unfocusedTextColor = DapColors.textPrimary,
                        ),
                    )
                    OutlinedTextField(
                        value = labelKeyword,
                        onValueChange = { labelKeyword = it },
                        label = { Text("厂牌关键词", fontSize = 11.sp) },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = DapColors.gold,
                            unfocusedBorderColor = DapColors.border,
                            focusedTextColor = DapColors.textPrimary,
                            unfocusedTextColor = DapColors.textPrimary,
                        ),
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Surface(
                        onClick = onDismiss,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text("取消", color = DapColors.textPrimary, fontSize = 12.sp)
                        }
                    }
                    Surface(
                        onClick = {
                            onConfirm(
                                name.trim(),
                                SmartCollectionRule(
                                    minDr = minDr,
                                    minSampleRate = minSampleRate,
                                    includeDsd = includeDsd,
                                    favoritesOnly = favoritesOnly,
                                    unplayedOnly = unplayedOnly,
                                    composerKeyword = composerKeyword.trim(),
                                    labelKeyword = labelKeyword.trim(),
                                    sortBy = if (minDr > 0) "dr_desc" else "added_desc",
                                ),
                            )
                        },
                        enabled = !saving && name.trim().isNotEmpty(),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 44.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.gold,
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Text(
                                text = if (saving) "保存中..." else "保存专题",
                                color = DapColors.onGold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
        }
    }
}
