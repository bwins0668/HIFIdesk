package net.cnhifi.hiresdap.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.LibraryMusic
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.ToastMessage
import net.cnhifi.hiresdap.state.ToastTone
import net.cnhifi.hiresdap.state.UacVolumeHudState
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import net.cnhifi.hiresdap.ui.catalog.CatalogScreen
import net.cnhifi.hiresdap.ui.catalog.OnlineAlbumDetailSheet
import net.cnhifi.hiresdap.ui.components.EphemeralAuthWebViewDialog
import net.cnhifi.hiresdap.ui.downloads.DownloadsScreen
import net.cnhifi.hiresdap.ui.library.CoverTagEditorSheet
import net.cnhifi.hiresdap.ui.library.LibraryDedupSheet
import net.cnhifi.hiresdap.ui.library.LibraryScreen
import net.cnhifi.hiresdap.ui.library.LosslessToolboxDialog
import net.cnhifi.hiresdap.ui.library.MasterPurityDialog
import net.cnhifi.hiresdap.ui.nowplaying.MiniPlayerDock
import net.cnhifi.hiresdap.ui.nowplaying.NowPlayingStage
import net.cnhifi.hiresdap.ui.settings.ExclusiveSettingsScreen
import net.cnhifi.hiresdap.ui.storage.DualStorageScreen
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.HiResDapTheme

private data class DapNavDestination(
    val tab: DapTab,
    val label: String,
    val icon: ImageVector,
)

private val ROOT_NAV_DESTINATIONS: List<DapNavDestination> = listOf(
    DapNavDestination(DapTab.CATALOG, DapTab.CATALOG.label, Icons.Rounded.Album),
    DapNavDestination(DapTab.DOWNLOADS, DapTab.DOWNLOADS.label, Icons.Rounded.CloudDownload),
    DapNavDestination(DapTab.LIBRARY, DapTab.LIBRARY.label, Icons.Rounded.LibraryMusic),
    DapNavDestination(DapTab.STORAGE, DapTab.STORAGE.label, Icons.Rounded.Folder),
    DapNavDestination(DapTab.SETTINGS, DapTab.SETTINGS.label, Icons.Rounded.Settings),
)

/**
 * Root Application Shell for HiResDesk Android DAP (`750x1334` / `375x667dp` @ 2x).
 *
 * Performance & Redline guarantees:
 * - Zero GPU blur (`Modifier.blur()` / `RenderEffect` strictly absent).
 * - Does NOT subscribe to 4Hz/10Hz playback ticks (`playbackProgressRatio` / `playbackPositionSecs`),
 *   keeping 0% root recomposition during playback.
 * - Opaque `56dp` 5-tab bottom navigation (`>= 44dp` targets) + auto-hiding floating `54dp` [MiniPlayerDock].
 * - Root `BackHandler` preserves active listening, background transfers/LAN sync, or `closeToBackground`.
 * - Mounts all root modals & full-screen overlays strictly once above navigation.
 */
