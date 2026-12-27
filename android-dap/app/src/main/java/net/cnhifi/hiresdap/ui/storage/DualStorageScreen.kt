package net.cnhifi.hiresdap.ui.storage

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.os.storage.StorageManager
import android.provider.DocumentsContract
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.Archive
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.CleaningServices
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.ContentCut
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.CreateNewFolder
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.DoneAll
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.LibraryMusic
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.SdCard
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.rounded.Storage
import androidx.compose.material.icons.rounded.SwapVert
import androidx.compose.material.icons.rounded.Sync
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.DualStorageSnapshot
import net.cnhifi.hiresdap.state.DualStorageVolume
import net.cnhifi.hiresdap.state.FsEntryItem
import net.cnhifi.hiresdap.state.FsTransferProgress
import net.cnhifi.hiresdap.state.JunkCleanupResult
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.state.StorageUiState
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.formatBytesSize
import net.cnhifi.hiresdap.ui.components.formatTransferSpeed
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.io.File
import java.net.Inet4Address
import java.net.NetworkInterface
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

private enum class StorageToolSheet {
    NONE,
    WIFI_SYNC,
    JUNK_CLEANER,
    LIBRARY_DIRS,
}

@Immutable
private data class StorageBrowserSlice(
    val snapshot: DualStorageSnapshot = DualStorageSnapshot(),
    val loading: Boolean = false,
    val activeBrowsePath: String = "",
    val parentBrowsePath: String? = null,
    val dirEntries: List<FsEntryItem> = emptyList(),
    val dirLoading: Boolean = false,
    val selectedPaths: Set<String> = emptySet(),
    val clipboardPaths: List<String> = emptyList(),
    val clipboardIsMove: Boolean = false,
    val containerTracks: Map<String, List<LocalTrack>> = emptyMap(),
    val expandingContainerPath: String? = null,
    val containerExpandError: String? = null,
    val error: String? = null,
)

private fun StorageUiState.toBrowserSlice(): StorageBrowserSlice = StorageBrowserSlice(
    snapshot = snapshot,
    loading = loading,
    activeBrowsePath = activeBrowsePath,
    parentBrowsePath = parentBrowsePath,
    dirEntries = dirEntries,
    dirLoading = dirLoading,
    selectedPaths = selectedPaths,
    clipboardPaths = clipboardPaths,
    clipboardIsMove = clipboardIsMove,
    containerTracks = containerTracks,
    expandingContainerPath = expandingContainerPath,
    containerExpandError = containerExpandError,
    error = error,
)

@Immutable
private data class SettingsStorageSlice(
    val defaultDownloadDir: String = "",
    val extraLibraryDirs: List<String> = emptyList(),
)

@Immutable
private data class JunkSheetSummarySlice(
    val junkCount: Int = 0,
    val junkBytes: Long = 0L,
    val scanLoading: Boolean = false,
    val lastResult: JunkCleanupResult? = null,
)

private data class FsBreadcrumbSegment(
    val label: String,
    val path: String,
)

private val FILE_DATE_FORMATTER: DateTimeFormatter =
    DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm", Locale.US)

private const val MAX_DIR_SCROLL_MEMORY_ENTRIES = 32

private val DIRECTORY_SCROLL_SAVER: Saver<MutableMap<String, Pair<Int, Int>>, ArrayList<String>> =
    Saver(
        save = { map ->
            val entries = map.entries.toList()
            val trimmed = if (entries.size > MAX_DIR_SCROLL_MEMORY_ENTRIES) {
                entries.subList(entries.size - MAX_DIR_SCROLL_MEMORY_ENTRIES, entries.size)
            } else {
                entries
            }
            ArrayList<String>(trimmed.size).apply {
                for ((k, v) in trimmed) {
                    add("$k\t${v.first}\t${v.second}")
                }
            }
        },
        restore = { list ->
            val trimmed = if (list.size > MAX_DIR_SCROLL_MEMORY_ENTRIES) {
                list.subList(list.size - MAX_DIR_SCROLL_MEMORY_ENTRIES, list.size)
            } else {
                list
            }
            val out = LinkedHashMap<String, Pair<Int, Int>>(trimmed.size)
            for (row in trimmed) {
                val parts = row.split('\t')
                if (parts.size == 3) {
                    val idx = parts[1].toIntOrNull() ?: 0
                    val off = parts[2].toIntOrNull() ?: 0
                    out[parts[0]] = idx to off
                }
            }
            out
        },
    )