@Composable
fun RootScaffold(
    viewModel: AppViewModel,
    onRequestUsbDacConnect: () -> Unit = {},
    onRequestAllFilesAccess: () -> Unit = {},
    onInstallApk: (apkPath: String) -> Unit = {},
    onMoveToBackground: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val activeTab by viewModel.activeTab.collectAsStateWithLifecycle()
    val nowPlayingExpanded by viewModel.nowPlayingExpanded.collectAsStateWithLifecycle()
    val authWebViewRequest by viewModel.authWebViewRequest.collectAsStateWithLifecycle()
    val toasts by viewModel.toasts.collectAsStateWithLifecycle()
    val uacVolumeHud by viewModel.uacVolumeHudState.collectAsStateWithLifecycle()

    // Redline #2: Bypass read-only level/phase/crest math executes ONLY when NowPlayingStage is
    // expanded, the Activity lifecycle is STARTED (screen-on foreground), AND peakMeterEnabled == true.
    // Screen-off (ON_STOP) or toggling off peakMeterEnabled drops bypass telemetry CPU to 0.0%.
    val lifecycleOwner = LocalLifecycleOwner.current
    val lifecycleState by lifecycleOwner.lifecycle.currentStateFlow.collectAsStateWithLifecycle()
    val isLifecycleStarted = lifecycleState.isAtLeast(Lifecycle.State.STARTED)
    val shouldRunMeterTelemetry = nowPlayingExpanded &&
        isLifecycleStarted &&
        uiPrefs.peakMeterEnabled
    LaunchedEffect(shouldRunMeterTelemetry) {
        NativeBridge.setMeterStageVisibleSafe(shouldRunMeterTelemetry)
    }
    DisposableEffect(Unit) {
        onDispose {
            NativeBridge.setMeterStageVisibleSafe(false)
        }
    }

    // Isolated boolean slices so 4Hz ticks or unrelated state updates never recompose RootScaffold
    val isAudioActive by remember(viewModel) {
        viewModel.playbackMeta
            .map { meta -> meta.isPlaying || meta.buffering }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.playbackMeta.value.let { it.isPlaying || it.buffering },
    )

    val hasActiveOrBufferingTrack by remember(viewModel) {
        viewModel.playbackMeta
            .map { meta -> meta.hasActiveTrack || meta.buffering }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.playbackMeta.value.let { it.hasActiveTrack || it.buffering },
    )

    val isLibraryMultiSelect by remember(viewModel) {
        viewModel.libraryState
            .map { state ->
                state.multiSelectActive ||
                    state.selectedTrackIds.isNotEmpty() ||
                    state.selectedAlbumIds.isNotEmpty()
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.libraryState.value.let {
            it.multiSelectActive ||
                it.selectedTrackIds.isNotEmpty() ||
                it.selectedAlbumIds.isNotEmpty()
        },
    )

    val hasStorageBottomDock by remember(viewModel) {
        viewModel.storageState
            .map { state ->
                state.selectedPaths.isNotEmpty() ||
                    state.clipboardPaths.isNotEmpty() ||
                    state.transferProgress.running
            }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.storageState.value.let {
            it.selectedPaths.isNotEmpty() ||
                it.clipboardPaths.isNotEmpty() ||
                it.transferProgress.running
        },
    )

    val hasBackgroundKeepAliveWork by remember(viewModel) {
        val scanBusyFlow = viewModel.scanProgressState
            .map { it.running }
            .distinctUntilChanged()
        val storageCleanupBusyFlow = viewModel.storageState
            .map { it.junkProgress.running || it.junkScanLoading }
            .distinctUntilChanged()
        val dedupBusyFlow = viewModel.dedupState
            .map { it.loading || it.cleaning }
            .distinctUntilChanged()
        val updateBusyFlow = viewModel.settingsState
            .map { st ->
                val stage = st.updateProgress.stage
                stage.equals("downloading", ignoreCase = true) ||
                    stage.equals("verifying", ignoreCase = true)
            }
            .distinctUntilChanged()
        combine(
            viewModel.hasActiveBackgroundTransfers,
            scanBusyFlow,
            storageCleanupBusyFlow,
            dedupBusyFlow,
            updateBusyFlow,
        ) { transfers, scan, cleanup, dedup, updating ->
            transfers || scan || cleanup || dedup || updating
        }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.hasActiveBackgroundTransfers.value ||
            viewModel.scanProgressState.value.running ||
            viewModel.storageState.value.let { it.junkProgress.running || it.junkScanLoading } ||
            viewModel.dedupState.value.let { it.loading || it.cleaning },
    )

    val closeToBackground by remember(viewModel) {
        viewModel.settingsState
            .map { state -> state.settings.closeToBackground }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.settingsState.value.settings.closeToBackground,
    )

    val hasOpenRootModal by remember(viewModel) {
        combine(
            viewModel.purityState.map { it.open }.distinctUntilChanged(),
            viewModel.dedupState.map { it.open }.distinctUntilChanged(),
            viewModel.libraryState.map { it.toolboxOpen }.distinctUntilChanged(),
            viewModel.coverManagerState.map { it.open }.distinctUntilChanged(),
            viewModel.albumDetailState.map { it.open }.distinctUntilChanged(),
        ) { purity, dedup, toolbox, cover, albumDetail ->
            purity || dedup || toolbox || cover || albumDetail
        }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(
        initialValue = viewModel.purityState.value.open ||
            viewModel.dedupState.value.open ||
            viewModel.libraryState.value.toolboxOpen ||
            viewModel.coverManagerState.value.open ||
            viewModel.albumDetailState.value.open,
    )

    val hasNavReturnTarget by viewModel.hasNavReturnTarget.collectAsStateWithLifecycle()

    // Strict mutual exclusion preventing dual-player or triple-bottom-bar stacking on 375x667dp:
    // Auto-hide MiniPlayerDock when idle (+54dp viewport), when Split-Deck owns transport across
    // all Library views, or when Library/Storage bottom action/clipboard/transfer docks are visible.
    val showMiniDock = hasActiveOrBufferingTrack &&
        !(uiPrefs.splitDeckMode && activeTab == DapTab.LIBRARY) &&
        !(activeTab == DapTab.LIBRARY && isLibraryMultiSelect) &&
        !(activeTab == DapTab.STORAGE && hasStorageBottomDock)

    val shouldParkToBackground = isAudioActive || hasBackgroundKeepAliveWork || closeToBackground

    val tabStateHolder = rememberSaveableStateHolder()

    // Root BackHandler registered BEFORE child screens/modals so inner BackHandlers always take LIFO priority:
    // 1. Top Dialog/BottomSheet / Auth WebView -> 2. NowPlayingStage -> 3. Active Multi-Select ->
    // 4. Folder sub-directory step-up -> 5. Cross-tab jump return stack ->
    // 6. Non-root tab -> DapTab.CATALOG -> 7. Safe moveTaskToBack(true) keep-alive when playing/transferring.
    BackHandler(enabled = hasNavReturnTarget || activeTab != DapTab.CATALOG || shouldParkToBackground) {
        if (viewModel.popNavReturnTarget()) {
            return@BackHandler
        } else if (activeTab != DapTab.CATALOG) {
            viewModel.selectTab(DapTab.CATALOG)
        } else if (shouldParkToBackground) {
            onMoveToBackground()
        }
    }

    // Isolated active download count so transfer byte ticks never recompose RootScaffold
    val activeDownloadCount by remember(viewModel) {
        viewModel.downloadsState
            .map { state -> state.tasks.count { it.stage.isActive } }
            .distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = 0)

    HiResDapTheme(pureBlackMode = uiPrefs.pureBlackMode) {
        val colors = DapColors.current

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(colors.bg),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .statusBarsPadding()
                    .navigationBarsPadding(),
            ) {
                // Active Workspace (wrapped with rememberSaveableStateHolder so tab switches preserve scroll & filter state)
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                ) {
                    tabStateHolder.SaveableStateProvider(key = activeTab.name) {
                        val listBottomClearance = if (showMiniDock) 28.dp else 20.dp
                        when (activeTab) {
                            DapTab.CATALOG -> CatalogScreen(
                                viewModel = viewModel,
                                includeDetailSheet = false,
                                bottomContentPadding = listBottomClearance,
                            )
                            DapTab.DOWNLOADS -> DownloadsScreen(
                                viewModel = viewModel,
                                bottomContentPadding = listBottomClearance,
                            )
                            DapTab.LIBRARY -> LibraryScreen(
                                viewModel = viewModel,
                                mountModals = false,
                                bottomContentPadding = listBottomClearance,
                                onRequestAllFilesAccess = onRequestAllFilesAccess,
                            )
                            DapTab.STORAGE -> DualStorageScreen(
                                viewModel = viewModel,
                                bottomContentPadding = listBottomClearance,
                                onRequestAllFilesAccess = onRequestAllFilesAccess,
                            )
                            DapTab.SETTINGS -> ExclusiveSettingsScreen(
                                viewModel = viewModel,
                                bottomContentPadding = listBottomClearance,
                                onRequestUsbDacConnect = onRequestUsbDacConnect,
                                onInstallApk = onInstallApk,
                            )
                        }
                    }
                }

                // Auto-hiding elevated Mini Player capsule directly above 5-tab bottom navigation
                if (showMiniDock) {
                    MiniPlayerDock(viewModel = viewModel)
                }

                // Opaque 56dp 5-Tab Bottom Navigation Bar (Zero blur, >= 44dp touch targets)
                DapBottomNavigationBar(
                    activeTab = activeTab,
                    activeDownloadCount = activeDownloadCount,
                    onSelectTab = { tab -> viewModel.selectTab(tab) },
                )
            }

            // Full-Screen Now Playing Stage Overlay (V01 Flagship / V02 Pure Black Blind Mode)
            if (nowPlayingExpanded) {
                NowPlayingStage(
                    viewModel = viewModel,
                    onDismiss = { viewModel.setNowPlayingExpanded(false) },
                )
            }

            // Root Modals Mounted Once (temporarily unmounted while in-window Auth WebView overlay
            // is active so secondary Dialog/ModalBottomSheet popup windows never occlude MainActivity
            // soft-keyboard IME focus; ViewModel preserves all modal state across auth round-trips)
            if (authWebViewRequest == null) {
                OnlineAlbumDetailSheet(viewModel = viewModel)
                MasterPurityDialog(viewModel = viewModel)
                CoverTagEditorSheet(viewModel = viewModel)
                LosslessToolboxDialog(viewModel = viewModel)
                LibraryDedupSheet(viewModel = viewModel)

                // Guard main-window Back presses during Dialog/ModalBottomSheet attach/transition
                // frames so top modals always unwind before NowPlayingStage or underlying tabs.
                BackHandler(enabled = hasOpenRootModal) {
                    when {
                        viewModel.purityState.value.open -> viewModel.closePurityDialog()
                        viewModel.dedupState.value.open -> viewModel.closeLibraryDedupSheet()
                        viewModel.libraryState.value.toolboxOpen -> viewModel.closeLosslessToolbox()
                        viewModel.coverManagerState.value.open -> viewModel.closeCoverManager()
                        viewModel.albumDetailState.value.open -> viewModel.closeAlbumDetail()
                    }
                }
            }

            // Full-Screen In-Window Ephemeral Auth WebView Overlay (MainActivity IME focus, zero idle RAM)
            authWebViewRequest?.let { req ->
                EphemeralAuthWebViewDialog(
                    request = req,
                    onDismiss = { viewModel.dismissAuthWebView() },
                    onCookiesExtracted = { cookies ->
                        when (req.mode) {
                            AuthWebViewMode.SITE -> viewModel.importSiteCookies(cookies)
                            AuthWebViewMode.BAIDU -> viewModel.importBaiduCookies(cookies)
                        }
                    },
                )
            }

            // Opaque UAC Hardware Register Volume HUD (zero blur, auto-hides after 2s)
            if (uacVolumeHud.visible) {
                UacHardwareVolumeHud(
                    hud = uacVolumeHud,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .zIndex(190f)
                        .statusBarsPadding()
                        .padding(horizontal = 24.dp, vertical = 12.dp),
                )
            }

            // Crisp Opaque Dark-Graphite Toast Stack (zIndex above in-window WebView overlay)
            if (toasts.isNotEmpty()) {
                DapToastOverlay(
                    toasts = toasts,
                    onDismiss = { id -> viewModel.dismissToast(id) },
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .zIndex(200f)
                        .statusBarsPadding()
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                )
            }
        }
    }
}