/**
 * Flagship Dual-Volume POSIX File Manager & Wi-Fi Sync Screen (`375x667 dp` @ 2x, Adreno 610 Zero-Blur 60 FPS).
 *
 * Guarantees:
 * - Zero `Modifier.blur()` / `RenderEffect`, zero emojis, 100% `>= 44.dp` interactive touch targets.
 * - `collectAsStateWithLifecycle()` with sliced low-frequency browser state; `transferProgress`,
 *   `junkProgress`, and `lanSync` byte telemetry live in dedicated leaf composables so high-frequency
 *   ticks NEVER recompose the directory `LazyColumn`.
 * - ZERO automatic `scanJunk = true` calls on screen mount or `ON_RESUME` (only `< 1ms` `statvfs`).
 * - Wi-Fi Sync (`:28920`), Junk Cleaner, and Library Root Binding live in full-width dark-graphite
 *   `ModalBottomSheet` overlays (`0dp` inline chrome steal), plus native lazy `.cue` / `.iso` virtual tracks.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun DualStorageScreen(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
    bottomContentPadding: Dp = 16.dp,
    onRequestAllFilesAccess: (() -> Unit)? = null,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current

    // Low-frequency structural browser slice: excludes transferProgress, junkProgress, and lanSync telemetry
    // so high-frequency copy/move/clean/Wi-Fi ticks NEVER recompose DualStorageScreen or its LazyColumn.
    val browserState by remember(viewModel) {
        viewModel.storageState
            .map { it.toBrowserSlice() }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.toBrowserSlice())

    val settingsSlice by remember(viewModel) {
        viewModel.settingsState
            .map {
                SettingsStorageSlice(
                    defaultDownloadDir = it.settings.defaultDownloadDir,
                    extraLibraryDirs = it.settings.extraLibraryDirs,
                )
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = SettingsStorageSlice(
            defaultDownloadDir = viewModel.settingsState.value.settings.defaultDownloadDir,
            extraLibraryDirs = viewModel.settingsState.value.settings.extraLibraryDirs,
        ),
    )

    // Boolean-only indicators: flip only on start/stop, never on byte/file progress ticks.
    val lanRunning by remember(viewModel) {
        viewModel.storageState
            .map { it.lanSync.running }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.lanSync.running)

    val junkBusy by remember(viewModel) {
        viewModel.storageState
            .map { it.junkScanLoading || it.junkProgress.running }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.storageState.value.junkScanLoading ||
            viewModel.storageState.value.junkProgress.running,
    )

    val topNavReturnTarget by viewModel.topNavReturnTarget.collectAsStateWithLifecycle()

    var hasAllFilesPermission by remember { mutableStateOf(checkAllFilesStoragePermission(context)) }
    var activeSheet by rememberSaveable { mutableStateOf(StorageToolSheet.NONE) }
    var multiSelectMode by rememberSaveable { mutableStateOf(false) }
    var expandedContainerPath by rememberSaveable { mutableStateOf<String?>(null) }

    // Default-On [音乐目录] Smart View + Quick Filter & Sort
    var musicOnlyView by rememberSaveable { mutableStateOf(true) }
    var quickFilterQuery by rememberSaveable { mutableStateOf("") }
    var showQuickFilter by rememberSaveable { mutableStateOf(false) }
    var sortMode by rememberSaveable { mutableStateOf("default") }

    // Per-directory scroll memory `(firstVisibleItemIndex, firstVisibleItemScrollOffset)` (32-entry LRU)
    val dirListState = rememberLazyListState()
    val dirScrollMemory = rememberSaveable(saver = DIRECTORY_SCROLL_SAVER) {
        LinkedHashMap<String, Pair<Int, Int>>()
    }
    var lastScrolledDirPath by rememberSaveable { mutableStateOf("") }

    val saveCurrentDirScroll: () -> Unit = {
        val currentPath = browserState.activeBrowsePath.trim()
        if (currentPath.isNotEmpty() && !browserState.dirLoading) {
            val currentKey = normalizeStorageRootPath(currentPath)
            if (lastScrolledDirPath == currentKey) {
                putDirScrollMemoryLru(
                    dirScrollMemory,
                    currentKey,
                    dirListState.firstVisibleItemIndex to dirListState.firstVisibleItemScrollOffset,
                )
            }
        }
    }

    val navigateToDir: (String, Boolean) -> Unit = { targetPath, resetTargetScroll ->
        val trimmed = targetPath.trim()
        if (trimmed.isNotEmpty()) {
            val currentPath = browserState.activeBrowsePath.trim()
            saveCurrentDirScroll()
            val drillingDown = resetTargetScroll || isChildDirPath(trimmed, currentPath)
            if (drillingDown) {
                dirScrollMemory.remove(normalizeStorageRootPath(trimmed))
            }
            expandedContainerPath = null
            quickFilterQuery = ""
            showQuickFilter = false
            if (browserState.selectedPaths.isNotEmpty()) {
                viewModel.clearFsSelection()
            }
            multiSelectMode = false
            viewModel.browseStorageDir(trimmed)
        }
    }

    val navigateUpDir: () -> Unit = {
        saveCurrentDirScroll()
        expandedContainerPath = null
        quickFilterQuery = ""
        showQuickFilter = false
        if (browserState.selectedPaths.isNotEmpty()) {
            viewModel.clearFsSelection()
        }
        multiSelectMode = false
        viewModel.navigateStorageUp()
    }

    // Dialog states
    var createFolderDialogOpen by remember { mutableStateOf(false) }
    var createFolderInput by remember { mutableStateOf("") }

    var renameTargetEntry by remember { mutableStateOf<Pair<String, String>?>(null) }
    var renameInput by remember { mutableStateOf("") }

    var deleteConfirmPaths by remember { mutableStateOf<List<String>>(emptyList()) }

    var masteringActionEntry by remember { mutableStateOf<FsEntryItem?>(null) }

    var manualDirDialogOpen by remember { mutableStateOf(false) }
    var manualDirInput by remember { mutableStateOf("") }

    val effectiveDefaultDir = browserState.snapshot.defaultMusicDir
        .ifBlank { settingsSlice.defaultDownloadDir }
        .ifBlank { "/storage/emulated/0/Music" }

    val volumes = remember(browserState.snapshot.volumes, effectiveDefaultDir, hasAllFilesPermission) {
        val nativeVolumes = browserState.snapshot.volumes
        val fallbackVolumes = probeFallbackStorageVolumes(context, effectiveDefaultDir)
        orderStorageVolumesForSwitcher(mergeStorageVolumes(nativeVolumes, fallbackVolumes))
    }

    val customDirs = remember(
        browserState.snapshot.extraLibraryDirs,
        settingsSlice.extraLibraryDirs,
    ) {
        (browserState.snapshot.extraLibraryDirs + settingsSlice.extraLibraryDirs)
            .map { it.trim() }
            .filter { it.isNotEmpty() }
            .distinct()
    }

    val legacyPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestMultiplePermissions(),
    ) {
        val granted = checkAllFilesStoragePermission(context)
        hasAllFilesPermission = granted
        viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
        val activePath = viewModel.storageState.value.activeBrowsePath
        if (granted && activePath.isNotBlank()) {
            viewModel.browseStorageDir(activePath)
        }
    }

    val folderPickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocumentTree(),
    ) { treeUri ->
        if (treeUri != null) {
            val resolved = resolveTreeUriToPosixPath(context, treeUri, volumes)
            if (!resolved.isNullOrBlank()) {
                viewModel.addExtraLibraryDir(resolved)
                viewModel.browseStorageDir(resolved)
                viewModel.pushToast("已添加并打开目录: $resolved", ToastTone.SUCCESS)
            } else {
                viewModel.pushToast("无法解析目录路径，请手动输入完整存储卡路径", ToastTone.WARNING)
                manualDirDialogOpen = true
            }
        }
    }

    // Fast < 1ms statvfs refresh ONLY — NEVER scanJunk = true automatically!
    LaunchedEffect(Unit) {
        val granted = checkAllFilesStoragePermission(context)
        hasAllFilesPermission = granted
        viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
        val snap = viewModel.storageState.value
        if (snap.activeBrowsePath.isNotBlank() &&
            snap.dirEntries.isEmpty() &&
            !snap.dirLoading
        ) {
            viewModel.browseStorageDir(snap.activeBrowsePath)
        }
    }

    // Auto-open initial storage root when activeBrowsePath has not been initialized yet
    LaunchedEffect(volumes, browserState.activeBrowsePath) {
        if (browserState.activeBrowsePath.isBlank() && !browserState.dirLoading && volumes.isNotEmpty()) {
            val preferred = volumes.firstOrNull {
                it.isDefaultTarget || isPathUnderVolumeRoot(effectiveDefaultDir, it.rootPath)
            } ?: volumes.firstOrNull { isRemovableVolume(it) } ?: volumes.first()
            if (preferred.rootPath.isNotBlank()) {
                viewModel.browseStorageDir(preferred.rootPath)
            }
        }
    }

    // ON_RESUME: strictly scanJunk = false (zero 250k-entry SD card stall!)
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                val wasGranted = hasAllFilesPermission
                val granted = checkAllFilesStoragePermission(context)
                hasAllFilesPermission = granted
                viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
                if (granted && !wasGranted) {
                    val target = viewModel.storageState.value.activeBrowsePath.ifBlank {
                        volumes.firstOrNull()?.rootPath.orEmpty()
                    }
                    if (target.isNotBlank()) {
                        viewModel.browseStorageDir(target)
                    }
                }
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    // Exit manual multiSelectMode & restore per-directory scroll position ONLY after !browserState.dirLoading
    LaunchedEffect(browserState.activeBrowsePath, browserState.dirLoading) {
        val activePath = browserState.activeBrowsePath.trim()
        if (browserState.selectedPaths.isEmpty()) {
            multiSelectMode = false
        }
        if (activePath.isNotEmpty() && !browserState.dirLoading) {
            val normKey = normalizeStorageRootPath(activePath)
            if (lastScrolledDirPath != normKey) {
                expandedContainerPath = null
                if (lastScrolledDirPath.isNotEmpty()) {
                    quickFilterQuery = ""
                    showQuickFilter = false
                }
                val saved = dirScrollMemory[normKey]
                if (saved != null) {
                    dirListState.scrollToItem(
                        saved.first.coerceAtLeast(0),
                        saved.second.coerceAtLeast(0),
                    )
                } else {
                    dirListState.scrollToItem(0, 0)
                }
                lastScrolledDirPath = normKey
            }
        }
    }

    // Continuously persist (firstVisibleItemIndex, firstVisibleItemScrollOffset) into LRU dirScrollMemory
    // while !browserState.dirLoading and after restoration for the active directory completes.
    LaunchedEffect(browserState.activeBrowsePath, browserState.dirLoading, lastScrolledDirPath) {
        val activePath = browserState.activeBrowsePath.trim()
        if (activePath.isEmpty() || browserState.dirLoading) return@LaunchedEffect
        val normKey = normalizeStorageRootPath(activePath)
        if (lastScrolledDirPath != normKey) return@LaunchedEffect

        snapshotFlow {
            dirListState.firstVisibleItemIndex to dirListState.firstVisibleItemScrollOffset
        }
            .distinctUntilChanged()
            .collect { pos ->
                putDirScrollMemoryLru(dirScrollMemory, normKey, pos)
            }
    }

    // BackHandler: dialogs -> open modal sheet -> selection mode -> expanded accordion -> quick filter ->
    // single-back return to NowPlayingStage (when at enteredStoragePath) -> parent dir
    val hasOpenDialog = masteringActionEntry != null ||
        createFolderDialogOpen ||
        renameTargetEntry != null ||
        deleteConfirmPaths.isNotEmpty() ||
        manualDirDialogOpen

    val isFilterActive = showQuickFilter || quickFilterQuery.isNotEmpty()
    val matchesNavReturnEntryPath = remember(
        browserState.activeBrowsePath,
        topNavReturnTarget?.enteredStoragePath,
    ) {
        val entered = topNavReturnTarget?.enteredStoragePath?.trim()?.trimEnd('/').orEmpty()
        val active = browserState.activeBrowsePath.trim().trimEnd('/')
        entered.isNotEmpty() && (active == entered || pathsEqualNormalized(active, entered))
    }

    BackHandler(
        enabled = hasOpenDialog ||
            activeSheet != StorageToolSheet.NONE ||
            browserState.selectedPaths.isNotEmpty() ||
            multiSelectMode ||
            expandedContainerPath != null ||
            isFilterActive ||
            matchesNavReturnEntryPath ||
            browserState.parentBrowsePath != null,
    ) {
        when {
            masteringActionEntry != null -> masteringActionEntry = null
            createFolderDialogOpen -> createFolderDialogOpen = false
            renameTargetEntry != null -> renameTargetEntry = null
            deleteConfirmPaths.isNotEmpty() -> deleteConfirmPaths = emptyList()
            manualDirDialogOpen -> manualDirDialogOpen = false
            activeSheet != StorageToolSheet.NONE -> activeSheet = StorageToolSheet.NONE
            browserState.selectedPaths.isNotEmpty() || multiSelectMode -> {
                multiSelectMode = false
                viewModel.clearFsSelection()
            }
            expandedContainerPath != null -> expandedContainerPath = null
            isFilterActive -> {
                quickFilterQuery = ""
                showQuickFilter = false
            }
            matchesNavReturnEntryPath -> {
                viewModel.popNavReturnTarget()
            }
            else -> navigateUpDir()
        }
    }

    val isOSAllFilesGranted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        hasAllFilesPermission
    } else {
        hasAllFilesPermission || browserState.snapshot.hasAllFilesAccess
    }

    val breadcrumbs = remember(browserState.activeBrowsePath, volumes) {
        buildFsBreadcrumbs(browserState.activeBrowsePath, volumes)
    }

    val hiddenSystemCount = remember(browserState.dirEntries, musicOnlyView) {
        if (!musicOnlyView) 0 else browserState.dirEntries.count { isSystemOrNonMusicEntry(it) }
    }

    val visibleEntries = remember(
        browserState.dirEntries,
        musicOnlyView,
        quickFilterQuery,
        sortMode,
    ) {
        val trimmedQuery = quickFilterQuery.trim()
        val filtered = browserState.dirEntries
            .asSequence()
            .filter { entry ->
                if (musicOnlyView && isSystemOrNonMusicEntry(entry)) return@filter false
                if (trimmedQuery.isNotEmpty() && !entry.name.contains(trimmedQuery, ignoreCase = true)) {
                    return@filter false
                }
                true
            }
            .distinctBy { it.path }
            .toList()
        when (sortMode) {
            "time" -> filtered.sortedWith(
                compareByDescending<FsEntryItem> { it.isDir }
                    .thenByDescending { it.modifiedAt }
                    .thenComparator { a, b -> naturalCompareFsNames(a.name, b.name) },
            )
            "size" -> filtered.sortedWith(
                compareByDescending<FsEntryItem> { it.isDir }
                    .thenByDescending { if (it.isDir) it.childCount.toLong() else it.sizeBytes }
                    .thenByDescending { it.sizeBytes }
                    .thenComparator { a, b -> naturalCompareFsNames(a.name, b.name) },
            )
            else -> filtered.sortedWith(
                compareByDescending<FsEntryItem> { it.isDir }
                    .thenBy { if (it.isDir) isSystemOrNonMusicEntry(it) else false }
                    .thenByDescending {
                        if (it.isDir) {
                            it.childCount > 0 && it.hasPlayableMedia && !isSystemOrNonMusicEntry(it)
                        } else {
                            false
                        }
                    }
                    .thenComparator { a, b -> naturalCompareFsNames(a.name, b.name) },
            )
        }
    }

    val dirHasPlayableMedia = remember(browserState.dirEntries) {
        browserState.dirEntries.any { it.isAudio || it.isCue || it.isSacdIso }
    }

    val inSelectionMode = multiSelectMode || browserState.selectedPaths.isNotEmpty()
    val hasJunk = browserState.snapshot.hiddenJunkCount > 0

    val handleEntryClick: (FsEntryItem, Boolean) -> Unit = { entry, isContainer ->
        if (inSelectionMode) {
            viewModel.toggleFsSelection(entry.path)
        } else {
            when {
                entry.isDir -> {
                    navigateToDir(entry.path, true)
                }
                isContainer -> {
                    if (expandedContainerPath == entry.path) {
                        expandedContainerPath = null
                    } else {
                        expandedContainerPath = entry.path
                        if (!browserState.containerTracks.containsKey(entry.path)) {
                            viewModel.expandContainerTracks(entry.path)
                        }
                    }
                }
                entry.isAudio -> {
                    val parentDir = browserState.activeBrowsePath.ifBlank {
                        File(entry.path).parent.orEmpty()
                    }
                    viewModel.playStorageFolder(parentDir, entry.path)
                }
                else -> {
                    viewModel.pushToast("长按可多选或管理该文件", ToastTone.INFO)
                }
            }
        }
    }

    val handleEntryLongClick: (FsEntryItem) -> Unit = { entry ->
        multiSelectMode = true
        viewModel.toggleFsSelection(entry.path)
    }

    val handleToggleSelect: (String) -> Unit = { path ->
        multiSelectMode = true
        viewModel.toggleFsSelection(path)
    }

    val handleQuickPlayFolder: (String) -> Unit = { folderPath ->
        viewModel.playStorageFolder(folderPath, null)
    }

    val handleQuickMasteringTool: (FsEntryItem) -> Unit = { entry ->
        masteringActionEntry = entry
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(DapColors.bg)
            .imePadding(),
    ) {
        LazyColumn(
            state = dirListState,
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentPadding = PaddingValues(
                bottom = bottomContentPadding,
            ),
        ) {
            // 1. Clean 375dp Top Header Bar + 44dp Compact Sheet Triggers (Wi-Fi | 整理 | 目录 | 刷新)
            item(key = "fs_top_header", contentType = "header") {
                FileManagerTopHeader(
                    loading = browserState.loading || browserState.dirLoading,
                    lanRunning = lanRunning,
                    wifiSheetOpen = activeSheet == StorageToolSheet.WIFI_SYNC,
                    junkSheetOpen = activeSheet == StorageToolSheet.JUNK_CLEANER,
                    hasJunk = hasJunk,
                    junkBusy = junkBusy,
                    dirsSheetOpen = activeSheet == StorageToolSheet.LIBRARY_DIRS,
                    hasExtraDirs = customDirs.isNotEmpty(),
                    onOpenWifiSheet = { activeSheet = StorageToolSheet.WIFI_SYNC },
                    onOpenJunkSheet = { activeSheet = StorageToolSheet.JUNK_CLEANER },
                    onOpenDirsSheet = { activeSheet = StorageToolSheet.LIBRARY_DIRS },
                    onRefresh = {
                        val granted = checkAllFilesStoragePermission(context)
                        hasAllFilesPermission = granted
                        viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
                        val activePath = browserState.activeBrowsePath
                        if (activePath.isNotBlank()) {
                            viewModel.browseStorageDir(activePath)
                        }
                    },
                )
            }

            // 2. Non-intrusive 32dp Active Wi-Fi Status Chip (ONLY when Wi-Fi server is running; isolated leaf)
            if (lanRunning) {
                item(key = "fs_lan_active_chip", contentType = "lan_chip") {
                    ActiveLanSyncStatusChipLeaf(
                        viewModel = viewModel,
                        onOpenWifiSheet = { activeSheet = StorageToolSheet.WIFI_SYNC },
                    )
                }
            }

            // 3. MANAGE_EXTERNAL_STORAGE Permission Prompt Banner
            if (!isOSAllFilesGranted) {
                item(key = "fs_permission_banner", contentType = "banner") {
                    Box(modifier = Modifier.padding(horizontal = 12.dp, vertical = 4.dp)) {
                        AllFilesAccessPromptCard(
                            onGrantClick = {
                                if (onRequestAllFilesAccess != null) {
                                    onRequestAllFilesAccess.invoke()
                                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                                    launchAllFilesAccessSettings(context)
                                } else {
                                    legacyPermissionLauncher.launch(
                                        arrayOf(
                                            Manifest.permission.READ_EXTERNAL_STORAGE,
                                            Manifest.permission.WRITE_EXTERNAL_STORAGE,
                                        ),
                                    )
                                }
                            },
                        )
                    }
                }
            }

            // 4. Compact 2-Column Dual-Disk Volume Cards (zero redundant default-download banner!)
            item(key = "fs_dual_volume_switcher", contentType = "switcher") {
                DualVolumeSwitcherStrip(
                    volumes = volumes,
                    activeBrowsePath = browserState.activeBrowsePath,
                    effectiveDefaultDir = effectiveDefaultDir,
                    onSelectVolume = { volume ->
                        navigateToDir(volume.rootPath, false)
                    },
                    onProbeTfSlot = {
                        val granted = checkAllFilesStoragePermission(context)
                        hasAllFilesPermission = granted
                        viewModel.refreshStorageSnapshot(hasAllFilesAccess = granted, scanJunk = false)
                    },
                )
            }

            // 5. Sticky Interactive Breadcrumb + Smart View / Filter / Sort / Quick Actions Bar
            stickyHeader(
                key = "fs_sticky_breadcrumb_bar",
                contentType = "sticky_breadcrumb",
            ) {
                BreadcrumbAndQuickActionsBar(
                    breadcrumbs = breadcrumbs,
                    canNavigateUp = browserState.parentBrowsePath != null,
                    hasPlayableMedia = dirHasPlayableMedia,
                    inSelectionMode = inSelectionMode,
                    selectedCount = browserState.selectedPaths.size,
                    visibleCount = visibleEntries.size,
                    totalCount = browserState.dirEntries.size,
                    musicOnlyView = musicOnlyView,
                    sortMode = sortMode,
                    showQuickFilter = showQuickFilter,
                    quickFilterQuery = quickFilterQuery,
                    onCrumbClick = { targetPath ->
                        if (!pathsEqualNormalized(targetPath, browserState.activeBrowsePath)) {
                            navigateToDir(targetPath, false)
                        }
                    },
                    onNavigateUp = {
                        navigateUpDir()
                    },
                    onCreateFolder = {
                        createFolderInput = ""
                        createFolderDialogOpen = true
                    },
                    onPlayCurrentFolder = {
                        if (browserState.activeBrowsePath.isNotBlank()) {
                            viewModel.playStorageFolder(browserState.activeBrowsePath, null)
                        }
                    },
                    onToggleMultiSelect = {
                        if (inSelectionMode) {
                            multiSelectMode = false
                            viewModel.clearFsSelection()
                        } else {
                            multiSelectMode = true
                        }
                    },
                    onToggleMusicOnlyView = {
                        musicOnlyView = !musicOnlyView
                    },
                    onCycleSortMode = {
                        sortMode = when (sortMode) {
                            "default" -> "time"
                            "time" -> "size"
                            else -> "default"
                        }
                    },
                    onToggleQuickFilter = {
                        if (showQuickFilter || quickFilterQuery.isNotEmpty()) {
                            quickFilterQuery = ""
                            showQuickFilter = false
                        } else {
                            showQuickFilter = true
                        }
                    },
                    onQuickFilterQueryChange = { query ->
                        quickFilterQuery = query
                    },
                    onClearQuickFilter = {
                        if (quickFilterQuery.isNotEmpty()) {
                            quickFilterQuery = ""
                        } else {
                            showQuickFilter = false
                        }
                    },
                )
            }

            // Optional Error Strip
            if (!browserState.error.isNullOrBlank()) {
                item(key = "fs_error_banner", contentType = "error") {
                    FsErrorBanner(
                        errorText = browserState.error.orEmpty(),
                        onRetry = {
                            if (browserState.activeBrowsePath.isNotBlank()) {
                                viewModel.browseStorageDir(browserState.activeBrowsePath)
                            } else {
                                viewModel.refreshStorageSnapshot(
                                    hasAllFilesAccess = hasAllFilesPermission,
                                    scanJunk = false,
                                )
                            }
                        },
                    )
                }
            }

            // 6. 60 FPS POSIX Directory & File Entries + Native Lazy .cue / .iso Virtual Track Rows
            when {
                browserState.dirLoading && browserState.dirEntries.isEmpty() -> {
                    item(key = "fs_dir_loading", contentType = "status") {
                        FsLoadingPlaceholder()
                    }
                }

                browserState.dirEntries.isEmpty() -> {
                    item(key = "fs_dir_empty", contentType = "status") {
                        FsEmptyDirectoryState(
                            hasPermission = isOSAllFilesGranted,
                            activePath = browserState.activeBrowsePath,
                            onCreateFolder = {
                                createFolderInput = ""
                                createFolderDialogOpen = true
                            },
                        )
                    }
                }

                visibleEntries.isEmpty() -> {
                    item(key = "fs_dir_filtered_empty", contentType = "status") {
                        FsFilteredEmptyState(
                            quickFilterQuery = quickFilterQuery,
                            hiddenSystemCount = hiddenSystemCount,
                            onClearFilter = {
                                quickFilterQuery = ""
                                showQuickFilter = false
                            },
                            onShowAllFiles = {
                                musicOnlyView = false
                            },
                        )
                    }
                }

                else -> {
                    val entries = visibleEntries
                    val expandedIdx = if (!inSelectionMode && expandedContainerPath != null) {
                        entries.indexOfFirst {
                            it.path == expandedContainerPath && (isCueEntry(it) || isSacdIsoEntry(it))
                        }
                    } else {
                        -1
                    }

                    if (expandedIdx < 0) {
                        emitStorageEntryItems(
                            entries = entries,
                            selectedPaths = browserState.selectedPaths,
                            effectiveDefaultDir = effectiveDefaultDir,
                            inSelectionMode = inSelectionMode,
                            expandedContainerPath = null,
                            onEntryClick = handleEntryClick,
                            onEntryLongClick = handleEntryLongClick,
                            onToggleSelect = handleToggleSelect,
                            onQuickPlayFolder = handleQuickPlayFolder,
                            onQuickMasteringTool = handleQuickMasteringTool,
                        )
                    } else {
                        val expandedEntry = entries[expandedIdx]
                        val expandedIsCue = isCueEntry(expandedEntry)
                        val expandedTracks = browserState.containerTracks[expandedEntry.path].orEmpty()
                        val isExpanding = browserState.expandingContainerPath == expandedEntry.path
                        val expandErr = browserState.containerExpandError

                        emitStorageEntryItems(
                            entries = entries.subList(0, expandedIdx + 1),
                            selectedPaths = browserState.selectedPaths,
                            effectiveDefaultDir = effectiveDefaultDir,
                            inSelectionMode = inSelectionMode,
                            expandedContainerPath = expandedEntry.path,
                            onEntryClick = handleEntryClick,
                            onEntryLongClick = handleEntryLongClick,
                            onToggleSelect = handleToggleSelect,
                            onQuickPlayFolder = handleQuickPlayFolder,
                            onQuickMasteringTool = handleQuickMasteringTool,
                        )

                        item(
                            key = "c_hdr_${expandedEntry.path}",
                            contentType = "container_header",
                        ) {
                            ExpandedContainerHeaderRow(
                                isCue = expandedIsCue,
                                trackCount = expandedTracks.size,
                                onPlayWholeContainer = {
                                    val folder = browserState.activeBrowsePath.ifBlank {
                                        File(expandedEntry.path).parent.orEmpty()
                                    }
                                    viewModel.playStorageFolder(folder, expandedEntry.path)
                                },
                                onOpenMasteringTool = {
                                    masteringActionEntry = expandedEntry
                                },
                            )
                        }

                        when {
                            isExpanding -> {
                                item(
                                    key = "c_loading_${expandedEntry.path}",
                                    contentType = "container_status",
                                ) {
                                    ExpandedContainerLoadingRow(isCue = expandedIsCue)
                                }
                            }

                            !expandErr.isNullOrBlank() -> {
                                item(
                                    key = "c_err_${expandedEntry.path}",
                                    contentType = "container_status",
                                ) {
                                    ExpandedContainerErrorRow(
                                        errorText = expandErr,
                                        onRetry = { viewModel.expandContainerTracks(expandedEntry.path) },
                                    )
                                }
                            }

                            expandedTracks.isEmpty() -> {
                                item(
                                    key = "c_empty_${expandedEntry.path}",
                                    contentType = "container_status",
                                ) {
                                    ExpandedContainerEmptyRow()
                                }
                            }

                            else -> {
                                itemsIndexed(
                                    items = expandedTracks,
                                    key = { idx, t -> "c_${expandedEntry.path}_${idx}_${t.id}" },
                                    contentType = { _, _ -> "container_track" },
                                ) { idx, track ->
                                    ExpandedContainerTrackRow(
                                        index = idx,
                                        track = track,
                                        isLast = idx == expandedTracks.lastIndex,
                                        onPlay = { viewModel.playContainerTrack(expandedEntry.path, track) },
                                    )
                                }
                            }
                        }

                        if (expandedIdx + 1 < entries.size) {
                            emitStorageEntryItems(
                                entries = entries.subList(expandedIdx + 1, entries.size),
                                selectedPaths = browserState.selectedPaths,
                                effectiveDefaultDir = effectiveDefaultDir,
                                inSelectionMode = inSelectionMode,
                                expandedContainerPath = expandedEntry.path,
                                onEntryClick = handleEntryClick,
                                onEntryLongClick = handleEntryLongClick,
                                onToggleSelect = handleToggleSelect,
                                onQuickPlayFolder = handleQuickPlayFolder,
                                onQuickMasteringTool = handleQuickMasteringTool,
                            )
                        }
                    }

                    if (musicOnlyView && hiddenSystemCount > 0) {
                        item(key = "fs_hidden_system_footer", contentType = "hidden_footer") {
                            HiddenSystemEntriesFooterChip(
                                hiddenCount = hiddenSystemCount,
                                onShowAll = { musicOnlyView = false },
                            )
                        }
                    }
                }
            }
        }

        // ====================================================================
        // Docked Bottom Overlays: Isolated Live Transfer Leaf / Clipboard / Multi-Select
        // ====================================================================

        FsLiveTransferProgressDockLeaf(viewModel = viewModel)

        if (browserState.clipboardPaths.isNotEmpty()) {
            FsClipboardStickyGoldBannerLeaf(
                viewModel = viewModel,
                itemCount = browserState.clipboardPaths.size,
                isMove = browserState.clipboardIsMove,
                targetBrowsePath = browserState.activeBrowsePath,
                onPasteHere = {
                    val dest = browserState.activeBrowsePath.trim()
                    if (dest.isNotEmpty()) {
                        viewModel.pasteFsClipboard(dest)
                    }
                },
                onCancelClipboard = { viewModel.clearFsClipboard() },
            )
        }

        if (browserState.selectedPaths.isNotEmpty()) {
            val selectedCount = browserState.selectedPaths.size
            val visibleCount = visibleEntries.size
            val visibleSelectedCount = visibleEntries.count { browserState.selectedPaths.contains(it.path) }
            val allVisibleSelected = visibleCount > 0 && visibleSelectedCount == visibleCount
            val singleSelectedPath = if (selectedCount == 1) browserState.selectedPaths.first() else null
            FsMultiSelectActionDock(
                selectedCount = selectedCount,
                visibleCount = visibleCount,
                allVisibleSelected = allVisibleSelected,
                canRename = singleSelectedPath != null,
                onToggleSelectAll = {
                    if (allVisibleSelected) {
                        viewModel.clearFsSelection()
                    } else if (visibleCount == browserState.dirEntries.size) {
                        viewModel.selectAllFsEntries()
                    } else {
                        for (entry in visibleEntries) {
                            if (!browserState.selectedPaths.contains(entry.path)) {
                                viewModel.toggleFsSelection(entry.path)
                            }
                        }
                    }
                },
                onClearSelection = {
                    multiSelectMode = false
                    viewModel.clearFsSelection()
                },
                onCopy = {
                    val paths = browserState.selectedPaths.toList()
                    if (paths.isNotEmpty()) {
                        viewModel.stageFsClipboard(paths = paths, isMove = false)
                        multiSelectMode = false
                        viewModel.clearFsSelection()
                    }
                },
                onCutMove = {
                    val paths = browserState.selectedPaths.toList()
                    if (paths.isNotEmpty()) {
                        viewModel.stageFsClipboard(paths = paths, isMove = true)
                        multiSelectMode = false
                        viewModel.clearFsSelection()
                    }
                },
                onRename = {
                    val path = singleSelectedPath ?: return@FsMultiSelectActionDock
                    val currentName = browserState.dirEntries
                        .firstOrNull { it.path == path }
                        ?.name
                        ?: path.trimEnd('/').substringAfterLast('/')
                    renameTargetEntry = path to currentName
                    renameInput = currentName
                },
                onDelete = {
                    val paths = browserState.selectedPaths.toList()
                    if (paths.isNotEmpty()) {
                        deleteConfirmPaths = paths
                    }
                },
            )
        }
    }

    // ========================================================================
    // Dark-Graphite ModalBottomSheet Tool Overlays (0dp Inline Chrome Steal)
    // ========================================================================

    when (activeSheet) {
        StorageToolSheet.WIFI_SYNC -> {
            WifiLanSyncModalSheet(
                viewModel = viewModel,
                fallbackTargetDir = effectiveDefaultDir,
                onCopyText = { payload ->
                    copyTextToClipboard(context, "HiResDesk LAN Sync URL", payload)
                    viewModel.pushToast("已复制传歌地址与 PIN", ToastTone.SUCCESS)
                },
                onDismiss = { activeSheet = StorageToolSheet.NONE },
            )
        }

        StorageToolSheet.JUNK_CLEANER -> {
            JunkCleanerModalSheet(
                viewModel = viewModel,
                onDismiss = { activeSheet = StorageToolSheet.NONE },
            )
        }

        StorageToolSheet.LIBRARY_DIRS -> {
            LibraryRootsModalSheet(
                activeBrowsePath = browserState.activeBrowsePath,
                defaultMusicDir = effectiveDefaultDir,
                extraDirs = customDirs,
                onBrowseDir = { dir ->
                    activeSheet = StorageToolSheet.NONE
                    navigateToDir(dir, false)
                },
                onPickSafFolder = {
                    runCatching { folderPickerLauncher.launch(null) }
                        .onFailure { manualDirDialogOpen = true }
                },
                onManualAdd = {
                    manualDirInput = browserState.activeBrowsePath.ifBlank { effectiveDefaultDir }
                    manualDirDialogOpen = true
                },
                onSetAsDefault = { path ->
                    viewModel.setDefaultMusicDir(path)
                    viewModel.pushToast("已设为默认下载目录: $path", ToastTone.SUCCESS)
                },
                onToggleExtraDir = { path, isExtra ->
                    if (isExtra) {
                        viewModel.removeExtraLibraryDir(path)
                        viewModel.pushToast("已从曲库扫描源移除", ToastTone.INFO)
                    } else {
                        viewModel.addExtraLibraryDir(path)
                        viewModel.pushToast("已加入曲库扫描源: $path", ToastTone.SUCCESS)
                    }
                },
                onRemoveDir = { path ->
                    viewModel.removeExtraLibraryDir(path)
                },
                onDismiss = { activeSheet = StorageToolSheet.NONE },
            )
        }

        StorageToolSheet.NONE -> Unit
    }

    // ========================================================================
    // Modal Dialogs: .cue / SACD .iso Action, New Folder, Rename, Delete, Manual Dir
    // ========================================================================

    masteringActionEntry?.let { entry ->
        val isCue = isCueEntry(entry)
        val isIso = isSacdIsoEntry(entry)
        MasteringEntryActionDialog(
            entry = entry,
            isCue = isCue,
            isSacdIso = isIso,
            onDismiss = { masteringActionEntry = null },
            onPlayNow = {
                val targetEntry = entry
                masteringActionEntry = null
                val folder = browserState.activeBrowsePath.ifBlank {
                    File(targetEntry.path).parent.orEmpty()
                }
                viewModel.playStorageFolder(folder, targetEntry.path)
            },
            onLaunchMasteringTool = {
                val targetEntry = entry
                masteringActionEntry = null
                if (isCue) {
                    viewModel.openCueSplitterWithPath(targetEntry.path)
                } else if (isIso) {
                    viewModel.openSacdExtractorWithPath(targetEntry.path)
                }
            },
            onSelectEntry = {
                val targetEntry = entry
                masteringActionEntry = null
                multiSelectMode = true
                viewModel.toggleFsSelection(targetEntry.path)
            },
        )
    }

    if (createFolderDialogOpen) {
        CreateFolderDialog(
            parentPath = browserState.activeBrowsePath,
            folderName = createFolderInput,
            onFolderNameChange = { createFolderInput = it },
            onDismiss = { createFolderDialogOpen = false },
            onConfirm = {
                val cleaned = createFolderInput.trim()
                val parent = browserState.activeBrowsePath.trim()
                if (!isValidPosixSingleName(cleaned)) {
                    viewModel.pushToast("请输入合法的文件夹名称（不含 / 或 \\）", ToastTone.WARNING)
                } else if (parent.isNotEmpty()) {
                    createFolderDialogOpen = false
                    viewModel.createStorageFolder(parent, cleaned)
                }
            },
        )
    }

    renameTargetEntry?.let { (targetPath, originalName) ->
        RenameEntryDialog(
            originalName = originalName,
            newName = renameInput,
            onNewNameChange = { renameInput = it },
            onDismiss = { renameTargetEntry = null },
            onConfirm = {
                val cleaned = renameInput.trim()
                when {
                    !isValidPosixSingleName(cleaned) -> {
                        viewModel.pushToast("请输入合法的名称（不含 / 或 \\）", ToastTone.WARNING)
                    }
                    cleaned == originalName -> {
                        renameTargetEntry = null
                    }
                    else -> {
                        renameTargetEntry = null
                        multiSelectMode = false
                        viewModel.renameStorageEntry(targetPath, cleaned)
                    }
                }
            },
        )
    }

    if (deleteConfirmPaths.isNotEmpty()) {
        DeleteEntriesConfirmDialog(
            paths = deleteConfirmPaths,
            browsePath = browserState.activeBrowsePath,
            onDismiss = { deleteConfirmPaths = emptyList() },
            onConfirmDelete = {
                val targets = deleteConfirmPaths
                deleteConfirmPaths = emptyList()
                multiSelectMode = false
                viewModel.deleteStorageEntries(targets)
            },
        )
    }

    if (manualDirDialogOpen) {
        ManualLibraryDirDialog(
            pathInput = manualDirInput,
            onPathInputChange = { manualDirInput = it },
            onDismiss = { manualDirDialogOpen = false },
            onConfirm = {
                val cleaned = manualDirInput.trim()
                if (cleaned.startsWith("/")) {
                    manualDirDialogOpen = false
                    viewModel.addExtraLibraryDir(cleaned)
                    viewModel.pushToast("已添加曲库目录: $cleaned", ToastTone.SUCCESS)
                } else {
                    viewModel.pushToast("请输入以 / 开头的完整存储卡路径", ToastTone.WARNING)
                }
            },
        )
    }
}

// ============================================================================
// Top Header Bar (Strict 375dp Fit + 44dp Triggers) & Active Wi-Fi 32dp Chip
// ============================================================================

@Composable
private fun FileManagerTopHeader(
    loading: Boolean,
    lanRunning: Boolean,
    wifiSheetOpen: Boolean,
    junkSheetOpen: Boolean,
    hasJunk: Boolean,
    junkBusy: Boolean,
    dirsSheetOpen: Boolean,
    hasExtraDirs: Boolean,
    onOpenWifiSheet: () -> Unit,
    onOpenJunkSheet: () -> Unit,
    onOpenDirsSheet: () -> Unit,
    onRefresh: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = 12.dp, end = 10.dp, top = 6.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            modifier = Modifier.weight(1f, fill = false),
        ) {
            Icon(
                imageVector = Icons.Rounded.Storage,
                contentDescription = null,
                tint = DapColors.gold,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = "存储",
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
        }

        Spacer(modifier = Modifier.width(6.dp))

        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            HeaderCompactTrigger(
                label = "Wi-Fi",
                icon = Icons.Rounded.Wifi,
                active = wifiSheetOpen || lanRunning,
                accentColor = DapColors.cyan,
                mutedBg = DapColors.cyanMuted,
                showBadgeDot = lanRunning,
                badgeColor = DapColors.emerald,
                minWidth = 48.dp,
                onClick = onOpenWifiSheet,
            )

            HeaderCompactTrigger(
                label = "整理",
                icon = Icons.Rounded.CleaningServices,
                active = junkSheetOpen || junkBusy,
                accentColor = DapColors.gold,
                mutedBg = DapColors.goldMuted,
                showBadgeDot = hasJunk || junkBusy,
                badgeColor = if (junkBusy) DapColors.gold else DapColors.amber,
                minWidth = 44.dp,
                onClick = onOpenJunkSheet,
            )

            HeaderCompactTrigger(
                label = "目录",
                icon = Icons.Rounded.FolderOpen,
                active = dirsSheetOpen,
                accentColor = DapColors.emerald,
                mutedBg = DapColors.emeraldMuted,
                showBadgeDot = hasExtraDirs,
                badgeColor = DapColors.emerald,
                minWidth = 44.dp,
                onClick = onOpenDirsSheet,
            )

            HeaderRefreshTrigger(
                loading = loading,
                onClick = onRefresh,
            )
        }
    }
}

@Composable
private fun HeaderCompactTrigger(
    label: String,
    icon: ImageVector,
    active: Boolean,
    accentColor: Color,
    mutedBg: Color,
    showBadgeDot: Boolean,
    badgeColor: Color,
    minWidth: Dp,
    onClick: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (active) mutedBg else DapColors.surface,
        border = BorderStroke(
            width = 0.75.dp,
            color = if (active) accentColor.copy(alpha = 0.55f) else DapColors.border,
        ),
        modifier = Modifier
            .widthIn(min = minWidth)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick),
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp),
            contentAlignment = Alignment.Center,
        ) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Icon(
                    imageVector = icon,
                    contentDescription = label,
                    tint = if (active) accentColor else DapColors.textSecondary,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.height(2.dp))
                Text(
                    text = label,
                    color = if (active) accentColor else DapColors.textPrimary,
                    fontSize = 11.sp,
                    lineHeight = 12.sp,
                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                )
            }

            if (showBadgeDot) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(top = 4.dp)
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(badgeColor),
                )
            }
        }
    }
}

@Composable
private fun HeaderRefreshTrigger(
    loading: Boolean,
    onClick: () -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.border),
        modifier = Modifier
            .widthIn(min = 44.dp)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = !loading, onClick = onClick),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 4.dp, vertical = 4.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            if (loading) {
                CircularProgressIndicator(
                    strokeWidth = 1.75.dp,
                    color = DapColors.gold,
                    modifier = Modifier.size(14.dp),
                )
            } else {
                Icon(
                    imageVector = Icons.Rounded.Refresh,
                    contentDescription = "刷新目录与容量",
                    tint = DapColors.textSecondary,
                    modifier = Modifier.size(15.dp),
                )
            }
            Spacer(modifier = Modifier.height(2.dp))
            Text(
                text = "刷新",
                color = if (loading) DapColors.gold else DapColors.textSecondary,
                fontSize = 11.sp,
                lineHeight = 12.sp,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
                softWrap = false,
            )
        }
    }
}

@Composable
private fun ActiveLanSyncStatusChipLeaf(
    viewModel: AppViewModel,
    onOpenWifiSheet: () -> Unit,
) {
    val status by remember(viewModel) {
        viewModel.storageState
            .map { it.lanSync }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.lanSync)

    if (!status.running) return

    val pairingPin = status.pairingPin.trim()
    val rightTelemetry = if (status.speedBytesPerSec > 0L) {
        formatTransferSpeed(status.speedBytesPerSec)
    } else {
        ":${if (status.port > 0) status.port else 28920}"
    }

    // 44dp clickable target housing a sleek 32dp visual status chip
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp)
            .clickable(onClick = onOpenWifiSheet)
            .padding(horizontal = 12.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 32.dp),
            shape = RoundedCornerShape(8.dp),
            color = DapColors.cyanMuted,
            border = BorderStroke(0.75.dp, DapColors.cyan.copy(alpha = 0.45f)),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(DapColors.emerald),
                )
                Text(
                    text = "Wi-Fi 传歌运行中",
                    color = DapColors.cyan,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    softWrap = false,
                )
                if (pairingPin.isNotEmpty()) {
                    Text(
                        text = "PIN $pairingPin",
                        color = DapColors.gold,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        softWrap = false,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
                Spacer(modifier = Modifier.weight(1f))
                Text(
                    text = rightTelemetry,
                    color = if (status.speedBytesPerSec > 0L) DapColors.cyan else DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    softWrap = false,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = "打开 Wi-Fi 传歌详情",
                    tint = DapColors.cyan,
                    modifier = Modifier.size(16.dp),
                )
            }
        }
    }
}

// ============================================================================
// Compact 2-Column Dual-Disk Volume Cards (Zero Redundant Default Banner)
// ============================================================================

@Composable
private fun DualVolumeSwitcherStrip(
    volumes: List<DualStorageVolume>,
    activeBrowsePath: String,
    effectiveDefaultDir: String,
    onSelectVolume: (DualStorageVolume) -> Unit,
    onProbeTfSlot: () -> Unit,
) {
    val hasRemovable = remember(volumes) { volumes.any { isRemovableVolume(it) } }

    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 4.dp),
    ) {
        if (volumes.size <= 2) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (!hasRemovable && volumes.size == 1) {
                    AbsentTfVolumeSlotPill(
                        onClick = onProbeTfSlot,
                        modifier = Modifier.weight(1f),
                    )
                    val internalVol = volumes.first()
                    VolumeSelectorPill(
                        volume = internalVol,
                        isActiveBrowseVolume = isPathUnderVolumeRoot(activeBrowsePath, internalVol.rootPath),
                        isDefaultVolume = internalVol.isDefaultTarget ||
                            isPathUnderVolumeRoot(effectiveDefaultDir, internalVol.rootPath),
                        onClick = { onSelectVolume(internalVol) },
                        modifier = Modifier.weight(1f),
                    )
                } else {
                    for (vol in volumes) {
                        VolumeSelectorPill(
                            volume = vol,
                            isActiveBrowseVolume = isPathUnderVolumeRoot(activeBrowsePath, vol.rootPath),
                            isDefaultVolume = vol.isDefaultTarget ||
                                isPathUnderVolumeRoot(effectiveDefaultDir, vol.rootPath),
                            onClick = { onSelectVolume(vol) },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        } else {
            LazyRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(
                    items = volumes,
                    key = { "vol_pill_${it.id}_${it.rootPath}" },
                    contentType = { "volume_pill" },
                ) { vol ->
                    VolumeSelectorPill(
                        volume = vol,
                        isActiveBrowseVolume = isPathUnderVolumeRoot(activeBrowsePath, vol.rootPath),
                        isDefaultVolume = vol.isDefaultTarget ||
                            isPathUnderVolumeRoot(effectiveDefaultDir, vol.rootPath),
                        onClick = { onSelectVolume(vol) },
                        modifier = Modifier.width(168.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun VolumeSelectorPill(
    volume: DualStorageVolume,
    isActiveBrowseVolume: Boolean,
    isDefaultVolume: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val removable = isRemovableVolume(volume)
    val usedBytes = if (volume.usedBytes > 0L) {
        volume.usedBytes
    } else {
        (volume.totalBytes - volume.freeBytes).coerceAtLeast(0L)
    }
    val usedRatio = if (volume.totalBytes > 0L) {
        (usedBytes.toDouble() / volume.totalBytes.toDouble()).toFloat().coerceIn(0f, 1f)
    } else {
        0f
    }
    val barColor = when {
        usedRatio >= 0.92f -> DapColors.danger
        usedRatio >= 0.82f -> DapColors.amber
        isActiveBrowseVolume -> DapColors.gold
        isDefaultVolume -> DapColors.gold
        else -> DapColors.cyan
    }

    val borderColor = when {
        isActiveBrowseVolume -> DapColors.gold.copy(alpha = 0.78f)
        isDefaultVolume -> DapColors.gold.copy(alpha = 0.36f)
        else -> DapColors.border
    }

    Surface(
        modifier = modifier
            .heightIn(min = 56.dp)
            .clip(RoundedCornerShape(9.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(9.dp),
        color = if (isActiveBrowseVolume) DapColors.elevated else DapColors.surface,
        border = BorderStroke(if (isActiveBrowseVolume) 1.25.dp else 0.85.dp, borderColor),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Icon(
                    imageVector = if (removable) Icons.Rounded.SdCard else Icons.Rounded.PhoneAndroid,
                    contentDescription = null,
                    tint = if (removable) DapColors.gold else DapColors.cyan,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = formatCompactVolumeTitle(volume),
                    color = if (isActiveBrowseVolume) DapColors.gold else DapColors.textPrimary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
                if (isDefaultVolume) {
                    SpecBadgePill(
                        text = "默认",
                        tone = BadgeTone.GOLD,
                        compact = true,
                    )
                } else if (!volume.writable) {
                    SpecBadgePill(
                        text = "只读",
                        tone = BadgeTone.AMBER,
                        compact = true,
                    )
                }
            }

            Text(
                text = "已用 ${formatCompactGb(usedBytes)} / ${formatCompactGb(volume.totalBytes)}",
                color = if (usedRatio >= 0.92f) DapColors.danger else DapColors.textSecondary,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(4.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(DapColors.bg),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .fillMaxWidth(usedRatio.coerceAtLeast(if (usedBytes > 0L) 0.03f else 0f))
                        .clip(RoundedCornerShape(2.dp))
                        .background(barColor),
                )
            }
        }
    }
}

@Composable
private fun AbsentTfVolumeSlotPill(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        modifier = modifier
            .heightIn(min = 56.dp)
            .clip(RoundedCornerShape(9.dp))
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(9.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.borderSubtle),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.SdCard,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = "TF 卡槽",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Text(
                text = "未插卡 · 点按重测",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(4.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(DapColors.bg),
            )
        }
    }
}

// ============================================================================
// Sticky Interactive Breadcrumb + Quick Actions Bar
// ============================================================================

@Composable
private fun BreadcrumbAndQuickActionsBar(
    breadcrumbs: List<FsBreadcrumbSegment>,
    canNavigateUp: Boolean,
    hasPlayableMedia: Boolean,
    inSelectionMode: Boolean,
    selectedCount: Int,
    visibleCount: Int,
    totalCount: Int,
    musicOnlyView: Boolean,
    sortMode: String,
    showQuickFilter: Boolean,
    quickFilterQuery: String,
    onCrumbClick: (String) -> Unit,
    onNavigateUp: () -> Unit,
    onCreateFolder: () -> Unit,
    onPlayCurrentFolder: () -> Unit,
    onToggleMultiSelect: () -> Unit,
    onToggleMusicOnlyView: () -> Unit,
    onCycleSortMode: () -> Unit,
    onToggleQuickFilter: () -> Unit,
    onQuickFilterQueryChange: (String) -> Unit,
    onClearQuickFilter: () -> Unit,
) {
    val crumbListState = rememberLazyListState()

    LaunchedEffect(breadcrumbs.size, breadcrumbs.lastOrNull()?.path) {
        if (breadcrumbs.isNotEmpty()) {
            crumbListState.scrollToItem(breadcrumbs.lastIndex)
        }
    }

    val sortLabel = when (sortMode) {
        "time" -> "时间"
        "size" -> "大小"
        else -> "默认"
    }
    val filterActive = showQuickFilter || quickFilterQuery.isNotEmpty()
    val countLabel = if (visibleCount != totalCount) "$visibleCount/$totalCount" else "$visibleCount 项"

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = DapColors.bg,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 0.75.dp, color = DapColors.borderSubtle)

            // Row 1: Up button + Interactive Breadcrumb Trail + Count + New Folder (all >= 44dp targets)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                QuickActionIconButton(
                    icon = Icons.Rounded.ArrowUpward,
                    contentDescription = "返回上一级目录",
                    enabled = canNavigateUp,
                    highlighted = false,
                    accentColor = DapColors.textPrimary,
                    onClick = onNavigateUp,
                )

                LazyRow(
                    state = crumbListState,
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    itemsIndexed(
                        items = breadcrumbs,
                        key = { idx, seg -> "${idx}_${seg.path}" },
                        contentType = { _, _ -> "breadcrumb_segment" },
                    ) { index, segment ->
                        val isLast = index == breadcrumbs.lastIndex
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Box(
                                modifier = Modifier
                                    .widthIn(min = 44.dp)
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .clickable { onCrumbClick(segment.path) }
                                    .padding(horizontal = 4.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = segment.label,
                                    color = if (isLast) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 12.sp,
                                    fontWeight = if (isLast) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                    softWrap = false,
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

                Text(
                    text = countLabel,
                    color = DapColors.textMuted,
                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    modifier = Modifier.padding(horizontal = 2.dp),
                )

                QuickActionIconButton(
                    icon = Icons.Rounded.CreateNewFolder,
                    contentDescription = "新建目录",
                    enabled = true,
                    highlighted = false,
                    accentColor = DapColors.textPrimary,
                    onClick = onCreateFolder,
                )
            }

            // Row 2: Smart View + Sort Cycle + Quick Filter + Play Folder + Multi-Select (fits 375dp cleanly)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp, end = 10.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                QuickActionPillButton(
                    label = if (musicOnlyView) "音乐目录" else "全部文件",
                    icon = if (musicOnlyView) Icons.Rounded.LibraryMusic else Icons.Rounded.FolderOpen,
                    enabled = true,
                    highlighted = musicOnlyView,
                    accentColor = if (musicOnlyView) DapColors.gold else DapColors.textSecondary,
                    onClick = onToggleMusicOnlyView,
                )

                QuickActionPillButton(
                    label = sortLabel,
                    icon = Icons.Rounded.SwapVert,
                    enabled = true,
                    highlighted = sortMode != "default",
                    accentColor = if (sortMode != "default") DapColors.cyan else DapColors.textSecondary,
                    highlightBg = DapColors.cyanMuted,
                    onClick = onCycleSortMode,
                )

                QuickActionIconButton(
                    icon = if (filterActive) Icons.Rounded.Close else Icons.Rounded.Search,
                    contentDescription = if (filterActive) "关闭筛选" else "筛选当前目录",
                    enabled = true,
                    highlighted = filterActive,
                    accentColor = if (filterActive) DapColors.gold else DapColors.textSecondary,
                    onClick = onToggleQuickFilter,
                )

                Spacer(modifier = Modifier.weight(1f))

                if (hasPlayableMedia && !inSelectionMode) {
                    QuickActionPillButton(
                        label = "播目录",
                        icon = Icons.Rounded.PlayArrow,
                        enabled = true,
                        highlighted = true,
                        accentColor = DapColors.gold,
                        onClick = onPlayCurrentFolder,
                    )
                }

                QuickActionPillButton(
                    label = if (inSelectionMode) {
                        if (selectedCount > 0) "已选($selectedCount)" else "退出"
                    } else {
                        "多选"
                    },
                    icon = Icons.Rounded.DoneAll,
                    enabled = totalCount > 0 || inSelectionMode,
                    highlighted = inSelectionMode,
                    accentColor = if (inSelectionMode) DapColors.gold else DapColors.textSecondary,
                    onClick = onToggleMultiSelect,
                )
            }

            // Optional Row 3: Inline Quick Filter Input (44dp height, instant filter for 500+ folders)
            if (filterActive) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 12.dp, end = 12.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (quickFilterQuery.isNotEmpty()) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 10.dp, end = 2.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Search,
                                contentDescription = null,
                                tint = if (quickFilterQuery.isNotEmpty()) DapColors.gold else DapColors.textMuted,
                                modifier = Modifier.size(16.dp),
                            )
                            Box(
                                modifier = Modifier.weight(1f),
                                contentAlignment = Alignment.CenterStart,
                            ) {
                                if (quickFilterQuery.isEmpty()) {
                                    Text(
                                        text = "筛选当前目录 ($totalCount 项)...",
                                        color = DapColors.textMuted,
                                        fontSize = 12.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                    )
                                }
                                BasicTextField(
                                    value = quickFilterQuery,
                                    onValueChange = onQuickFilterQueryChange,
                                    singleLine = true,
                                    cursorBrush = SolidColor(DapColors.gold),
                                    textStyle = TextStyle(
                                        color = DapColors.textPrimary,
                                        fontSize = 13.sp,
                                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                    ),
                                    modifier = Modifier.fillMaxWidth(),
                                )
                            }
                            IconButton(
                                onClick = onClearQuickFilter,
                                modifier = Modifier.size(44.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = if (quickFilterQuery.isNotEmpty()) "清空筛选" else "收起筛选栏",
                                    tint = DapColors.textSecondary,
                                    modifier = Modifier.size(16.dp),
                                )
                            }
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 0.75.dp, color = DapColors.border)
        }
    }
}

@Composable
private fun QuickActionIconButton(
    icon: ImageVector,
    contentDescription: String,
    enabled: Boolean,
    highlighted: Boolean,
    accentColor: Color,
    highlightBg: Color = DapColors.goldMuted,
    onClick: () -> Unit,
) {
    val bg = when {
        !enabled -> DapColors.surface.copy(alpha = 0.45f)
        highlighted -> highlightBg
        else -> DapColors.surface
    }
    val border = when {
        !enabled -> DapColors.borderSubtle
        highlighted -> accentColor.copy(alpha = 0.50f)
        else -> DapColors.border
    }
    val fg = if (!enabled) DapColors.textMuted else accentColor

    Box(
        modifier = Modifier
            .size(44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(7.dp),
            color = bg,
            border = BorderStroke(0.75.dp, border),
            modifier = Modifier.size(34.dp),
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = icon,
                    contentDescription = contentDescription,
                    tint = fg,
                    modifier = Modifier.size(16.dp),
                )
            }
        }
    }
}

@Composable
private fun QuickActionPillButton(
    label: String,
    icon: ImageVector?,
    enabled: Boolean,
    highlighted: Boolean,
    accentColor: Color,
    highlightBg: Color = DapColors.goldMuted,
    onClick: () -> Unit,
) {
    val bg = when {
        !enabled -> DapColors.surface.copy(alpha = 0.5f)
        highlighted -> highlightBg
        else -> DapColors.surface
    }
    val border = when {
        !enabled -> DapColors.borderSubtle
        highlighted -> accentColor.copy(alpha = 0.50f)
        else -> DapColors.border
    }
    val fg = if (!enabled) DapColors.textMuted else accentColor

    Box(
        modifier = Modifier
            .widthIn(min = 44.dp)
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(7.dp),
            color = bg,
            border = BorderStroke(0.75.dp, border),
            modifier = Modifier.heightIn(min = 34.dp),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                if (icon != null) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = fg,
                        modifier = Modifier.size(13.dp),
                    )
                }
                Text(
                    text = label,
                    color = fg,
                    fontSize = 11.sp,
                    fontWeight = if (highlighted) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

// ============================================================================
// 60 FPS POSIX File / Folder Row + Native Lazy .cue / .iso Virtual Track Rows
// ============================================================================

private fun LazyListScope.emitStorageEntryItems(
    entries: List<FsEntryItem>,
    selectedPaths: Set<String>,
    effectiveDefaultDir: String,
    inSelectionMode: Boolean,
    expandedContainerPath: String?,
    onEntryClick: (FsEntryItem, Boolean) -> Unit,
    onEntryLongClick: (FsEntryItem) -> Unit,
    onToggleSelect: (String) -> Unit,
    onQuickPlayFolder: (String) -> Unit,
    onQuickMasteringTool: (FsEntryItem) -> Unit,
) {
    items(
        items = entries,
        key = { "fs_entry_${it.path}" },
        contentType = { entry ->
            when {
                entry.isDir -> "fs_dir"
                entry.isCue || entry.isSacdIso -> "fs_master_image"
                entry.isAudio -> "fs_audio"
                else -> "fs_other"
            }
        },
    ) { entry ->
        val isSelected = selectedPaths.contains(entry.path)
        val isDefaultDirRow = entry.isDir && pathsEqualNormalized(entry.path, effectiveDefaultDir)
        val isContainer = isCueEntry(entry) || isSacdIsoEntry(entry)
        val isExpanded = isContainer && !inSelectionMode && expandedContainerPath == entry.path

        FsPosixEntryRow(
            entry = entry,
            inSelectionMode = inSelectionMode,
            isSelected = isSelected,
            isDefaultDownloadDir = isDefaultDirRow,
            isExpanded = isExpanded,
            onRowClick = { onEntryClick(entry, isContainer) },
            onRowLongClick = { onEntryLongClick(entry) },
            onToggleSelect = { onToggleSelect(entry.path) },
            onQuickPlayFolder = { onQuickPlayFolder(entry.path) },
            onQuickMasteringTool = { onQuickMasteringTool(entry) },
        )
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FsPosixEntryRow(
    entry: FsEntryItem,
    inSelectionMode: Boolean,
    isSelected: Boolean,
    isDefaultDownloadDir: Boolean,
    isExpanded: Boolean = false,
    onRowClick: () -> Unit,
    onRowLongClick: () -> Unit,
    onToggleSelect: () -> Unit,
    onQuickPlayFolder: () -> Unit,
    onQuickMasteringTool: () -> Unit,
) {
    val isCue = isCueEntry(entry)
    val isIso = isSacdIsoEntry(entry)

    val rowBg = when {
        isSelected -> DapColors.goldMuted
        isExpanded -> DapColors.surface
        else -> Color.Transparent
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(rowBg)
            .combinedClickable(
                onClick = onRowClick,
                onLongClick = onRowLongClick,
            ),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 56.dp)
                .padding(start = if (inSelectionMode) 4.dp else 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // 44dp Checkbox target when in multi-select mode
            if (inSelectionMode) {
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onToggleSelect),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        modifier = Modifier
                            .size(22.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (isSelected) DapColors.gold else DapColors.elevated)
                            .border(
                                width = 1.dp,
                                color = if (isSelected) DapColors.gold else DapColors.border,
                                shape = RoundedCornerShape(6.dp),
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        if (isSelected) {
                            Icon(
                                imageVector = Icons.Rounded.Check,
                                contentDescription = "已选中",
                                tint = DapColors.onGold,
                                modifier = Modifier.size(14.dp),
                            )
                        }
                    }
                }
            }

            // Entry Type Icon Tile
            val (iconVec, iconTint, tileBg) = resolveEntryVisuals(entry, isCue, isIso)
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(tileBg),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = iconVec,
                    contentDescription = null,
                    tint = iconTint,
                    modifier = Modifier.size(18.dp),
                )
            }

            // Name & Metadata Column
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Text(
                    text = entry.name,
                    color = if (isSelected || isExpanded) DapColors.gold else DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = if (entry.isDir) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )

                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (entry.isDir) {
                        Text(
                            text = "${entry.childCount.coerceAtLeast(0)} 项",
                            color = DapColors.textSecondary,
                            style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                        )
                        if (isDefaultDownloadDir) {
                            SpecBadgePill(
                                text = "默认",
                                tone = BadgeTone.GOLD,
                                compact = true,
                            )
                        }
                    } else {
                        val (badgeText, badgeTone) = resolveFileFormatBadge(entry, isCue, isIso)
                        if (isCue || isIso) {
                            SpecBadgePill(
                                text = badgeText,
                                tone = badgeTone,
                                compact = true,
                            )
                            Text(
                                text = formatBytesSize(entry.sizeBytes),
                                color = DapColors.textSecondary,
                                style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                            )
                        } else {
                            Text(
                                text = "$badgeText · ${formatBytesSize(entry.sizeBytes)}",
                                color = DapColors.textSecondary,
                                style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                            )
                        }
                    }

                    if (entry.modifiedAt > 0L) {
                        Text(
                            text = formatModifiedTimestamp(entry.modifiedAt),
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

            // Trailing Quick Action Controls (all >= 44dp touch targets)
            if (!inSelectionMode) {
                when {
                    entry.isDir -> {
                        if (entry.hasPlayableMedia && !isSystemOrNonMusicEntry(entry) && entry.childCount > 0) {
                            IconButton(
                                onClick = onQuickPlayFolder,
                                modifier = Modifier.size(44.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.PlayArrow,
                                    contentDescription = "播放此文件夹",
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(20.dp),
                                )
                            }
                        } else {
                            Box(
                                modifier = Modifier
                                    .width(30.dp)
                                    .height(44.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.ChevronRight,
                                    contentDescription = "进入文件夹",
                                    tint = DapColors.textMuted,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    }

                    isCue -> {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(
                                imageVector = if (isExpanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                                contentDescription = if (isExpanded) "收起音轨" else "展开音轨",
                                tint = DapColors.gold,
                                modifier = Modifier.size(16.dp),
                            )
                            Box(
                                modifier = Modifier
                                    .widthIn(min = 44.dp)
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable(onClick = onQuickMasteringTool)
                                    .padding(horizontal = 2.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = DapColors.goldMuted,
                                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.ContentCut,
                                            contentDescription = null,
                                            tint = DapColors.gold,
                                            modifier = Modifier.size(12.dp),
                                        )
                                        Text(
                                            text = "分轨",
                                            color = DapColors.gold,
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                    }
                                }
                            }
                        }
                    }

                    isIso -> {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(
                                imageVector = if (isExpanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                                contentDescription = if (isExpanded) "收起音轨" else "展开音轨",
                                tint = DapColors.emerald,
                                modifier = Modifier.size(16.dp),
                            )
                            Box(
                                modifier = Modifier
                                    .widthIn(min = 44.dp)
                                    .heightIn(min = 44.dp)
                                    .clip(RoundedCornerShape(7.dp))
                                    .clickable(onClick = onQuickMasteringTool)
                                    .padding(horizontal = 2.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = DapColors.emeraldMuted,
                                    border = BorderStroke(0.75.dp, DapColors.emerald.copy(alpha = 0.45f)),
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 5.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                                    ) {
                                        Icon(
                                            imageVector = Icons.Rounded.Album,
                                            contentDescription = null,
                                            tint = DapColors.emerald,
                                            modifier = Modifier.size(12.dp),
                                        )
                                        Text(
                                            text = "提取DSF",
                                            color = DapColors.emerald,
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            maxLines = 1,
                                            softWrap = false,
                                        )
                                    }
                                }
                            }
                        }
                    }

                    entry.isAudio -> {
                        Icon(
                            imageVector = Icons.Rounded.PlayArrow,
                            contentDescription = "立即播放",
                            tint = DapColors.textMuted,
                            modifier = Modifier
                                .padding(end = 6.dp)
                                .size(18.dp),
                        )
                    }
                }
            }
        }

        if (!isExpanded) {
            HorizontalDivider(
                thickness = 0.5.dp,
                color = DapColors.borderSubtle,
                modifier = Modifier.padding(start = if (inSelectionMode) 90.dp else 56.dp),
            )
        }
    }
}

@Composable
private fun ExpandedContainerHeaderRow(
    isCue: Boolean,
    trackCount: Int,
    onPlayWholeContainer: () -> Unit,
    onOpenMasteringTool: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface)
            .padding(start = 16.dp, end = 12.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            text = buildString {
                append(if (isCue) "CUE 内嵌音轨" else "SACD ISO 立体声轨")
                if (trackCount > 0) append(" ($trackCount)")
            },
            color = if (isCue) DapColors.gold else DapColors.emerald,
            fontSize = 11.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        )
        Spacer(modifier = Modifier.width(6.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Surface(
                shape = RoundedCornerShape(6.dp),
                color = DapColors.goldMuted,
                border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onPlayWholeContainer),
            ) {
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier.padding(horizontal = 10.dp),
                ) {
                    Text(
                        text = "播整张",
                        color = DapColors.gold,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
            }
            Surface(
                shape = RoundedCornerShape(6.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onOpenMasteringTool),
            ) {
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier.padding(horizontal = 10.dp),
                ) {
                    Text(
                        text = if (isCue) "分轨工具" else "提DSF",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
            }
        }
    }
}

@Composable
private fun ExpandedContainerLoadingRow(isCue: Boolean) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 16.dp, end = 12.dp, top = 8.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            CircularProgressIndicator(
                strokeWidth = 1.8.dp,
                color = DapColors.gold,
                modifier = Modifier.size(15.dp),
            )
            Text(
                text = if (isCue) "正在解析 CUE 音轨索引..." else "正在读取 SACD TOC 目录...",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
            )
        }
        HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
    }
}

@Composable
private fun ExpandedContainerErrorRow(
    errorText: String,
    onRetry: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 16.dp, end = 12.dp, top = 4.dp, bottom = 10.dp)
                .clip(RoundedCornerShape(7.dp))
                .background(DapColors.dangerMuted)
                .padding(horizontal = 10.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = errorText,
                color = DapColors.danger,
                fontSize = 11.sp,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            TextButton(
                onClick = onRetry,
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp),
            ) {
                Text("重试", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        }
        HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
    }
}

@Composable
private fun ExpandedContainerEmptyRow() {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        Text(
            text = "未解析到可播放子音轨，可点击「播整张」或打开工具查看详情。",
            color = DapColors.textMuted,
            fontSize = 11.sp,
            modifier = Modifier.padding(start = 16.dp, end = 12.dp, top = 4.dp, bottom = 10.dp),
        )
        HorizontalDivider(thickness = 0.5.dp, color = DapColors.border)
    }
}

@Composable
private fun ExpandedContainerTrackRow(
    index: Int,
    track: LocalTrack,
    isLast: Boolean,
    onPlay: () -> Unit,
) {
    val trackNo = if (track.trackNo > 0) track.trackNo else index + 1
    val durText = formatTrackDurationMmSs(track.durationSecs)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(DapColors.surface),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .clickable(onClick = onPlay)
                .padding(start = 24.dp, end = 16.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = String.format(Locale.US, "%02d", trackNo),
                color = DapColors.gold,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = track.title.ifBlank { "Track $trackNo" },
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                if (track.artist.isNotBlank()) {
                    Text(
                        text = track.artist,
                        color = DapColors.textMuted,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (durText.isNotEmpty()) {
                Text(
                    text = durText,
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
            Icon(
                imageVector = Icons.Rounded.PlayArrow,
                contentDescription = "播放第 $trackNo 首",
                tint = DapColors.gold,
                modifier = Modifier.size(16.dp),
            )
        }
        HorizontalDivider(
            thickness = 0.5.dp,
            color = if (isLast) DapColors.border else DapColors.borderSubtle,
            modifier = if (isLast) Modifier else Modifier.padding(start = 24.dp, end = 16.dp),
        )
    }
}

// ============================================================================
// Docked Multi-Select Bar, Sticky Gold Clipboard Banner & Isolated Transfer Leaf
// ============================================================================

@Composable
private fun FsLiveTransferProgressDockLeaf(
    viewModel: AppViewModel,
) {
    val progress by remember(viewModel) {
        viewModel.storageState
            .map { it.transferProgress }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.transferProgress)

    if (progress.running) {
        FsLiveTransferProgressDock(
            progress = progress,
            onCancel = { viewModel.cancelFsTransfer() },
        )
    }
}

@Composable
private fun FsLiveTransferProgressDock(
    progress: FsTransferProgress,
    onCancel: () -> Unit,
) {
    val fraction = (progress.progress / 100.0).coerceIn(0.0, 1.0).toFloat()
    val opLabel = when {
        progress.operation.equals("move", ignoreCase = true) ||
            progress.operation.contains("移") -> "跨盘极速移动中"
        progress.operation.equals("delete", ignoreCase = true) ||
            progress.operation.contains("删") -> "批量删除中"
        else -> "跨盘极速复制中"
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = DapColors.elevated,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 1.dp, color = DapColors.cyan.copy(alpha = 0.50f))
            Column(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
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
                    ) {
                        Text(
                            text = opLabel,
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        if (progress.filesTotal > 0) {
                            SpecBadgePill(
                                text = "${progress.filesDone}/${progress.filesTotal}",
                                tone = BadgeTone.CYAN,
                                compact = true,
                            )
                        }
                    }

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = formatTransferSpeed(progress.speedBytesPerSec),
                            color = DapColors.cyan,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Bold,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )

                        Box(
                            modifier = Modifier
                                .widthIn(min = 44.dp)
                                .heightIn(min = 44.dp)
                                .clip(RoundedCornerShape(7.dp))
                                .clickable(onClick = onCancel),
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = DapColors.dangerMuted,
                                border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.50f)),
                            ) {
                                Text(
                                    text = "取消",
                                    color = DapColors.danger,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                )
                            }
                        }
                    }
                }

                LinearProgressIndicator(
                    progress = { fraction },
                    color = DapColors.cyan,
                    trackColor = DapColors.bg,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(4.dp)
                        .clip(RoundedCornerShape(2.dp)),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = progress.currentFile
                            .ifBlank { progress.message }
                            .ifBlank { "正在高速读写..." },
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text(
                        text = "${formatBytesSize(progress.bytesDone)} / ${formatBytesSize(progress.bytesTotal)}",
                        color = DapColors.textSecondary,
                        style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                    )
                }
            }
        }
    }
}

@Composable
private fun FsClipboardStickyGoldBannerLeaf(
    viewModel: AppViewModel,
    itemCount: Int,
    isMove: Boolean,
    targetBrowsePath: String,
    onPasteHere: () -> Unit,
    onCancelClipboard: () -> Unit,
) {
    val transferRunning by remember(viewModel) {
        viewModel.storageState
            .map { it.transferProgress.running }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.transferProgress.running)

    FsClipboardStickyGoldBanner(
        itemCount = itemCount,
        isMove = isMove,
        targetBrowsePath = targetBrowsePath,
        transferRunning = transferRunning,
        onPasteHere = onPasteHere,
        onCancelClipboard = onCancelClipboard,
    )
}

@Composable
private fun FsClipboardStickyGoldBanner(
    itemCount: Int,
    isMove: Boolean,
    targetBrowsePath: String,
    transferRunning: Boolean,
    onPasteHere: () -> Unit,
    onCancelClipboard: () -> Unit,
) {
    val actionWord = if (isMove) "移动" else "复制"

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = DapColors.surface,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 1.dp, color = DapColors.gold.copy(alpha = 0.65f))
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(DapColors.goldMuted)
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.ContentPaste,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(16.dp),
                )

                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "已暂存 $itemCount 项待$actionWord",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                    if (targetBrowsePath.isNotBlank()) {
                        Text(
                            text = "目标: $targetBrowsePath",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                Button(
                    onClick = onPasteHere,
                    enabled = !transferRunning && targetBrowsePath.isNotBlank(),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.onGold,
                    ),
                    shape = RoundedCornerShape(7.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                    modifier = Modifier
                        .widthIn(min = 56.dp)
                        .heightIn(min = 44.dp),
                ) {
                    Text(
                        text = "粘贴到此",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }

                Surface(
                    shape = RoundedCornerShape(7.dp),
                    color = DapColors.surface,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    modifier = Modifier
                        .widthIn(min = 48.dp)
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(enabled = !transferRunning, onClick = onCancelClipboard),
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "取消",
                            color = DapColors.textSecondary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun FsMultiSelectActionDock(
    selectedCount: Int,
    visibleCount: Int,
    allVisibleSelected: Boolean,
    canRename: Boolean,
    onToggleSelectAll: () -> Unit,
    onClearSelection: () -> Unit,
    onCopy: () -> Unit,
    onCutMove: () -> Unit,
    onRename: () -> Unit,
    onDelete: () -> Unit,
) {
    val isAllSelected = allVisibleSelected
    val selectionCountText = if (visibleCount > 0 && selectedCount <= visibleCount) {
        "已选 $selectedCount / $visibleCount 项"
    } else {
        "已选 $selectedCount 项"
    }

    Surface(
        modifier = Modifier.fillMaxWidth(),
        color = DapColors.surface,
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            HorizontalDivider(thickness = 1.dp, color = DapColors.gold.copy(alpha = 0.45f))

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 12.dp, end = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = selectionCountText,
                    color = DapColors.gold,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    fontFamily = FontFamily.Monospace,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )

                TextButton(
                    onClick = onClearSelection,
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text(
                        text = "取消选择",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                    )
                }
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp, end = 10.dp, bottom = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                DockActionCell(
                    label = if (isAllSelected) "取消全选" else "全选",
                    icon = if (isAllSelected) Icons.Rounded.Close else Icons.Rounded.DoneAll,
                    tint = if (isAllSelected) DapColors.gold else DapColors.textPrimary,
                    onClick = onToggleSelectAll,
                    modifier = Modifier.weight(if (isAllSelected) 1.15f else 1f),
                )
                DockActionCell(
                    label = "复制",
                    icon = Icons.Rounded.ContentCopy,
                    tint = DapColors.gold,
                    onClick = onCopy,
                    modifier = Modifier.weight(1f),
                )
                DockActionCell(
                    label = "剪切移动",
                    icon = Icons.Rounded.ContentCut,
                    tint = DapColors.cyan,
                    onClick = onCutMove,
                    modifier = Modifier.weight(1.15f),
                )
                if (canRename) {
                    DockActionCell(
                        label = "重命名",
                        icon = Icons.Rounded.Edit,
                        tint = DapColors.textPrimary,
                        onClick = onRename,
                        modifier = Modifier.weight(1f),
                    )
                }
                DockActionCell(
                    label = "彻底删除",
                    icon = Icons.Rounded.DeleteOutline,
                    tint = DapColors.danger,
                    isDanger = true,
                    onClick = onDelete,
                    modifier = Modifier.weight(1.15f),
                )
            }
        }
    }
}

@Composable
private fun DockActionCell(
    label: String,
    icon: ImageVector,
    tint: Color,
    isDanger: Boolean = false,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (isDanger) DapColors.dangerMuted else DapColors.elevated,
        border = BorderStroke(
            0.75.dp,
            if (isDanger) DapColors.danger.copy(alpha = 0.45f) else DapColors.border,
        ),
        modifier = modifier
            .heightIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick),
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
            modifier = Modifier.padding(horizontal = 2.dp, vertical = 4.dp),
        ) {
            Icon(
                imageVector = icon,
                contentDescription = label,
                tint = tint,
                modifier = Modifier.size(16.dp),
            )
            Spacer(modifier = Modifier.height(2.dp))
            Text(
                text = label,
                color = tint,
                fontSize = 11.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

// ============================================================================
// Permission Banner & Dark-Graphite ModalBottomSheets (Wi-Fi / Junk / Roots)
// ============================================================================

@Composable
private fun AllFilesAccessPromptCard(
    onGrantClick: () -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.amberMuted,
        border = BorderStroke(1.dp, DapColors.amber.copy(alpha = 0.45f)),
    ) {
        Column(
            modifier = Modifier.padding(11.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Warning,
                    contentDescription = null,
                    tint = DapColors.amber,
                    modifier = Modifier.size(17.dp),
                )
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "需要「所有文件访问权限」(MANAGE_EXTERNAL_STORAGE)",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "授权后可高速直访 1TB TF 卡、跨盘极速复制移动与清理隐藏冗余文件。",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        lineHeight = 15.sp,
                    )
                }
            }

            Button(
                onClick = onGrantClick,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.amber,
                    contentColor = DapColors.onGold,
                ),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Security,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text(
                    text = "立即授予全盘直访权限",
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun WifiLanSyncModalSheet(
    viewModel: AppViewModel,
    fallbackTargetDir: String,
    onCopyText: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val status by remember(viewModel) {
        viewModel.storageState
            .map { it.lanSync }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.lanSync)

    val port = if (status.port > 0) status.port else 28920
    val detectedLanUrl = remember(status.displayUrl, port) {
        status.displayUrl.ifBlank {
            val ip = resolveDeviceLanIpv4()
            "http://$ip:$port"
        }
    }
    val webUrl = if (detectedLanUrl.endsWith("/")) detectedLanUrl else "$detectedLanUrl/"
    val pairingPin = status.pairingPin.trim()
    val pinDisplay = if (pairingPin.isNotEmpty()) pairingPin else "----"
    val copyPayload = if (pairingPin.isNotEmpty()) "$webUrl  PIN: $pairingPin" else webUrl
    val resolvedTargetDir = status.targetDir.ifBlank { fallbackTargetDir }
    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(320.dp, 740.dp)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = DapColors.surface,
        contentColor = DapColors.textPrimary,
        scrimColor = DapColors.scrim,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 4.dp)
                    .background(DapColors.border, RoundedCornerShape(2.dp)),
            )
        },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = maxSheetHeight)
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .padding(bottom = 20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            // Sheet Header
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
                        imageVector = Icons.Rounded.Wifi,
                        contentDescription = null,
                        tint = if (status.running) DapColors.cyan else DapColors.gold,
                        modifier = Modifier.size(19.dp),
                    )
                    Text(
                        text = "Wi-Fi 局域网传歌",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                    SpecBadgePill(
                        text = if (status.running) "运行中" else "已停止",
                        tone = if (status.running) BadgeTone.EMERALD else BadgeTone.NEUTRAL,
                        compact = true,
                    )
                }

                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier.size(44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = "关闭 Wi-Fi 传歌面板",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(19.dp),
                    )
                }
            }

            // Full-width Start / Stop CTA Button (>= 44dp, zero truncation)
            if (status.running) {
                OutlinedButton(
                    onClick = { viewModel.stopLanSync() },
                    colors = ButtonDefaults.outlinedButtonColors(
                        containerColor = DapColors.dangerMuted,
                        contentColor = DapColors.danger,
                    ),
                    border = BorderStroke(1.dp, DapColors.danger.copy(alpha = 0.60f)),
                    shape = RoundedCornerShape(10.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 46.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Stop,
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "停止 Wi-Fi 传歌",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            } else {
                Button(
                    onClick = { viewModel.startLanSync(port = port) },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.onGold,
                    ),
                    shape = RoundedCornerShape(10.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 46.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Wifi,
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "开启 Wi-Fi 传歌",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Bold,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }

            // Full 343dp+ Connection Info Card: URL, Full 4-Digit PIN, Target Path, Usage Hint (ZERO truncation)
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = DapColors.bg,
                border = BorderStroke(
                    width = 0.85.dp,
                    color = if (status.running) DapColors.cyan.copy(alpha = 0.45f) else DapColors.border,
                ),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    // Line 1: Full URL (no single-line ellipsis truncation)
                    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(7.dp)
                                    .clip(CircleShape)
                                    .background(if (status.running) DapColors.emerald else DapColors.textMuted),
                            )
                            Text(
                                text = "局域网访问地址",
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                            )
                        }
                        Text(
                            text = webUrl,
                            color = if (status.running) DapColors.cyan else DapColors.textPrimary,
                            fontSize = 15.sp,
                            lineHeight = 20.sp,
                            fontWeight = FontWeight.SemiBold,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }

                    // Line 2: Prominent 4-digit PIN + 44dp Copy Button
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Surface(
                            shape = RoundedCornerShape(8.dp),
                            color = DapColors.goldMuted,
                            border = BorderStroke(0.85.dp, DapColors.gold.copy(alpha = 0.55f)),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                        ) {
                            Box(
                                contentAlignment = Alignment.CenterStart,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                            ) {
                                Text(
                                    text = "PIN: $pinDisplay",
                                    color = DapColors.gold,
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Bold,
                                    fontFamily = FontFamily.Monospace,
                                    maxLines = 1,
                                    softWrap = false,
                                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                                )
                            }
                        }

                        OutlinedButton(
                            onClick = { onCopyText(copyPayload) },
                            border = BorderStroke(0.85.dp, DapColors.gold.copy(alpha = 0.50f)),
                            shape = RoundedCornerShape(8.dp),
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                            modifier = Modifier
                                .widthIn(min = 44.dp)
                                .heightIn(min = 44.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.ContentCopy,
                                contentDescription = "复制传歌地址与配对码",
                                tint = DapColors.gold,
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(modifier = Modifier.width(5.dp))
                            Text(
                                text = "复制",
                                color = DapColors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                softWrap = false,
                            )
                        }
                    }

                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                    // Line 3: Full Target Directory Path (wraps cleanly, zero ellipsis truncation)
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = "写入目标目录",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                        )
                        Text(
                            text = resolvedTargetDir,
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            lineHeight = 16.sp,
                            fontFamily = FontFamily.Monospace,
                        )
                    }

                    // Line 4: Clean 1-Line Usage Guidance
                    Text(
                        text = "在电脑浏览器打开上方地址，即可拖拽文件夹传歌",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        lineHeight = 16.sp,
                    )
                }
            }

            // 3-Column Tabular Transfer Telemetry
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                SyncMetricCell(
                    label = "已接收",
                    value = if (status.receivedFiles > 0) {
                        "${status.receivedAlbums}专/${status.receivedFiles}首"
                    } else {
                        "${status.receivedAlbums} 张"
                    },
                    accent = if (status.receivedAlbums > 0 || status.receivedFiles > 0) {
                        DapColors.emerald
                    } else {
                        DapColors.textPrimary
                    },
                    modifier = Modifier.weight(1f),
                )
                SyncMetricCell(
                    label = "实时速率",
                    value = formatTransferSpeed(status.speedBytesPerSec),
                    accent = if (status.speedBytesPerSec > 0L) DapColors.cyan else DapColors.textPrimary,
                    modifier = Modifier.weight(1f),
                )
                SyncMetricCell(
                    label = "累计体积",
                    value = formatBytesSize(status.receivedBytes),
                    accent = DapColors.textPrimary,
                    modifier = Modifier.weight(1f),
                )
            }

            // Active Client IP / Uploading Filename Telemetry
            val clientIp = status.lastClientIp?.trim().orEmpty()
            val uploadingFile = status.currentFile?.trim().orEmpty()
            val statusMsg = status.message.trim()

            if (clientIp.isNotEmpty() || uploadingFile.isNotEmpty() || statusMsg.isNotEmpty()) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(9.dp))
                        .background(DapColors.elevated)
                        .padding(horizontal = 11.dp, vertical = 9.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    if (clientIp.isNotEmpty()) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            SpecBadgePill(
                                text = "客户端 $clientIp",
                                tone = BadgeTone.EMERALD,
                                compact = true,
                            )
                            if (uploadingFile.isEmpty() && statusMsg.isNotEmpty()) {
                                Text(
                                    text = statusMsg,
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    lineHeight = 15.sp,
                                )
                            }
                        }
                    }

                    if (uploadingFile.isNotEmpty()) {
                        Row(
                            verticalAlignment = Alignment.Top,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Sync,
                                contentDescription = null,
                                tint = DapColors.cyan,
                                modifier = Modifier
                                    .padding(top = 2.dp)
                                    .size(14.dp),
                            )
                            Text(
                                text = "正在上传: $uploadingFile",
                                color = DapColors.cyan,
                                fontSize = 12.sp,
                                lineHeight = 16.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    } else if (clientIp.isEmpty() && statusMsg.isNotEmpty()) {
                        Text(
                            text = statusMsg,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                        )
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun JunkCleanerModalSheet(
    viewModel: AppViewModel,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    val summary by remember(viewModel) {
        viewModel.storageState
            .map { state ->
                JunkSheetSummarySlice(
                    junkCount = state.snapshot.hiddenJunkCount,
                    junkBytes = state.snapshot.hiddenJunkBytes,
                    scanLoading = state.junkScanLoading,
                    lastResult = state.lastJunkResult,
                )
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = JunkSheetSummarySlice(
            junkCount = viewModel.storageState.value.snapshot.hiddenJunkCount,
            junkBytes = viewModel.storageState.value.snapshot.hiddenJunkBytes,
            scanLoading = viewModel.storageState.value.junkScanLoading,
            lastResult = viewModel.storageState.value.lastJunkResult,
        ),
    )

    val junkRunning by remember(viewModel) {
        viewModel.storageState
            .map { it.junkProgress.running }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.junkProgress.running)
    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(320.dp, 740.dp)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = DapColors.surface,
        contentColor = DapColors.textPrimary,
        scrimColor = DapColors.scrim,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 4.dp)
                    .background(DapColors.border, RoundedCornerShape(2.dp)),
            )
        },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = maxSheetHeight)
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .padding(bottom = 20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            // Sheet Header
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
                        imageVector = Icons.Rounded.CleaningServices,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(19.dp),
                    )
                    Text(
                        text = "清理推广与隐藏文件",
                        color = DapColors.textPrimary,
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
                        contentDescription = "关闭整理面板",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(19.dp),
                    )
                }
            }

            Text(
                text = "扫描并清理双盘中的推广文件以及 macOS ._*、.DS_Store、Thumbs.db 隐藏冗余项，不改动音频文件。",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
                lineHeight = 16.sp,
            )

            // Summary Telemetry Card
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(DapColors.elevated)
                    .padding(horizontal = 14.dp, vertical = 11.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text("已发现冗余文件", color = DapColors.textMuted, fontSize = 11.sp)
                    Text(
                        text = "${summary.junkCount} 个",
                        color = if (summary.junkCount > 0) DapColors.amber else DapColors.emerald,
                        style = DapTypography.tabularMetric.copy(fontSize = 15.sp),
                    )
                }
                Column(
                    horizontalAlignment = Alignment.End,
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text("可释放空间", color = DapColors.textMuted, fontSize = 11.sp)
                    Text(
                        text = formatJunkMegabytes(summary.junkBytes),
                        color = DapColors.textPrimary,
                        style = DapTypography.tabularMetric.copy(fontSize = 15.sp),
                    )
                }
            }

            if (summary.scanLoading) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    CircularProgressIndicator(
                        strokeWidth = 2.dp,
                        color = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = "正在扫描双盘推广与隐藏冗余文件 (._* / .DS_Store / Thumbs.db)...",
                        color = DapColors.gold,
                        fontSize = 12.sp,
                        lineHeight = 16.sp,
                    )
                }
            }

            if (junkRunning) {
                // Dedicated leaf composable: high-frequency cleanup progress ticks ONLY recompose this section!
                JunkCleanupProgressLeaf(
                    viewModel = viewModel,
                    onCancelClick = { viewModel.cancelJunkCleanup() },
                )
            } else {
                val lastRes = summary.lastResult
                if (lastRes != null && (lastRes.deletedCount > 0 || lastRes.message.isNotBlank())) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .background(DapColors.bg)
                            .padding(horizontal = 10.dp, vertical = 8.dp),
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
                            text = "上次清理：删除 ${lastRes.deletedCount} 个，释放 ${formatBytesSize(lastRes.freedBytes)}",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    OutlinedButton(
                        onClick = { viewModel.scanStorageJunk() },
                        enabled = !summary.scanLoading,
                        border = BorderStroke(1.dp, DapColors.border),
                        shape = RoundedCornerShape(9.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 46.dp),
                    ) {
                        Text(
                            text = if (summary.scanLoading) "扫描中..." else "扫描文件",
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }

                    Button(
                        onClick = { viewModel.cleanJunkFiles() },
                        enabled = !summary.scanLoading,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.onGold,
                        ),
                        shape = RoundedCornerShape(9.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 46.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.CleaningServices,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(modifier = Modifier.width(5.dp))
                        Text(
                            text = if (summary.junkCount > 0) "一键清理 (${summary.junkCount})" else "一键清理",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Bold,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun JunkCleanupProgressLeaf(
    viewModel: AppViewModel,
    onCancelClick: () -> Unit,
) {
    val progress by remember(viewModel) {
        viewModel.storageState
            .map { it.junkProgress }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.storageState.value.junkProgress)

    if (!progress.running) return

    val fraction = (progress.progress.toFloat() / 100f).coerceIn(0f, 1f)
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        LinearProgressIndicator(
            progress = { fraction },
            color = DapColors.gold,
            trackColor = DapColors.bg,
            modifier = Modifier
                .fillMaxWidth()
                .height(5.dp)
                .clip(RoundedCornerShape(3.dp)),
        )
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = progress.message.ifBlank { "正在清理冗余文件..." },
                color = DapColors.textSecondary,
                fontSize = 12.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Spacer(modifier = Modifier.width(8.dp))
            Text(
                text = if (progress.total > 0) {
                    "${progress.done}/${progress.total}"
                } else {
                    "已删 ${progress.deleted}"
                },
                color = DapColors.gold,
                style = DapTypography.tabularClock,
            )
        }
        OutlinedButton(
            onClick = onCancelClick,
            border = BorderStroke(1.dp, DapColors.danger.copy(alpha = 0.55f)),
            shape = RoundedCornerShape(9.dp),
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 46.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.Stop,
                contentDescription = null,
                tint = DapColors.danger,
                modifier = Modifier.size(16.dp),
            )
            Spacer(modifier = Modifier.width(6.dp))
            Text(
                text = "取消清理",
                color = DapColors.danger,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun LibraryRootsModalSheet(
    activeBrowsePath: String,
    defaultMusicDir: String,
    extraDirs: List<String>,
    onBrowseDir: (String) -> Unit,
    onPickSafFolder: () -> Unit,
    onManualAdd: () -> Unit,
    onSetAsDefault: (String) -> Unit,
    onToggleExtraDir: (String, Boolean) -> Unit,
    onRemoveDir: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val isCurrentDefault = activeBrowsePath.isNotBlank() &&
        pathsEqualNormalized(activeBrowsePath, defaultMusicDir)
    val isCurrentExtra = activeBrowsePath.isNotBlank() &&
        extraDirs.any { pathsEqualNormalized(it, activeBrowsePath) }
    val maxSheetHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(320.dp, 740.dp)

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = DapColors.surface,
        contentColor = DapColors.textPrimary,
        scrimColor = DapColors.scrim,
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 10.dp, bottom = 6.dp)
                    .size(width = 36.dp, height = 4.dp)
                    .background(DapColors.border, RoundedCornerShape(2.dp)),
            )
        },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = maxSheetHeight)
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .padding(bottom = 20.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // Sheet Header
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
                        imageVector = Icons.Rounded.FolderOpen,
                        contentDescription = null,
                        tint = DapColors.emerald,
                        modifier = Modifier.size(19.dp),
                    )
                    Text(
                        text = "目录绑定与默认落盘",
                        color = DapColors.textPrimary,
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
                        contentDescription = "关闭目录绑定面板",
                        tint = DapColors.textSecondary,
                        modifier = Modifier.size(19.dp),
                    )
                }
            }

            // Current Browsed Directory Quick Bind Box
            if (activeBrowsePath.isNotBlank()) {
                Surface(
                    shape = RoundedCornerShape(9.dp),
                    color = DapColors.bg,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(
                        modifier = Modifier.padding(11.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = "当前浏览目录",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                        )
                        Text(
                            text = activeBrowsePath,
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            lineHeight = 16.sp,
                            fontFamily = FontFamily.Monospace,
                        )
                        if (isCurrentDefault) {
                            SpecBadgePill(
                                text = "当前已是默认下载目录",
                                tone = BadgeTone.GOLD,
                            )
                        } else {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                OutlinedButton(
                                    onClick = { onSetAsDefault(activeBrowsePath) },
                                    colors = ButtonDefaults.outlinedButtonColors(
                                        containerColor = DapColors.goldMuted,
                                        contentColor = DapColors.gold,
                                    ),
                                    border = BorderStroke(0.85.dp, DapColors.gold.copy(alpha = 0.50f)),
                                    shape = RoundedCornerShape(8.dp),
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                                    modifier = Modifier
                                        .weight(1f)
                                        .heightIn(min = 44.dp),
                                ) {
                                    Text(
                                        text = "设为默认下载",
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                    )
                                }

                                OutlinedButton(
                                    onClick = { onToggleExtraDir(activeBrowsePath, isCurrentExtra) },
                                    border = BorderStroke(
                                        0.85.dp,
                                        if (isCurrentExtra) DapColors.emerald.copy(alpha = 0.50f) else DapColors.border,
                                    ),
                                    shape = RoundedCornerShape(8.dp),
                                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                                    modifier = Modifier
                                        .weight(1f)
                                        .heightIn(min = 44.dp),
                                ) {
                                    Text(
                                        text = if (isCurrentExtra) "移出曲库源" else "+加入曲库源",
                                        color = if (isCurrentExtra) DapColors.emerald else DapColors.textPrimary,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Medium,
                                        maxLines = 1,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            // Default Download & Primary Library Directory (tap to browse)
            Surface(
                shape = RoundedCornerShape(9.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.85.dp, DapColors.gold.copy(alpha = 0.42f)),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .clip(RoundedCornerShape(9.dp))
                    .clickable { onBrowseDir(defaultMusicDir) },
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Folder,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(17.dp),
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = "默认下载与主曲库目录（点击浏览）",
                            color = DapColors.gold,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = defaultMusicDir,
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            lineHeight = 16.sp,
                            fontFamily = FontFamily.Monospace,
                        )
                    }
                    Icon(
                        imageVector = Icons.Rounded.ChevronRight,
                        contentDescription = null,
                        tint = DapColors.textMuted,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }

            // Extra Library Directories
            if (extraDirs.isNotEmpty()) {
                Text(
                    text = "附加曲库扫描目录 (${extraDirs.size})",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            for (dir in extraDirs) {
                Surface(
                    shape = RoundedCornerShape(9.dp),
                    color = DapColors.bg,
                    border = BorderStroke(0.75.dp, DapColors.borderSubtle),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 50.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .clickable { onBrowseDir(dir) },
                ) {
                    Row(
                        modifier = Modifier.padding(start = 11.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = dir,
                            color = DapColors.textSecondary,
                            fontSize = 12.sp,
                            lineHeight = 16.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = { onSetAsDefault(dir) },
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                            modifier = Modifier
                                .widthIn(min = 44.dp)
                                .heightIn(min = 44.dp),
                        ) {
                            Text("设默认", color = DapColors.gold, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                        }
                        IconButton(
                            onClick = { onRemoveDir(dir) },
                            modifier = Modifier.size(44.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.DeleteOutline,
                                contentDescription = "移除目录",
                                tint = DapColors.danger,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedButton(
                    onClick = onPickSafFolder,
                    border = BorderStroke(0.85.dp, DapColors.border),
                    shape = RoundedCornerShape(9.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 46.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Add,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(5.dp))
                    Text("系统选目录", color = DapColors.textPrimary, fontSize = 12.sp)
                }

                OutlinedButton(
                    onClick = onManualAdd,
                    border = BorderStroke(0.85.dp, DapColors.border),
                    shape = RoundedCornerShape(9.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 46.dp),
                ) {
                    Text("手动输入路径", color = DapColors.textSecondary, fontSize = 12.sp)
                }
            }
        }
    }
}

@Composable
private fun SyncMetricCell(
    label: String,
    value: String,
    accent: Color,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .clip(RoundedCornerShape(7.dp))
            .background(DapColors.elevated)
            .padding(horizontal = 8.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Text(
            text = label,
            color = DapColors.textMuted,
            fontSize = 11.sp,
            maxLines = 1,
        )
        Text(
            text = value,
            color = accent,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            fontFamily = FontFamily.Monospace,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        )
    }
}

// ============================================================================
// Status States & Action Dialogs
// ============================================================================

@Composable
private fun FsErrorBanner(
    errorText: String,
    onRetry: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 6.dp),
        shape = RoundedCornerShape(8.dp),
        color = DapColors.dangerMuted,
        border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.45f)),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.ErrorOutline,
                contentDescription = null,
                tint = DapColors.danger,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = errorText,
                color = DapColors.textPrimary,
                fontSize = 11.sp,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            TextButton(
                onClick = onRetry,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                modifier = Modifier
                    .widthIn(min = 44.dp)
                    .heightIn(min = 44.dp),
            ) {
                Text("重试", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

@Composable
private fun FsLoadingPlaceholder() {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 48.dp),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            CircularProgressIndicator(
                strokeWidth = 2.dp,
                color = DapColors.gold,
                modifier = Modifier.size(18.dp),
            )
            Text(
                text = "正在读取存储目录...",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
            )
        }
    }
}

@Composable
private fun HiddenSystemEntriesFooterChip(
    hiddenCount: Int,
    onShowAll: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(8.dp),
            color = DapColors.surface,
            border = BorderStroke(0.75.dp, DapColors.borderSubtle),
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .clip(RoundedCornerShape(8.dp))
                .clickable(onClick = onShowAll),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = "已隐藏 $hiddenCount 个系统/空目录 · 点击查看全部",
                    color = DapColors.textMuted,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        }
    }
}

@Composable
private fun FsFilteredEmptyState(
    quickFilterQuery: String,
    hiddenSystemCount: Int,
    onClearFilter: () -> Unit,
    onShowAllFiles: () -> Unit,
) {
    val hasQuery = quickFilterQuery.isNotBlank()
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 24.dp, vertical = 40.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            imageVector = if (hasQuery) Icons.Rounded.Search else Icons.Rounded.LibraryMusic,
            contentDescription = null,
            tint = DapColors.textMuted,
            modifier = Modifier.size(28.dp),
        )
        Text(
            text = if (hasQuery) {
                "当前目录无匹配「${quickFilterQuery.trim()}」的项目"
            } else {
                "当前目录暂无可见音乐文件夹或音频文件"
            },
            color = DapColors.textSecondary,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
        )
        if (hasQuery && hiddenSystemCount > 0) {
            Text(
                text = "另有 $hiddenSystemCount 个系统/空目录已隐藏",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
        Row(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (hasQuery) {
                OutlinedButton(
                    onClick = onClearFilter,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.50f)),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text("清空筛选", color = DapColors.gold, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            if (hiddenSystemCount > 0) {
                OutlinedButton(
                    onClick = onShowAllFiles,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text(
                        text = if (hasQuery) "查看全部文件" else "已隐藏 $hiddenSystemCount 个系统/空目录 · 点击查看全部",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                    )
                }
            }
        }
    }
}

@Composable
private fun FsEmptyDirectoryState(
    hasPermission: Boolean,
    activePath: String,
    onCreateFolder: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 24.dp, vertical = 44.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(
            imageVector = Icons.Rounded.FolderOpen,
            contentDescription = null,
            tint = DapColors.textMuted,
            modifier = Modifier.size(30.dp),
        )
        Text(
            text = if (!hasPermission) "尚未授予全盘访问权限，无法列出目录内容" else "当前目录为空",
            color = DapColors.textSecondary,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
        )
        if (activePath.isNotBlank()) {
            Text(
                text = activePath,
                color = DapColors.textMuted,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (hasPermission && activePath.isNotBlank()) {
            Spacer(modifier = Modifier.height(2.dp))
            OutlinedButton(
                onClick = onCreateFolder,
                border = BorderStroke(0.75.dp, DapColors.border),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.CreateNewFolder,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Text("新建子目录", color = DapColors.textPrimary, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun MasteringEntryActionDialog(
    entry: FsEntryItem,
    isCue: Boolean,
    isSacdIso: Boolean,
    onDismiss: () -> Unit,
    onPlayNow: () -> Unit,
    onLaunchMasteringTool: () -> Unit,
    onSelectEntry: () -> Unit,
) {
    val toolLabel = when {
        isCue -> "CUE 分轨"
        isSacdIso -> "SACD 提取 DSF"
        else -> "分轨与镜像提取"
    }
    val toolDesc = when {
        isCue -> "按 CUE 索引无损分轨，不修改源镜像文件"
        isSacdIso -> "从 SACD 镜像无损提取立体声 .dsf 音轨"
        else -> ""
    }
    val maxDialogBodyHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.52f).coerceIn(160.dp, 420.dp)

    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.imePadding(),
        containerColor = DapColors.surface,
        titleContentColor = DapColors.textPrimary,
        textContentColor = DapColors.textSecondary,
        title = {
            Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = entry.name,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${formatBytesSize(entry.sizeBytes)} · ${entry.path}",
                    fontSize = 11.sp,
                    color = DapColors.textMuted,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = maxDialogBodyHeight)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(
                    onClick = onPlayNow,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.onGold,
                    ),
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.PlayArrow,
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text("立即播放", fontSize = 13.sp, fontWeight = FontWeight.Bold)
                }

                if (isCue || isSacdIso) {
                    OutlinedButton(
                        onClick = onLaunchMasteringTool,
                        border = BorderStroke(1.dp, DapColors.gold.copy(alpha = 0.55f)),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = if (isCue) Icons.Rounded.ContentCut else Icons.Rounded.Album,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = toolLabel,
                            color = DapColors.gold,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                    if (toolDesc.isNotEmpty()) {
                        Text(
                            text = toolDesc,
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton(
                onClick = onSelectEntry,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("选中此文件", color = DapColors.cyan, fontSize = 12.sp)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("关闭", color = DapColors.textSecondary, fontSize = 12.sp)
            }
        },
    )
}

@Composable
private fun CreateFolderDialog(
    parentPath: String,
    folderName: String,
    onFolderNameChange: (String) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    val maxDialogBodyHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.45f).coerceIn(140.dp, 360.dp)
    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.imePadding(),
        containerColor = DapColors.surface,
        titleContentColor = DapColors.textPrimary,
        textContentColor = DapColors.textSecondary,
        title = {
            Text("新建目录", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = maxDialogBodyHeight)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "位置: $parentPath",
                    fontSize = 11.sp,
                    color = DapColors.textMuted,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                OutlinedTextField(
                    value = folderName,
                    onValueChange = onFolderNameChange,
                    singleLine = true,
                    placeholder = {
                        Text("例如: CD分轨 / 爵士母带", color = DapColors.textMuted, fontSize = 12.sp)
                    },
                    textStyle = TextStyle(color = DapColors.textPrimary, fontSize = 13.sp),
                    colors = dapTextFieldColors(),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        },
        confirmButton = {
            Button(
                onClick = onConfirm,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.onGold,
                ),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("创建", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("取消", color = DapColors.textSecondary, fontSize = 12.sp)
            }
        },
    )
}

@Composable
private fun RenameEntryDialog(
    originalName: String,
    newName: String,
    onNewNameChange: (String) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    val maxDialogBodyHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.45f).coerceIn(140.dp, 360.dp)
    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.imePadding(),
        containerColor = DapColors.surface,
        titleContentColor = DapColors.textPrimary,
        textContentColor = DapColors.textSecondary,
        title = {
            Text("重命名", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = maxDialogBodyHeight)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "原名称: $originalName",
                    fontSize = 11.sp,
                    color = DapColors.textMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                OutlinedTextField(
                    value = newName,
                    onValueChange = onNewNameChange,
                    singleLine = true,
                    textStyle = TextStyle(color = DapColors.textPrimary, fontSize = 13.sp),
                    colors = dapTextFieldColors(),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        },
        confirmButton = {
            Button(
                onClick = onConfirm,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.onGold,
                ),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("保存名称", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("取消", color = DapColors.textSecondary, fontSize = 12.sp)
            }
        },
    )
}

@Composable
private fun DeleteEntriesConfirmDialog(
    paths: List<String>,
    browsePath: String,
    onDismiss: () -> Unit,
    onConfirmDelete: () -> Unit,
) {
    val maxDialogBodyHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.50f).coerceIn(150.dp, 380.dp)
    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.imePadding(),
        containerColor = DapColors.surface,
        titleContentColor = DapColors.textPrimary,
        textContentColor = DapColors.textSecondary,
        title = {
            Text(
                text = "确认彻底删除 (${paths.size} 项)",
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                color = DapColors.danger,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = maxDialogBodyHeight)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = if (paths.size == 1) {
                        "即将从存储介质物理删除以下路径："
                    } else {
                        "即将从 $browsePath 物理删除已选的 ${paths.size} 项文件/目录："
                    },
                    fontSize = 12.sp,
                    color = DapColors.textPrimary,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )

                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(7.dp))
                        .background(DapColors.bg)
                        .padding(8.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    paths.take(4).forEach { p ->
                        Text(
                            text = p,
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    if (paths.size > 4) {
                        Text(
                            text = "… 等共 ${paths.size} 项",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }

                Text(
                    text = "直接从存储介质物理删除后无法从回收站恢复。",
                    color = DapColors.danger,
                    fontSize = 11.sp,
                )
            }
        },
        confirmButton = {
            Button(
                onClick = onConfirmDelete,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.danger,
                    contentColor = DapColors.onDanger,
                ),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("彻底删除", fontSize = 12.sp, fontWeight = FontWeight.Bold)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("取消", color = DapColors.textSecondary, fontSize = 12.sp)
            }
        },
    )
}

@Composable
private fun ManualLibraryDirDialog(
    pathInput: String,
    onPathInputChange: (String) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    val maxDialogBodyHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.45f).coerceIn(140.dp, 360.dp)
    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.imePadding(),
        containerColor = DapColors.surface,
        titleContentColor = DapColors.textPrimary,
        textContentColor = DapColors.textSecondary,
        title = {
            Text("手动添加曲库扫描目录", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = maxDialogBodyHeight)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "输入本机存储或 MicroSD 扩展卡的完整存储卡路径：",
                    fontSize = 12.sp,
                    color = DapColors.textSecondary,
                )
                OutlinedTextField(
                    value = pathInput,
                    onValueChange = onPathInputChange,
                    singleLine = true,
                    placeholder = {
                        Text(
                            text = "/storage/XXXX-XXXX/Music",
                            color = DapColors.textMuted,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                        )
                    },
                    textStyle = TextStyle(
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    ),
                    colors = dapTextFieldColors(),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        },
        confirmButton = {
            Button(
                onClick = onConfirm,
                colors = ButtonDefaults.buttonColors(
                    containerColor = DapColors.gold,
                    contentColor = DapColors.onGold,
                ),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("确认添加", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text("取消", color = DapColors.textSecondary, fontSize = 12.sp)
            }
        },
    )
}

@Composable
private fun dapTextFieldColors() = OutlinedTextFieldDefaults.colors(
    focusedBorderColor = DapColors.gold,
    unfocusedBorderColor = DapColors.border,
    focusedContainerColor = DapColors.bg,
    unfocusedContainerColor = DapColors.bg,
    focusedTextColor = DapColors.textPrimary,
    unfocusedTextColor = DapColors.textPrimary,
    cursorColor = DapColors.gold,
)

// ============================================================================
// Pure Helpers: Smart View Filter, Natural Sort, Scroll LRU, Visuals & SAF
// ============================================================================

private val SYSTEM_BOILERPLATE_DIR_NAMES: Set<String> = setOf(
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
)

private val EMPTY_BOILERPLATE_DIR_NAMES: Set<String> = setOf(
    "audiobooks",
    "documents",
    "recordings",
    "download",
)

private fun isSystemOrNonMusicEntry(entry: FsEntryItem): Boolean {
    if (entry.isSystemDir) return true
    if (!entry.isDir) return false
    val trimmed = entry.name.trim()
    if (trimmed.startsWith(".")) return true
    val lower = trimmed.lowercase(Locale.US)
    if (lower in SYSTEM_BOILERPLATE_DIR_NAMES) return true
    if (entry.childCount <= 0 && lower in EMPTY_BOILERPLATE_DIR_NAMES) return true
    return false
}

private fun naturalCompareFsNames(a: String, b: String): Int {
    var i = 0
    var j = 0
    val lenA = a.length
    val lenB = b.length
    while (i < lenA && j < lenB) {
        val ca = a[i]
        val cb = b[j]
        if (ca in '0'..'9' && cb in '0'..'9') {
            val startA = i
            while (i < lenA && a[i] in '0'..'9') i++
            val startB = j
            while (j < lenB && b[j] in '0'..'9') j++

            var nzA = startA
            while (nzA < i && a[nzA] == '0') nzA++
            var nzB = startB
            while (nzB < j && b[nzB] == '0') nzB++

            val sigLenA = i - nzA
            val sigLenB = j - nzB
            if (sigLenA != sigLenB) return sigLenA.compareTo(sigLenB)
            for (k in 0 until sigLenA) {
                val cmp = a[nzA + k].compareTo(b[nzB + k])
                if (cmp != 0) return cmp
            }
            val rawLenA = i - startA
            val rawLenB = j - startB
            if (rawLenA != rawLenB) return rawLenA.compareTo(rawLenB)
        } else {
            val la = ca.lowercaseChar()
            val lb = cb.lowercaseChar()
            if (la != lb) return la.compareTo(lb)
            i++
            j++
        }
    }
    return lenA.compareTo(lenB)
}

private fun putDirScrollMemoryLru(
    memory: MutableMap<String, Pair<Int, Int>>,
    key: String,
    position: Pair<Int, Int>,
) {
    if (key.isEmpty()) return
    memory.remove(key)
    memory[key] = position
    while (memory.size > MAX_DIR_SCROLL_MEMORY_ENTRIES) {
        val eldestKey = memory.keys.firstOrNull() ?: break
        memory.remove(eldestKey)
    }
}

private fun isChildDirPath(candidateChild: String, parentDir: String): Boolean {
    val normChild = normalizeStorageRootPath(candidateChild)
    val normParent = normalizeStorageRootPath(parentDir)
    if (normChild.isEmpty() || normParent.isEmpty() || normChild == normParent) return false
    return normChild.startsWith("$normParent/")
}

private fun isRemovableVolume(volume: DualStorageVolume): Boolean =
    volume.removable || volume.kind.equals("sdCard", ignoreCase = true)

private fun isCueEntry(entry: FsEntryItem): Boolean =
    !entry.isDir && (entry.isCue || entry.extension.equals("cue", ignoreCase = true))

private fun isSacdIsoEntry(entry: FsEntryItem): Boolean =
    !entry.isDir && (entry.isSacdIso || entry.extension.equals("iso", ignoreCase = true))

private fun isValidPosixSingleName(name: String): Boolean =
    name.isNotEmpty() &&
        name != "." &&
        name != ".." &&
        !name.contains('/') &&
        !name.contains('\\') &&
        !name.contains('\u0000')

@Composable
private fun resolveEntryVisuals(
    entry: FsEntryItem,
    isCue: Boolean,
    isIso: Boolean,
): Triple<ImageVector, Color, Color> {
    return when {
        entry.isDir -> Triple(Icons.Rounded.Folder, DapColors.gold, DapColors.goldMuted)
        isCue -> Triple(Icons.Rounded.ContentCut, DapColors.gold, DapColors.goldMuted)
        isIso -> Triple(Icons.Rounded.Album, DapColors.emerald, DapColors.emeraldMuted)
        entry.isAudio -> {
            val ext = entry.extension.lowercase(Locale.US)
            val isDsdOrMaster = ext == "dsf" || ext == "dff" || ext == "wav" || ext == "flac" || ext == "aiff"
            if (isDsdOrMaster) {
                Triple(Icons.Rounded.MusicNote, DapColors.cyan, DapColors.cyanMuted)
            } else {
                Triple(Icons.Rounded.MusicNote, DapColors.textPrimary, DapColors.elevated)
            }
        }
        entry.isArchive -> Triple(Icons.Rounded.Archive, DapColors.amber, DapColors.amberMuted)
        else -> Triple(Icons.Rounded.Description, DapColors.textSecondary, DapColors.elevated)
    }
}

private fun resolveFileFormatBadge(
    entry: FsEntryItem,
    isCue: Boolean,
    isIso: Boolean,
): Pair<String, BadgeTone> {
    if (isCue) return "CUE" to BadgeTone.GOLD
    if (isIso) return "SACD ISO" to BadgeTone.EMERALD
    val extUpper = entry.extension
        .ifBlank { entry.name.substringAfterLast('.', "") }
        .trim()
        .uppercase(Locale.US)
    val label = extUpper.ifEmpty { "FILE" }
    val tone = when {
        label == "DSF" || label == "DFF" -> BadgeTone.GOLD
        label == "FLAC" || label == "WAV" || label == "AIFF" || label == "AIF" ||
            label == "APE" || label == "WV" || label == "ALAC" -> BadgeTone.CYAN
        entry.isArchive || label == "RAR" || label == "7Z" || label == "ZIP" -> BadgeTone.AMBER
        entry.isAudio -> BadgeTone.CYAN
        else -> BadgeTone.NEUTRAL
    }
    return label to tone
}

private fun formatCompactVolumeTitle(volume: DualStorageVolume): String {
    return if (isRemovableVolume(volume)) {
        val tier = when {
            volume.totalBytes >= 1_500_000_000_000L -> "2TB "
            volume.totalBytes >= 750_000_000_000L -> "1TB "
            volume.totalBytes >= 380_000_000_000L -> "512G "
            volume.totalBytes >= 190_000_000_000L -> "256G "
            volume.totalBytes >= 95_000_000_000L -> "128G "
            volume.totalBytes >= 48_000_000_000L -> "64G "
            volume.totalBytes >= 24_000_000_000L -> "32G "
            else -> ""
        }
        "${tier}TF 卡"
    } else {
        "本机存储"
    }
}

private fun orderStorageVolumesForSwitcher(volumes: List<DualStorageVolume>): List<DualStorageVolume> {
    if (volumes.size <= 1) return volumes
    // Place removable TF card first, followed by internal UFS storage for flagship DAP layout
    val (removable, internal) = volumes.partition { isRemovableVolume(it) }
    return removable + internal
}

private fun buildFsBreadcrumbs(
    activePath: String,
    volumes: List<DualStorageVolume>,
): List<FsBreadcrumbSegment> {
    val cleanActive = activePath.trim().replace('\\', '/').trimEnd('/')
    if (cleanActive.isEmpty()) {
        return listOf(FsBreadcrumbSegment(label = "存储", path = "/storage/emulated/0"))
    }

    val matchedVolume = volumes
        .filter { it.rootPath.isNotBlank() && isPathUnderVolumeRoot(cleanActive, it.rootPath) }
        .maxByOrNull { it.rootPath.length }

    if (matchedVolume != null) {
        val volRoot = matchedVolume.rootPath.trim().replace('\\', '/').trimEnd('/')
        val rootLabel = if (isRemovableVolume(matchedVolume)) "TF 卡" else "本机存储"
        val segments = ArrayList<FsBreadcrumbSegment>()
        segments += FsBreadcrumbSegment(label = rootLabel, path = volRoot)

        val rel = cleanActive.removePrefix(volRoot).trim('/')
        if (rel.isNotEmpty()) {
            var running = volRoot
            for (part in rel.split('/')) {
                if (part.isEmpty()) continue
                running = "$running/$part"
                segments += FsBreadcrumbSegment(label = part, path = running)
            }
        }
        return segments
    }

    // Fallback raw POSIX path breadcrumbs
    val parts = cleanActive.trim('/').split('/').filter { it.isNotEmpty() }
    if (parts.isEmpty()) {
        return listOf(FsBreadcrumbSegment(label = "/", path = "/"))
    }
    val segments = ArrayList<FsBreadcrumbSegment>(parts.size)
    var running = ""
    for (part in parts) {
        running = "$running/$part"
        segments += FsBreadcrumbSegment(label = part, path = running)
    }
    return segments
}

private fun pathsEqualNormalized(a: String, b: String): Boolean {
    val normA = normalizeStorageRootPath(a)
    val normB = normalizeStorageRootPath(b)
    return normA.isNotEmpty() && normA == normB
}

private fun isPathUnderVolumeRoot(targetPath: String, volumeRoot: String): Boolean {
    val normTarget = normalizeStorageRootPath(targetPath)
    val normRoot = normalizeStorageRootPath(volumeRoot)
    if (normTarget.isEmpty() || normRoot.isEmpty()) return false
    return normTarget == normRoot || normTarget.startsWith("$normRoot/")
}

private fun formatTrackDurationMmSs(secs: Double): String {
    if (!secs.isFinite() || secs <= 0.0) return ""
    val total = secs.toInt()
    val m = total / 60
    val s = total % 60
    return String.format(Locale.US, "%d:%02d", m, s)
}

private fun formatModifiedTimestamp(rawEpoch: Long): String {
    if (rawEpoch <= 0L) return ""
    val epochMs = if (rawEpoch in 1L..9_999_999_999L) rawEpoch * 1000L else rawEpoch
    return runCatching {
        FILE_DATE_FORMATTER.format(Instant.ofEpochMilli(epochMs).atZone(ZoneId.systemDefault()))
    }.getOrDefault("")
}

private fun formatCompactGb(bytes: Long): String {
    if (bytes <= 0L) return "0G"
    val tb = bytes / (1024.0 * 1024.0 * 1024.0 * 1024.0)
    if (tb >= 1.0) {
        return String.format(Locale.US, "%.2fT", tb)
    }
    val gb = bytes / (1024.0 * 1024.0 * 1024.0)
    return if (gb >= 10.0) {
        String.format(Locale.US, "%.1fG", gb)
    } else {
        String.format(Locale.US, "%.2fG", gb)
    }
}

private fun formatJunkMegabytes(bytes: Long): String {
    if (bytes <= 0L) return "0.00 MB"
    val mb = bytes / (1024.0 * 1024.0)
    return if (mb >= 100.0) {
        String.format(Locale.US, "%.1f MB", mb)
    } else {
        String.format(Locale.US, "%.2f MB", mb)
    }
}

private fun checkAllFilesStoragePermission(context: Context): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Environment.isExternalStorageManager()
    } else {
        ContextCompat.checkSelfPermission(
            context,
            Manifest.permission.READ_EXTERNAL_STORAGE,
        ) == PackageManager.PERMISSION_GRANTED &&
            ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.WRITE_EXTERNAL_STORAGE,
            ) == PackageManager.PERMISSION_GRANTED
    }
}

private fun launchAllFilesAccessSettings(context: Context) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
    val appSpecific = Intent(
        Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
        Uri.parse("package:${context.packageName}"),
    ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    runCatching { context.startActivity(appSpecific) }.onFailure {
        val general = Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(general) }
    }
}

private fun normalizeStorageRootPath(path: String): String {
    val trimmed = path.trim().replace('\\', '/').trimEnd('/')
    val canonical = if (trimmed.equals("/sdcard", ignoreCase = true) ||
        trimmed.equals("/mnt/sdcard", ignoreCase = true)
    ) {
        "/storage/emulated/0"
    } else {
        trimmed
    }
    return canonical.lowercase(Locale.US)
}

private fun mergeStorageVolumes(
    nativeVolumes: List<DualStorageVolume>,
    fallbackVolumes: List<DualStorageVolume>,
): List<DualStorageVolume> {
    if (nativeVolumes.isEmpty()) return fallbackVolumes
    val seenRoots = HashSet<String>()
    val merged = ArrayList<DualStorageVolume>(nativeVolumes.size + fallbackVolumes.size)
    for (vol in nativeVolumes) {
        val norm = normalizeStorageRootPath(vol.rootPath)
        if (norm.isNotEmpty() && seenRoots.add(norm)) {
            merged += vol
        }
    }
    for (vol in fallbackVolumes) {
        val norm = normalizeStorageRootPath(vol.rootPath)
        if (norm.isNotEmpty() && seenRoots.add(norm)) {
            merged += vol
        }
    }
    return merged
}

private fun probeFallbackStorageVolumes(
    context: Context,
    defaultMusicDir: String,
): List<DualStorageVolume> {
    val result = mutableListOf<DualStorageVolume>()
    val seenRoots = HashSet<String>()
    val allFilesGranted = checkAllFilesStoragePermission(context)

    val internalRoot = runCatching {
        @Suppress("DEPRECATION")
        Environment.getExternalStorageDirectory().absolutePath.trim().trimEnd('/')
    }.getOrDefault("/storage/emulated/0").ifBlank { "/storage/emulated/0" }
    val normInternalRoot = normalizeStorageRootPath(internalRoot)
    val (internalTotal, internalFree) = readStatFsBytes(internalRoot)

    val storageManager = context.getSystemService(StorageManager::class.java)
    val mounted = runCatching { storageManager?.storageVolumes.orEmpty() }.getOrDefault(emptyList())

    for (vol in mounted) {
        val state = runCatching { vol.state }.getOrDefault(Environment.MEDIA_MOUNTED)
        if (state != Environment.MEDIA_MOUNTED && state != Environment.MEDIA_MOUNTED_READ_ONLY) {
            continue
        }
        val rootPath = when {
            vol.isPrimary -> internalRoot
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R ->
                vol.directory?.absolutePath ?: vol.uuid?.let { "/storage/$it" }
            else -> vol.uuid?.let { "/storage/$it" }
        }?.trim()?.trimEnd('/') ?: continue

        if (rootPath.isBlank() || rootPath == "/" || rootPath == "/storage") continue
        val norm = normalizeStorageRootPath(rootPath)
        if (!seenRoots.add(norm)) continue

        val rootDir = File(rootPath)
        val (total, free) = readStatFsBytes(rootPath)
        if (!vol.isPrimary && total <= 0L) {
            seenRoots.remove(norm)
            continue
        }
        val musicDir = "$rootPath/Music"
        val isRemovable = vol.isRemovable || norm != normInternalRoot
        val label = if (isRemovable) "外置 MicroSD / TF 扩展卡" else "机身内置存储 (UFS)"
        val isReadOnly = state == Environment.MEDIA_MOUNTED_READ_ONLY
        result += DualStorageVolume(
            id = vol.uuid ?: if (vol.isPrimary) "internal" else "sd:${rootPath.substringAfterLast('/')}",
            name = label,
            kind = if (isRemovable) "sdCard" else "internal",
            rootPath = rootPath,
            musicPath = musicDir,
            totalBytes = total,
            freeBytes = free,
            usedBytes = (total - free).coerceAtLeast(0L),
            removable = isRemovable,
            writable = !isReadOnly &&
                (rootDir.canWrite() || File(musicDir).canWrite() || vol.isPrimary || allFilesGranted),
            isDefaultTarget = isPathUnderVolumeRoot(defaultMusicDir, rootPath),
        )
    }

    if (!seenRoots.contains(normInternalRoot) && internalTotal > 0L) {
        seenRoots.add(normInternalRoot)
        result.add(
            0,
            DualStorageVolume(
                id = "internal",
                name = "机身内置存储 (UFS)",
                kind = "internal",
                rootPath = internalRoot,
                musicPath = "$internalRoot/Music",
                totalBytes = internalTotal,
                freeBytes = internalFree,
                usedBytes = (internalTotal - internalFree).coerceAtLeast(0L),
                removable = false,
                writable = true,
                isDefaultTarget = isPathUnderVolumeRoot(defaultMusicDir, internalRoot),
            ),
        )
    }

    val externalAppDirs = runCatching {
        context.getExternalFilesDirs(null)?.filterNotNull().orEmpty()
    }.getOrDefault(emptyList())

    for (appDir in externalAppDirs) {
        val rawPath = appDir.absolutePath
        val rootPath = rawPath.substringBefore("/Android/data").trim().trimEnd('/')
        if (rootPath.isBlank() || rootPath == "/" || rootPath == "/storage") continue
        val norm = normalizeStorageRootPath(rootPath)
        if (norm == normInternalRoot || seenRoots.contains(norm)) continue
        val rootFile = File(rootPath)
        if (!rootFile.isDirectory) continue
        val (total, free) = readStatFsBytes(rootPath)
        if (total <= 0L || (total == internalTotal && free == internalFree)) continue
        if (!seenRoots.add(norm)) continue

        val volName = rootPath.substringAfterLast('/')
        val musicDir = "$rootPath/Music"
        result += DualStorageVolume(
            id = "sd:$volName",
            name = "外置 MicroSD / TF 扩展卡",
            kind = "sdCard",
            rootPath = rootPath,
            musicPath = musicDir,
            totalBytes = total,
            freeBytes = free,
            usedBytes = (total - free).coerceAtLeast(0L),
            removable = true,
            writable = rootFile.canWrite() || File(musicDir).canWrite() || allFilesGranted,
            isDefaultTarget = isPathUnderVolumeRoot(defaultMusicDir, rootPath),
        )
    }

    val knownRemovablePaths = listOf(
        "/storage/external_sd",
        "/storage/sdcard1",
        "/storage/extSdCard",
    )
    for (p in knownRemovablePaths) {
        val rootPath = p.trim().trimEnd('/')
        val norm = normalizeStorageRootPath(rootPath)
        if (norm == normInternalRoot || seenRoots.contains(norm)) continue
        val f = File(rootPath)
        if (!f.isDirectory) continue
        val (total, free) = readStatFsBytes(rootPath)
        if (total <= 0L || (total == internalTotal && free == internalFree)) continue
        if (!seenRoots.add(norm)) continue

        val volName = rootPath.substringAfterLast('/')
        val musicDir = "$rootPath/Music"
        result += DualStorageVolume(
            id = "sd:$volName",
            name = "外置 MicroSD / TF 扩展卡",
            kind = "sdCard",
            rootPath = rootPath,
            musicPath = musicDir,
            totalBytes = total,
            freeBytes = free,
            usedBytes = (total - free).coerceAtLeast(0L),
            removable = true,
            writable = f.canWrite() || File(musicDir).canWrite() || allFilesGranted,
            isDefaultTarget = isPathUnderVolumeRoot(defaultMusicDir, rootPath),
        )
    }

    if (result.isEmpty()) {
        result += DualStorageVolume(
            id = "internal",
            name = "机身内置存储 (UFS)",
            kind = "internal",
            rootPath = internalRoot,
            musicPath = "$internalRoot/Music",
            totalBytes = internalTotal,
            freeBytes = internalFree,
            usedBytes = (internalTotal - internalFree).coerceAtLeast(0L),
            removable = false,
            writable = true,
            isDefaultTarget = true,
        )
    }
    return result
}

private fun readStatFsBytes(path: String): Pair<Long, Long> {
    return runCatching {
        val stat = StatFs(path)
        stat.totalBytes to stat.availableBytes
    }.getOrDefault(0L to 0L)
}

/**
 * Resolves an Android SAF `OpenDocumentTree` URI (`primary:Music`, `home:Audio`, `34F1-9C08:CD分轨`,
 * `raw:/storage/...`) to its real mounted POSIX path across AOSP & custom OEM Hi-Fi DAP mount points
 * (`/storage/<UUID>`, case-sensitive FAT UUID mounts, `/storage/external_sd`, `/storage/sdcard1`).
 */
private fun resolveTreeUriToPosixPath(
    context: Context,
    uri: Uri,
    knownVolumes: List<DualStorageVolume> = emptyList(),
): String? {
    val docId = runCatching { DocumentsContract.getTreeDocumentId(uri) }.getOrNull()
        ?: runCatching {
            if (DocumentsContract.isDocumentUri(context, uri)) {
                DocumentsContract.getDocumentId(uri)
            } else {
                null
            }
        }.getOrNull()
        ?: return null

    if (docId.startsWith("raw:")) {
        return docId.removePrefix("raw:").trim().trimEnd('/').takeIf { it.isNotEmpty() }
    }

    val parts = docId.split(":", limit = 2)
    val volumeId = parts.firstOrNull()?.trim().orEmpty()
    if (volumeId.isEmpty()) return null
    val relPath = parts.getOrNull(1).orEmpty().trim().trim('/')

    val internalRoot = runCatching {
        @Suppress("DEPRECATION")
        Environment.getExternalStorageDirectory().absolutePath.trim().trimEnd('/')
    }.getOrDefault("/storage/emulated/0").ifBlank { "/storage/emulated/0" }

    val resolvedBase: String = when {
        volumeId.equals("primary", ignoreCase = true) -> internalRoot
        volumeId.equals("home", ignoreCase = true) -> "$internalRoot/Documents"
        else -> resolveUuidVolumeRoot(context, volumeId, relPath, knownVolumes)
    }

    return if (relPath.isEmpty()) {
        resolvedBase
    } else {
        "${resolvedBase.trimEnd('/')}/$relPath"
    }
}