@Composable
private fun DapBottomNavigationBar(
    activeTab: DapTab,
    activeDownloadCount: Int,
    onSelectTab: (DapTab) -> Unit,
) {
    val colors = DapColors.current

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(colors.surface),
    ) {
        HorizontalDivider(thickness = 0.5.dp, color = colors.border)

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(56.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            for (dest in ROOT_NAV_DESTINATIONS) {
                val selected = dest.tab == activeTab
                val contentColor = if (selected) colors.gold else colors.textSecondary
                val showDownloadDot = dest.tab == DapTab.DOWNLOADS && activeDownloadCount > 0

                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .clickable { onSelectTab(dest.tab) },
                    contentAlignment = Alignment.Center,
                ) {
                    // Crisp top active hairline indicator (0 overdraw, no blur)
                    if (selected) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.TopCenter)
                                .fillMaxWidth(0.56f)
                                .height(2.dp)
                                .background(colors.gold),
                        )
                    }

                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                    ) {
                        Box(contentAlignment = Alignment.TopEnd) {
                            Icon(
                                imageVector = dest.icon,
                                contentDescription = dest.label,
                                tint = contentColor,
                                modifier = Modifier.size(21.dp),
                            )
                            if (showDownloadDot) {
                                Box(
                                    modifier = Modifier
                                        .size(7.dp)
                                        .background(colors.gold, CircleShape),
                                )
                            }
                        }

                        Spacer(modifier = Modifier.height(3.dp))

                        Text(
                            text = dest.label,
                            color = contentColor,
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(
                                platformStyle = PlatformTextStyle(includeFontPadding = false),
                            ),
                            modifier = Modifier.padding(horizontal = 2.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun DapToastOverlay(
    toasts: List<ToastMessage>,
    onDismiss: (Long) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        for (toast in toasts) {
            val (accent: Color, icon: ImageVector) = when (toast.tone) {
                ToastTone.SUCCESS -> colors.emerald to Icons.Rounded.CheckCircle
                ToastTone.WARNING -> colors.amber to Icons.Rounded.Warning
                ToastTone.ERROR -> colors.danger to Icons.Rounded.ErrorOutline
                ToastTone.INFO -> colors.gold to Icons.Rounded.Info
            }

            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 44.dp)
                    .clickable { onDismiss(toast.id) },
                shape = RoundedCornerShape(9.dp),
                color = colors.elevated,
                border = BorderStroke(1.dp, accent.copy(alpha = 0.55f)),
                shadowElevation = 0.dp,
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp)
                        .padding(start = 11.dp, end = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = accent,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(8.dp))
                    Text(
                        text = toast.text,
                        color = colors.textPrimary,
                        fontSize = 12.sp,
                        lineHeight = 16.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 3,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .weight(1f)
                            .padding(vertical = 8.dp),
                    )
                    Spacer(modifier = Modifier.width(2.dp))
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(CircleShape)
                            .clickable { onDismiss(toast.id) },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭提示",
                            tint = colors.textMuted,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun UacHardwareVolumeHud(
    hud: UacVolumeHudState,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val span = (hud.maxDb - hud.minDb).takeIf { it > 0.01f } ?: 64f
    val ratio = if (hud.muted) 0f else ((hud.currentDb - hud.minDb) / span).coerceIn(0f, 1f)
    val dbLabel = if (hud.muted) {
        "已静音"
    } else {
        String.format(Locale.US, "%.1f dB", hud.currentDb)
    }

    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = colors.elevated,
        border = BorderStroke(1.dp, colors.gold.copy(alpha = 0.55f)),
        shadowElevation = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 9.dp),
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
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(
                        imageVector = if (hud.muted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                        contentDescription = null,
                        tint = if (hud.muted) colors.amber else colors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Text(
                        text = hud.deviceName.ifBlank { "外置解码硬件音量" },
                        color = colors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(modifier = Modifier.width(8.dp))
                Text(
                    text = dbLabel,
                    color = if (hud.muted) colors.amber else colors.gold,
                    fontSize = 13.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(4.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(colors.border),
            ) {
                if (ratio > 0f) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(ratio)
                            .fillMaxHeight()
                            .background(colors.gold),
                    )
                }
            }
        }
    }
}