private fun resolveUuidVolumeRoot(
    context: Context,
    volumeId: String,
    relPath: String,
    knownVolumes: List<DualStorageVolume>,
): String {
    // 1. StorageManager.storageVolumes authoritative UUID -> real directory mapping (handles OEM custom mounts!)
    val sm = runCatching { context.getSystemService(StorageManager::class.java) }.getOrNull()
    val storageVolumes = runCatching { sm?.storageVolumes.orEmpty() }.getOrDefault(emptyList())
    for (vol in storageVolumes) {
        val uuid = runCatching { vol.uuid }.getOrNull() ?: continue
        if (uuid.equals(volumeId, ignoreCase = true)) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val dirPath = vol.directory?.absolutePath?.trim()?.trimEnd('/')
                if (!dirPath.isNullOrBlank()) return dirPath
            }
            val exactUuidCandidate = "/storage/$uuid"
            if (File(exactUuidCandidate).exists()) return exactUuidCandidate
        }
    }

    // 2. Match against probed DualStorageVolumes by id or trailing directory name
    knownVolumes.firstOrNull { vol ->
        vol.id.equals(volumeId, ignoreCase = true) ||
            vol.id.equals("sd:$volumeId", ignoreCase = true) ||
            vol.rootPath.trimEnd('/').substringAfterLast('/').equals(volumeId, ignoreCase = true)
    }?.rootPath?.trim()?.trimEnd('/')?.takeIf { it.isNotEmpty() }?.let { return it }

    // 3. Exact or case-insensitive scan of /storage/<UUID> on case-sensitive Linux VFS
    val directUpper = "/storage/${volumeId.uppercase(Locale.US)}"
    val directRaw = "/storage/$volumeId"
    if (File(directRaw).isDirectory) return directRaw
    if (File(directUpper).isDirectory) return directUpper

    runCatching {
        File("/storage").listFiles()?.firstOrNull { child ->
            child.isDirectory && child.name.equals(volumeId, ignoreCase = true)
        }?.absolutePath?.trimEnd('/')
    }.getOrNull()?.takeIf { it.isNotEmpty() }?.let { return it }

    // 4. Context.getExternalFilesDirs(null) roots (e.g. /storage/external_sd on FiiO/Shanling/Hiby DAP ROMs)
    val externalRoots = runCatching {
        context.getExternalFilesDirs(null)
            ?.filterNotNull()
            ?.map { it.absolutePath.substringBefore("/Android/data").trim().trimEnd('/') }
            ?.filter { it.isNotEmpty() && !it.equals("/storage/emulated/0", ignoreCase = true) }
            .orEmpty()
    }.getOrDefault(emptyList())

    externalRoots.firstOrNull { root ->
        root.substringAfterLast('/').equals(volumeId, ignoreCase = true)
    }?.let { return it }

    // 5. Single removable SD card fallback on OEM DAPs where SAF reports FAT UUID while POSIX mounts /storage/external_sd
    val removableCandidates = (
        knownVolumes.filter { isRemovableVolume(it) }.map { it.rootPath.trim().trimEnd('/') } +
            externalRoots
        ).distinct()

    if (removableCandidates.size == 1) {
        val soleRemovable = removableCandidates.first()
        if (relPath.isEmpty() || File("$soleRemovable/$relPath").exists() || File(soleRemovable).isDirectory) {
            return soleRemovable
        }
    } else if (relPath.isNotEmpty()) {
        removableCandidates.firstOrNull { candidate ->
            File("$candidate/$relPath").exists()
        }?.let { return it }
    }

    return directUpper
}

private fun resolveDeviceLanIpv4(): String {
    return runCatching {
        val interfaces = NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
        for (ni in interfaces) {
            if (!ni.isUp || ni.isLoopback) continue
            val addrs = ni.inetAddresses.toList()
            for (addr in addrs) {
                if (addr is Inet4Address && !addr.isLoopbackAddress && addr.isSiteLocalAddress) {
                    val host = addr.hostAddress
                    if (!host.isNullOrBlank()) return host
                }
            }
        }
        "192.168.1.x"
    }.getOrDefault("192.168.1.x")
}

private fun copyTextToClipboard(context: Context, label: String, text: String) {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText(label, text))
}
