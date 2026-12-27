package net.cnhifi.hiresdap.ui.library

import android.graphics.Bitmap
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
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
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.rounded.PlaylistPlay
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Favorite
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.LinkOff
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Repeat
import androidx.compose.material.icons.rounded.RepeatOne
import androidx.compose.material.icons.rounded.SettingsRemote
import androidx.compose.material.icons.rounded.Shuffle
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.SwapHoriz
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import net.cnhifi.hiresdap.core.PdfBookletController
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.PcDiscoveredHost
import net.cnhifi.hiresdap.state.PcLibraryUiState
import net.cnhifi.hiresdap.state.PcRemoteAlbum
import net.cnhifi.hiresdap.state.PcRemoteNowPlaying
import net.cnhifi.hiresdap.state.PcRemotePlaylist
import net.cnhifi.hiresdap.state.PcRemoteTrack
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.DapTypography
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.io.File
import java.util.Locale
import kotlin.math.roundToInt

@Composable
fun PcHomeLibrarySubView(
    viewModel: AppViewModel,
    gridColumns: Int,
    bottomContentPadding: Dp,
) {
    val pcState by viewModel.pcLibraryState.collectAsStateWithLifecycle()
    var showConnectDialog by rememberSaveable { mutableStateOf(false) }
    var draftHost by rememberSaveable { mutableStateOf("") }
    var draftPort by rememberSaveable { mutableStateOf("28930") }
    var draftPin by rememberSaveable { mutableStateOf("") }
    var draftDeviceName by rememberSaveable { mutableStateOf("") }

    LaunchedEffect(Unit) {
        viewModel.autoReconnectOrDiscoverPcLibrary()
    }

    BackHandler(enabled = pcState.selectedAlbum != null) {
        viewModel.closePcAlbumDetail()
    }

    val selectedAlbum = pcState.selectedAlbum
    if (selectedAlbum != null) {
        PcAlbumDetailView(
            album = selectedAlbum,
            tracks = pcState.selectedAlbumTracks,
            loading = pcState.loadingDetail,
            downloading = pcState.downloadingAlbumId == selectedAlbum.id,
            downloadCompleted = pcState.downloadCompletedTracks,
            downloadTotal = pcState.downloadTotalTracks,
            downloadBytes = pcState.downloadBytes,
            remoteBusy = pcState.remoteSending,
            bottomContentPadding = bottomContentPadding,
            onBack = viewModel::closePcAlbumDetail,
            onPlayAlbum = { viewModel.playPcAlbum(selectedAlbum.id, null, 0) },
            onPlayOnPc = { viewModel.playPcAlbumOnPc(selectedAlbum.id, null, 0) },
            onPlayTrack = { idx, tr -> viewModel.playPcAlbum(selectedAlbum.id, tr.id, idx) },
            onDownloadAlbum = { viewModel.downloadPcAlbumToLocal(selectedAlbum.id) },
        )
    } else {
        PcLibraryOverview(
            pcState = pcState,
            gridColumns = gridColumns,
            bottomContentPadding = bottomContentPadding,
            onDiscover = viewModel::discoverPcLibraries,
            onOpenManualConnect = {
                draftHost = pcState.host.orEmpty()
                draftPort = pcState.httpPort.takeIf { it > 0 }?.toString() ?: "28930"
                draftPin = ""
                draftDeviceName = ""
                showConnectDialog = true
            },
            onSelectDiscoveredHost = { host ->
                draftHost = host.host
                draftPort = host.httpPort.toString()
                draftPin = ""
                draftDeviceName = host.deviceName
                showConnectDialog = true
            },
            onOpenRemote = viewModel::openPcRemoteSheet,
            onSyncFavorites = viewModel::syncFavoritesWithPc,
            onSyncPlaylists = viewModel::syncPlaylistsWithPc,
            onSyncJournal = viewModel::syncJournalWithPc,
            onHandoffFromPc = viewModel::handoffPlaybackFromPc,
            onHandoffToPc = viewModel::handoffPlaybackToPc,
            onPlayPlaylist = { plId, idx -> viewModel.playPcPlaylist(plId, idx) },
            onDisconnect = { viewModel.disconnectPcLibrary(forgetSaved = false) },
            onCancelUpload = viewModel::cancelPcAlbumUpload,
            onOpenAlbum = viewModel::openPcAlbumDetail,
        )
    }

    if (pcState.remoteSheetOpen && pcState.connected) {
        PcHiResRemoteSheet(
            pcState = pcState,
            onRefresh = { viewModel.refreshPcRemoteNowPlaying(silent = true) },
            onTransport = { action, pos, qIdx, loop ->
                viewModel.sendPcRemoteTransport(
                    action = action,
                    positionSecs = pos,
                    queueIndex = qIdx,
                    loopMode = loop,
                )
            },
            onHandoffFromPc = {
                viewModel.closePcRemoteSheet()
                viewModel.handoffPlaybackFromPc()
            },
            onFetchLyrics = viewModel::fetchPcRemoteLyrics,
            onFetchBooklet = viewModel::fetchPcRemoteBooklet,
            onDownloadBookletFile = viewModel::fetchPcRemoteBookletFile,
            onDismiss = viewModel::closePcRemoteSheet,
        )
    }

    if (showConnectDialog) {
        PcConnectPinDialog(
            host = draftHost,
            port = draftPort,
            pin = draftPin,
            deviceName = draftDeviceName,
            connecting = pcState.connecting,
            onHostChange = { draftHost = it },
            onPortChange = { draftPort = it },
            onPinChange = { draftPin = it.filter { ch -> ch.isDigit() }.take(8) },
            onDismiss = { showConnectDialog = false },
            onConfirm = {
                val portNum = draftPort.trim().toIntOrNull()?.coerceIn(1, 65535) ?: 28930
                viewModel.connectPcLibrary(
                    host = draftHost.trim(),
                    port = portNum,
                    pin = draftPin.trim(),
                    deviceName = draftDeviceName.takeIf { it.isNotBlank() },
                )
                showConnectDialog = false
            },
        )
    }
}

@Composable
private fun PcLibraryOverview(
    pcState: PcLibraryUiState,
    gridColumns: Int,
    bottomContentPadding: Dp,
    onDiscover: () -> Unit,
    onOpenManualConnect: () -> Unit,
    onSelectDiscoveredHost: (PcDiscoveredHost) -> Unit,
    onOpenRemote: () -> Unit,
    onSyncFavorites: () -> Unit,
    onSyncPlaylists: () -> Unit,
    onSyncJournal: () -> Unit,
    onHandoffFromPc: () -> Unit,
    onHandoffToPc: () -> Unit,
    onPlayPlaylist: (String, Int) -> Unit,
    onDisconnect: () -> Unit,
    onCancelUpload: () -> Unit,
    onOpenAlbum: (PcRemoteAlbum) -> Unit,
) {
    var activeSection by rememberSaveable { mutableStateOf("albums") }
    Column(modifier = Modifier.fillMaxSize()) {
        // Compact Two-Tier Connection Status Strip (Zero Narrow-Screen Truncation)
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            shape = RoundedCornerShape(10.dp),
            color = DapColors.surface,
            border = BorderStroke(
                0.75.dp,
                if (pcState.connected) DapColors.gold.copy(alpha = 0.45f) else DapColors.border,
            ),
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        imageVector = if (pcState.connected) Icons.Rounded.Wifi else Icons.Rounded.Computer,
                        contentDescription = null,
                        tint = if (pcState.connected) DapColors.gold else DapColors.textSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = if (pcState.connected) {
                                pcState.deviceName?.ifBlank { pcState.host } ?: "电脑家庭曲库"
                            } else {
                                "电脑家庭曲库"
                            },
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = if (pcState.connected) {
                                "${pcState.host}:${pcState.httpPort} · ${pcState.albums.size} 专辑 · ${pcState.trackCount} 首"
                            } else if (pcState.discovering) {
                                "正在扫描局域网电脑曲库..."
                            } else {
                                "同一 Wi-Fi 下免线直连电脑无损曲库"
                            },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }

                    if (pcState.connected) {
                        Surface(
                            onClick = onDisconnect,
                            modifier = Modifier.size(38.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = Icons.Rounded.LinkOff,
                                    contentDescription = "断开连接",
                                    tint = DapColors.textSecondary,
                                    modifier = Modifier.size(16.dp),
                                )
                            }
                        }
                    } else {
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            Surface(
                                onClick = onDiscover,
                                enabled = !pcState.discovering,
                                modifier = Modifier.heightIn(min = 36.dp),
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.elevated,
                                border = BorderStroke(0.75.dp, DapColors.border),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Refresh,
                                        contentDescription = null,
                                        tint = DapColors.textPrimary,
                                        modifier = Modifier.size(14.dp),
                                    )
                                    Text(
                                        text = "扫描",
                                        color = DapColors.textPrimary,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                    )
                                }
                            }
                            Surface(
                                onClick = onOpenManualConnect,
                                modifier = Modifier.heightIn(min = 36.dp),
                                shape = RoundedCornerShape(7.dp),
                                color = DapColors.gold,
                            ) {
                                Box(
                                    modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = "手动连接",
                                        color = DapColors.onGold,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                            }
                        }
                    }
                }

                if (pcState.connected) {
                    // Row 2: 4 Compact Tool Pills (Remote / Favorites / Playlists / Journal)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        PcCompactActionPill(
                            label = "无线遥控",
                            icon = Icons.Rounded.SettingsRemote,
                            accent = true,
                            enabled = true,
                            onClick = onOpenRemote,
                            modifier = Modifier.weight(1f),
                        )
                        PcCompactActionPill(
                            label = if (pcState.syncingFavorites) "同步中" else "收藏同步",
                            icon = Icons.Rounded.Favorite,
                            accent = false,
                            enabled = !pcState.syncingFavorites,
                            onClick = onSyncFavorites,
                            modifier = Modifier.weight(1f),
                        )
                        PcCompactActionPill(
                            label = if (pcState.syncingPlaylists) "同步中" else "歌单同步",
                            icon = Icons.AutoMirrored.Rounded.PlaylistPlay,
                            accent = false,
                            enabled = !pcState.syncingPlaylists,
                            onClick = onSyncPlaylists,
                            modifier = Modifier.weight(1f),
                        )
                        PcCompactActionPill(
                            label = if (pcState.syncingJournal) "同步中" else "典藏日志",
                            icon = Icons.Rounded.History,
                            accent = false,
                            enabled = !pcState.syncingJournal,
                            onClick = onSyncJournal,
                            modifier = Modifier.weight(1f),
                        )
                    }

                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    // Row 3: Dual Handoff Buttons
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Surface(
                            onClick = onHandoffFromPc,
                            enabled = !pcState.handoffBusy,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 38.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = DapColors.goldMuted,
                            border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 7.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.SwapHoriz,
                                    contentDescription = null,
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = "接力电脑当前播放",
                                    color = DapColors.gold,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        Surface(
                            onClick = onHandoffToPc,
                            enabled = !pcState.handoffBusy,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 38.dp),
                            shape = RoundedCornerShape(7.dp),
                            color = DapColors.elevated,
                            border = BorderStroke(0.75.dp, DapColors.border),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 7.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterHorizontally),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Computer,
                                    contentDescription = null,
                                    tint = DapColors.textPrimary,
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = "推送至电脑续播",
                                    color = DapColors.textPrimary,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }

                    // Reverse Wireless Archival (DAP -> PC) Live Progress Card
                    val up = pcState.uploadProgress
                    if (up != null) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            verticalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(
                                    text = if (up.running) {
                                        "归档回传至电脑 · ${up.albumTitle.ifBlank { "本机专辑" }}"
                                    } else if (up.cancelled) {
                                        "已取消回传 · ${up.albumTitle}"
                                    } else {
                                        "回传完成 · ${up.albumTitle}"
                                    },
                                    color = if (up.running) DapColors.gold else DapColors.emerald,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f),
                                )
                                Spacer(modifier = Modifier.width(6.dp))
                                Text(
                                    text = "${up.uploadedFiles}/${up.totalFiles} · 跳过 ${up.skippedFiles}",
                                    color = DapColors.textSecondary,
                                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                )
                            }
                            if (up.running) {
                                val frac = if (up.totalBytes > 0L) {
                                    (up.uploadedBytes.toFloat() / up.totalBytes.toFloat()).coerceIn(0f, 1f)
                                } else if (up.totalFiles > 0) {
                                    (up.uploadedFiles.toFloat() / up.totalFiles.toFloat()).coerceIn(0f, 1f)
                                } else {
                                    0f
                                }
                                LinearProgressIndicator(
                                    progress = { frac },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(4.dp)
                                        .clip(RoundedCornerShape(2.dp)),
                                    color = DapColors.gold,
                                    trackColor = DapColors.elevated,
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = up.currentFile.ifBlank { "正在比对差异清单..." },
                                        color = DapColors.textMuted,
                                        fontSize = 11.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f),
                                    )
                                    Surface(
                                        onClick = onCancelUpload,
                                        modifier = Modifier.heightIn(min = 32.dp),
                                        shape = RoundedCornerShape(6.dp),
                                        color = DapColors.elevated,
                                        border = BorderStroke(0.75.dp, DapColors.border),
                                    ) {
                                        Box(
                                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                                            contentAlignment = Alignment.Center,
                                        ) {
                                            Text("取消", color = DapColors.amber, fontSize = 11.sp)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if (!pcState.error.isNullOrBlank()) {
                    Text(
                        text = pcState.error,
                        color = DapColors.amber,
                        fontSize = 11.sp,
                        lineHeight = 16.sp,
                    )
                }

                if (!pcState.connected && pcState.discoveredHosts.isNotEmpty()) {
                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        pcState.discoveredHosts.forEach { host ->
                            Surface(
                                onClick = { onSelectDiscoveredHost(host) },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 44.dp),
                                shape = RoundedCornerShape(8.dp),
                                color = DapColors.elevated,
                                border = BorderStroke(0.75.dp, DapColors.border),
                            ) {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(horizontal = 10.dp, vertical = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(
                                            text = host.deviceName.ifBlank { host.host },
                                            color = DapColors.textPrimary,
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        Text(
                                            text = "${host.host}:${host.httpPort}",
                                            color = DapColors.textSecondary,
                                            fontSize = 11.sp,
                                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                        )
                                    }
                                    Text(
                                        text = "配对连接",
                                        color = DapColors.gold,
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

        if (pcState.connecting) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
                contentAlignment = Alignment.Center,
            ) {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(24.dp),
                        color = DapColors.gold,
                        strokeWidth = 2.dp,
                    )
                    Text("正在读取电脑曲库...", color = DapColors.textSecondary, fontSize = 12.sp)
                }
            }
        } else if (!pcState.connected) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .padding(horizontal = 24.dp),
                contentAlignment = Alignment.Center,
            ) {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "未连接电脑曲库",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "在桌面端开启家庭局域网曲库后，点击「扫描」或输入 IP 与 4 位配对码即可无线播放与离线缓存",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        lineHeight = 18.sp,
                    )
                }
            }
        } else {
            if (pcState.playlists.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    val albSel = activeSection != "playlists"
                    Surface(
                        onClick = { activeSection = "albums" },
                        modifier = Modifier.heightIn(min = 36.dp),
                        shape = RoundedCornerShape(7.dp),
                        color = if (albSel) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (albSel) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "专辑 (${pcState.albums.size})",
                                color = if (albSel) DapColors.gold else DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = if (albSel) FontWeight.SemiBold else FontWeight.Medium,
                                style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                            )
                        }
                    }
                    Surface(
                        onClick = { activeSection = "playlists" },
                        modifier = Modifier.heightIn(min = 36.dp),
                        shape = RoundedCornerShape(7.dp),
                        color = if (!albSel) DapColors.goldMuted else DapColors.surface,
                        border = BorderStroke(
                            0.75.dp,
                            if (!albSel) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "歌单 (${pcState.playlists.size})",
                                color = if (!albSel) DapColors.gold else DapColors.textSecondary,
                                fontSize = 12.sp,
                                fontWeight = if (!albSel) FontWeight.SemiBold else FontWeight.Medium,
                                style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                            )
                        }
                    }
                }
            }

            if (activeSection == "playlists" && pcState.playlists.isNotEmpty()) {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    contentPadding = PaddingValues(
                        start = 12.dp,
                        end = 12.dp,
                        top = 4.dp,
                        bottom = bottomContentPadding + 16.dp,
                    ),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    itemsIndexed(
                        items = pcState.playlists,
                        key = { idx, pl -> "pc_pl_${pl.id}_$idx" },
                        contentType = { _, _ -> "pc_playlist_card" },
                    ) { _, pl ->
                        PcRemotePlaylistCard(
                            playlist = pl,
                            onPlay = { onPlayPlaylist(pl.id, 0) },
                        )
                    }
                }
            } else {
            LazyVerticalGrid(
                columns = GridCells.Fixed(gridColumns.coerceIn(2, 3)),
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
                contentPadding = PaddingValues(
                    start = 12.dp,
                    end = 12.dp,
                    top = 4.dp,
                    bottom = bottomContentPadding + 16.dp,
                ),
                verticalArrangement = Arrangement.spacedBy(10.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(
                    items = pcState.albums,
                    key = { "pc_alb_${it.id}" },
                    contentType = { "pc_album_card" },
                ) { album ->
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { onOpenAlbum(album) },
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .aspectRatio(1f)
                                .clip(RoundedCornerShape(8.dp))
                                .background(DapColors.surface),
                        ) {
                            AlbumThumbImage(
                                pathOrUrl = album.coverUrl,
                                sizeDp = 180.dp,
                                cornerRadius = 8.dp,
                                contentDescription = album.title,
                                modifier = Modifier.fillMaxSize(),
                            )
                        }
                        Text(
                            text = album.title.ifBlank { album.folderName },
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = album.artist.ifBlank { "未知音乐家" },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (album.formatSpec.isNotBlank()) {
                            Text(
                                text = album.formatSpec,
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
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
private fun PcCompactActionPill(
    label: String,
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    accent: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.heightIn(min = 36.dp),
        shape = RoundedCornerShape(7.dp),
        color = if (accent) DapColors.goldMuted else DapColors.elevated,
        border = BorderStroke(
            0.75.dp,
            if (accent) DapColors.gold.copy(alpha = 0.5f) else DapColors.border,
        ),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 4.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterHorizontally),
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = DapColors.gold,
                modifier = Modifier.size(13.dp),
            )
            Text(
                text = label,
                color = if (accent) DapColors.gold else DapColors.textPrimary,
                fontSize = 11.sp,
                fontWeight = if (accent) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun PcRemotePlaylistCard(
    playlist: PcRemotePlaylist,
    onPlay: () -> Unit,
) {
    Surface(
        onClick = onPlay,
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp),
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.border),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(DapColors.goldMuted),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.PlaylistPlay,
                    contentDescription = null,
                    tint = DapColors.gold,
                    modifier = Modifier.size(18.dp),
                )
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = playlist.name,
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = "${playlist.trackCount} 首曲目 · 无线直连或本地匹配播放",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Icon(
                imageVector = Icons.Rounded.PlayArrow,
                contentDescription = "播放歌单",
                tint = DapColors.gold,
                modifier = Modifier.size(20.dp),
            )
        }
    }
}

@Composable
private fun PcAlbumDetailView(
    album: PcRemoteAlbum,
    tracks: List<PcRemoteTrack>,
    loading: Boolean,
    downloading: Boolean,
    downloadCompleted: Int,
    downloadTotal: Int,
    downloadBytes: Long,
    remoteBusy: Boolean,
    bottomContentPadding: Dp,
    onBack: () -> Unit,
    onPlayAlbum: () -> Unit,
    onPlayOnPc: () -> Unit,
    onPlayTrack: (Int, PcRemoteTrack) -> Unit,
    onDownloadAlbum: () -> Unit,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        // Back Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 44.dp)
                .background(DapColors.surface)
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onBack),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = "返回电脑曲库",
                    tint = DapColors.textPrimary,
                    modifier = Modifier.size(20.dp),
                )
            }
            Text(
                text = album.title.ifBlank { album.folderName },
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 12.dp),
            )
        }
        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

        LazyColumn(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            contentPadding = PaddingValues(
                start = 12.dp,
                end = 12.dp,
                top = 12.dp,
                bottom = bottomContentPadding + 16.dp,
            ),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            item(key = "pc_album_header") {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        AlbumThumbImage(
                            pathOrUrl = album.coverUrl,
                            sizeDp = 96.dp,
                            cornerRadius = 9.dp,
                            contentDescription = album.title,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                text = album.title.ifBlank { album.folderName },
                                color = DapColors.textPrimary,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = album.artist.ifBlank { "未知音乐家" },
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = listOfNotNull(
                                    album.formatSpec.takeIf { it.isNotBlank() },
                                    "${tracks.size.coerceAtLeast(album.trackCount)} 首",
                                ).joinToString(" · "),
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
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
                            onClick = onPlayAlbum,
                            enabled = tracks.isNotEmpty(),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.gold,
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.PlayArrow,
                                    contentDescription = null,
                                    tint = DapColors.onGold,
                                    modifier = Modifier.size(18.dp),
                                )
                                Spacer(Modifier.width(4.dp))
                                Text(
                                    text = "无线播放",
                                    color = DapColors.onGold,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                )
                            }
                        }

                        Surface(
                            onClick = onPlayOnPc,
                            enabled = tracks.isNotEmpty() && !remoteBusy,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp),
                            shape = RoundedCornerShape(9.dp),
                            color = DapColors.goldMuted,
                            border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.5f)),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.SettingsRemote,
                                    contentDescription = null,
                                    tint = DapColors.gold,
                                    modifier = Modifier.size(16.dp),
                                )
                                Spacer(Modifier.width(4.dp))
                                Text(
                                    text = "在电脑端播放",
                                    color = DapColors.gold,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                )
                            }
                        }
                    }

                    Surface(
                        onClick = onDownloadAlbum,
                        enabled = tracks.isNotEmpty() && !downloading,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 40.dp),
                        shape = RoundedCornerShape(9.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Download,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(Modifier.width(5.dp))
                            Text(
                                text = if (downloading) {
                                    "离线缓存中 $downloadCompleted/$downloadTotal"
                                } else {
                                    "下载整专至本机"
                                },
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                            )
                        }
                    }

                    if (downloading) {
                        val frac = if (downloadTotal > 0) {
                            (downloadCompleted.toFloat() / downloadTotal.toFloat()).coerceIn(0f, 1f)
                        } else {
                            0f
                        }
                        val mb = downloadBytes / (1024.0 * 1024.0)
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            LinearProgressIndicator(
                                progress = { frac },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(3.dp),
                                color = DapColors.gold,
                                trackColor = DapColors.elevated,
                            )
                            Text(
                                text = String.format(
                                    Locale.US,
                                    "已写入 %.1f MB · %d / %d 首",
                                    mb,
                                    downloadCompleted,
                                    downloadTotal,
                                ),
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }
                    }

                    HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                }
            }

            if (loading) {
                item(key = "pc_tracks_loading") {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 28.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(24.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                    }
                }
            } else {
                val multiDisc = tracks.map { it.discNo }.distinct().size > 1
                itemsIndexed(
                    items = tracks,
                    key = { idx, tr -> "pc_tr_${tr.id}_$idx" },
                    contentType = { _, _ -> "pc_album_track_row" },
                ) { idx, tr ->
                    val showDiscHeader = multiDisc && (idx == 0 || tracks[idx - 1].discNo != tr.discNo)
                    if (showDiscHeader) {
                        Column {
                            if (idx > 0) {
                                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                            }
                            Text(
                                text = "Disc ${tr.discNo}",
                                color = DapColors.gold,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                style = DapTypography.tabularSpec.copy(fontSize = 12.sp),
                                modifier = Modifier.padding(top = 8.dp, bottom = 4.dp),
                            )
                        }
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { onPlayTrack(idx, tr) }
                            .padding(horizontal = 6.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text(
                            text = String.format(Locale.US, "%02d", if (tr.trackNo > 0) tr.trackNo else idx + 1),
                            color = DapColors.textMuted,
                            fontSize = 12.sp,
                            style = DapTypography.tabularClock.copy(fontSize = 12.sp),
                            modifier = Modifier.width(26.dp),
                        )
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = tr.title.ifBlank { tr.fileName },
                                color = DapColors.textPrimary,
                                fontSize = 13.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            val spec = remember(tr.format, tr.bitDepth, tr.sampleRate) {
                                buildPcTrackSpec(tr)
                            }
                            if (spec.isNotBlank()) {
                                Text(
                                    text = spec,
                                    color = DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        if (tr.durationSecs > 0.0) {
                            val durationText = remember(tr.durationSecs) {
                                formatDurationClock(tr.durationSecs)
                            }
                            Text(
                                text = durationText,
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun buildPcTrackSpec(tr: PcRemoteTrack): String {
    val parts = mutableListOf<String>()
    if (tr.format.isNotBlank()) parts += tr.format.uppercase(Locale.US)
    if (tr.bitDepth > 0 && tr.sampleRate > 0) {
        val khz = if (tr.sampleRate % 1000 == 0) {
            "${tr.sampleRate / 1000} kHz"
        } else {
            String.format(Locale.US, "%.1f kHz", tr.sampleRate / 1000.0)
        }
        parts += "${tr.bitDepth}-bit / $khz"
    }
    return parts.joinToString(" · ")
}

@Composable
private fun PcHiResRemoteSheet(
    pcState: PcLibraryUiState,
    onRefresh: () -> Unit,
    onTransport: (action: String, positionSecs: Double?, queueIndex: Int?, loopMode: String?) -> Unit,
    onHandoffFromPc: () -> Unit,
    onFetchLyrics: (String) -> Unit,
    onFetchBooklet: (String) -> Unit,
    onDownloadBookletFile: (albumId: String, index: Int, fileName: String) -> Unit,
    onDismiss: () -> Unit,
) {
    // Poll PC playback every 1.5s strictly while this sheet is visible; cancelled on dismiss.
    LaunchedEffect(pcState.connected) {
        while (pcState.connected) {
            delay(1500L)
            onRefresh()
        }
    }

    val remote: PcRemoteNowPlaying? = pcState.remoteNowPlaying
    val current = remote?.currentTrack
    val duration = (remote?.durationSecs ?: 0.0).coerceAtLeast(0.0)
    var dragging by remember { mutableStateOf(false) }
    var dragPos by remember { mutableFloatStateOf(0f) }
    val displayPos = if (dragging) dragPos.toDouble() else (remote?.positionSecs ?: 0.0)
    var activeTab by rememberSaveable { mutableStateOf("control") }

    // Lazy-fetch PC lyrics & booklet manifest strictly when the user opens those companion tabs.
    LaunchedEffect(activeTab, current?.id) {
        val tid = current?.id?.takeIf { it.isNotBlank() } ?: return@LaunchedEffect
        if (activeTab == "lyrics" && pcState.remoteLyrics?.trackId != tid && !pcState.remoteLyricsLoading) {
            onFetchLyrics(tid)
        }
    }
    LaunchedEffect(activeTab, current?.albumId) {
        val aid = current?.albumId?.takeIf { it.isNotBlank() } ?: return@LaunchedEffect
        if (activeTab == "booklet" && pcState.remoteBooklet?.albumId != aid && !pcState.remoteBookletLoading) {
            onFetchBooklet(aid)
        }
    }
    val maxDialogHeight = (LocalConfiguration.current.screenHeightDp.dp * 0.88f).coerceIn(420.dp, 680.dp)

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.94f)
                .heightIn(max = maxDialogHeight),
            shape = RoundedCornerShape(14.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
        ) {
            Column(
                modifier = Modifier.padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                // Header
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "遥控电脑播放",
                            color = DapColors.textPrimary,
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = remote?.deviceName?.ifBlank { pcState.deviceName }
                                ?: pcState.deviceName
                                ?: pcState.host.orEmpty(),
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        Box(
                            modifier = Modifier
                                .size(40.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .clickable(onClick = onRefresh),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Refresh,
                                contentDescription = "刷新",
                                tint = DapColors.textSecondary,
                                modifier = Modifier.size(18.dp),
                            )
                        }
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
                }

                // 3-Segment Couch Companion Switcher: 播控与队列 | 实时歌词 | 画册与日志
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    listOf(
                        "control" to "播控与队列",
                        "lyrics" to "实时歌词",
                        "booklet" to "画册与日志",
                    ).forEach { (key, label) ->
                        val selected = activeTab == key
                        Surface(
                            onClick = { activeTab = key },
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 38.dp),
                            shape = RoundedCornerShape(8.dp),
                            color = if (selected) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(
                                0.75.dp,
                                if (selected) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                            ),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Text(
                                    text = label,
                                    color = if (selected) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }

                HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)

                if (pcState.remoteLoading && remote == null) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(140.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(24.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                    }
                } else if (current == null) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 24.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = "电脑端当前未在播放",
                            color = DapColors.textPrimary,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                        )
                        Text(
                            text = pcState.remoteError ?: "可在电脑专辑详情点击「在电脑端播放」远程起播",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                } else if (activeTab == "lyrics") {
                    PcRemoteLyricsPane(
                        pcState = pcState,
                        currentTrack = current,
                        displayPosSecs = displayPos,
                        onSeekPc = { secs -> onTransport("seek", secs, null, null) },
                        onRetry = { if (current.id.isNotBlank()) onFetchLyrics(current.id) },
                    )
                } else if (activeTab == "booklet") {
                    PcRemoteBookletPane(
                        pcState = pcState,
                        albumId = current.albumId,
                        onDownloadBookletFile = onDownloadBookletFile,
                        onRetry = { if (current.albumId.isNotBlank()) onFetchBooklet(current.albumId) },
                    )
                } else {
                    // Now Playing Card
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        AlbumThumbImage(
                            pathOrUrl = remote.coverUrl ?: current.coverUrl,
                            sizeDp = 72.dp,
                            cornerRadius = 8.dp,
                            contentDescription = current.title,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Text(
                                text = current.title.ifBlank { current.fileName },
                                color = DapColors.textPrimary,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = listOf(current.artist, current.album)
                                    .filter { it.isNotBlank() }
                                    .joinToString(" · ")
                                    .ifBlank { "未知音乐家" },
                                color = DapColors.textSecondary,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            val specLine = remote.signalSummary.ifBlank { buildPcTrackSpec(current) }
                            if (specLine.isNotBlank()) {
                                Text(
                                    text = specLine,
                                    color = if (remote.bitPerfect) DapColors.gold else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    style = DapTypography.tabularSpec.copy(fontSize = 11.sp),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            val outputText = buildString {
                                if (remote.outputDevice.isNotBlank()) {
                                    append(remote.outputDevice)
                                    append(" · ")
                                }
                                append(if (remote.volumeLockedBitPerfect) "0.0 dB 直通锁定" else "硬件音量")
                            }
                            Text(
                                text = outputText,
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    // Progress Scrubber
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Slider(
                            value = if (duration > 0.0) {
                                (displayPos / duration).toFloat().coerceIn(0f, 1f)
                            } else {
                                0f
                            },
                            onValueChange = { frac ->
                                dragging = true
                                dragPos = (frac * duration.toFloat()).coerceIn(0f, duration.toFloat())
                            },
                            onValueChangeFinished = {
                                val target = dragPos.toDouble()
                                dragging = false
                                onTransport("seek", target, null, null)
                            },
                            enabled = duration > 0.5 && !pcState.remoteSending,
                            colors = SliderDefaults.colors(
                                thumbColor = DapColors.gold,
                                activeTrackColor = DapColors.gold,
                                inactiveTrackColor = DapColors.elevated,
                            ),
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = formatDurationClock(displayPos),
                                color = DapColors.textSecondary,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                            Text(
                                text = formatDurationClock(duration),
                                color = DapColors.textMuted,
                                fontSize = 11.sp,
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }
                    }

                    // Transport Controls
                    val nextLoop = when (remote.loopMode.lowercase(Locale.US)) {
                        "single", "one" -> "shuffle"
                        "shuffle" -> "list"
                        else -> "single"
                    }
                    val loopIcon = when (remote.loopMode.lowercase(Locale.US)) {
                        "single", "one" -> Icons.Rounded.RepeatOne
                        "shuffle" -> Icons.Rounded.Shuffle
                        else -> Icons.Rounded.Repeat
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceEvenly,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(enabled = !pcState.remoteSending) {
                                    onTransport("setLoopMode", null, null, nextLoop)
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = loopIcon,
                                contentDescription = "循环模式",
                                tint = DapColors.textSecondary,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(enabled = !pcState.remoteSending) {
                                    onTransport("prev", null, null, null)
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.SkipPrevious,
                                contentDescription = "上一曲",
                                tint = DapColors.textPrimary,
                                modifier = Modifier.size(24.dp),
                            )
                        }
                        Surface(
                            onClick = {
                                onTransport(if (remote.isPlaying) "pause" else "play", null, null, null)
                            },
                            enabled = !pcState.remoteSending,
                            modifier = Modifier.size(50.dp),
                            shape = RoundedCornerShape(25.dp),
                            color = DapColors.gold,
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = if (remote.isPlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                                    contentDescription = if (remote.isPlaying) "暂停" else "播放",
                                    tint = DapColors.onGold,
                                    modifier = Modifier.size(26.dp),
                                )
                            }
                        }
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(enabled = !pcState.remoteSending) {
                                    onTransport("next", null, null, null)
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.SkipNext,
                                contentDescription = "下一曲",
                                tint = DapColors.textPrimary,
                                modifier = Modifier.size(24.dp),
                            )
                        }
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(10.dp))
                                .clickable(enabled = !pcState.handoffBusy) { onHandoffFromPc() },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.SwapHoriz,
                                contentDescription = "拉回本机播放",
                                tint = DapColors.gold,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }

                    if (remote.queue.isNotEmpty()) {
                        HorizontalDivider(thickness = 0.5.dp, color = DapColors.borderSubtle)
                        Text(
                            text = "电脑播放队列 (${remote.queue.size})",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                        )
                        LazyColumn(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(max = 180.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            itemsIndexed(
                                items = remote.queue,
                                key = { idx, tr -> "pc_rem_q_${tr.id}_$idx" },
                                contentType = { _, _ -> "pc_remote_queue_row" },
                            ) { idx, tr ->
                                val active = idx == remote.queueIndex
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = 40.dp)
                                        .clip(RoundedCornerShape(7.dp))
                                        .background(if (active) DapColors.goldMuted else DapColors.surface)
                                        .clickable(enabled = !pcState.remoteSending) {
                                            onTransport("playQueueIndex", null, idx, null)
                                        }
                                        .padding(horizontal = 8.dp, vertical = 6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Text(
                                        text = String.format(Locale.US, "%02d", idx + 1),
                                        color = if (active) DapColors.gold else DapColors.textMuted,
                                        fontSize = 11.sp,
                                        style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                        modifier = Modifier.width(22.dp),
                                    )
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(
                                            text = tr.title.ifBlank { tr.fileName },
                                            color = if (active) DapColors.gold else DapColors.textPrimary,
                                            fontSize = 12.sp,
                                            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (tr.artist.isNotBlank()) {
                                            Text(
                                                text = tr.artist,
                                                color = DapColors.textSecondary,
                                                fontSize = 11.sp,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                            )
                                        }
                                    }
                                    if (tr.durationSecs > 0.0) {
                                        val durationText = remember(tr.durationSecs) {
                                            formatDurationClock(tr.durationSecs)
                                        }
                                        Text(
                                            text = durationText,
                                            color = DapColors.textMuted,
                                            fontSize = 11.sp,
                                            style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                if (!pcState.remoteError.isNullOrBlank()) {
                    Text(
                        text = pcState.remoteError,
                        color = DapColors.amber,
                        fontSize = 11.sp,
                    )
                }
            }
        }
    }
}

@Composable
private fun PcRemoteLyricsPane(
    pcState: PcLibraryUiState,
    currentTrack: PcRemoteTrack,
    displayPosSecs: Double,
    onSeekPc: (Double) -> Unit,
    onRetry: () -> Unit,
) {
    val lyrics = pcState.remoteLyrics
    val listState = rememberLazyListState()

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 240.dp, max = 420.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = currentTrack.title.ifBlank { currentTrack.fileName },
                    color = DapColors.textPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = listOf(currentTrack.artist, formatDurationClock(displayPosSecs))
                        .filter { it.isNotBlank() }
                        .joinToString(" · "),
                    color = DapColors.textSecondary,
                    style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (!lyrics?.lyricSource.isNullOrBlank()) {
                Text(
                    text = lyrics?.lyricSource.orEmpty(),
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                )
            }
        }

        when {
            pcState.remoteLyricsLoading && lyrics == null -> {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(220.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(24.dp),
                        color = DapColors.gold,
                        strokeWidth = 2.dp,
                    )
                }
            }

            lyrics != null && lyrics.syncedLyrics.isNotEmpty() -> {
                val effectivePos = displayPosSecs + (lyrics.lyricOffsetMs / 1000.0)
                val activeIdx = remember(lyrics.syncedLyrics, effectivePos) {
                    var found = 0
                    for (i in lyrics.syncedLyrics.indices) {
                        if (lyrics.syncedLyrics[i].timeSecs <= effectivePos + 0.15) {
                            found = i
                        } else {
                            break
                        }
                    }
                    found
                }
                LaunchedEffect(activeIdx) {
                    val target = (activeIdx - 2).coerceAtLeast(0)
                    runCatching { listState.animateScrollToItem(target) }
                }
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 360.dp),
                    contentPadding = PaddingValues(vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    itemsIndexed(
                        items = lyrics.syncedLyrics,
                        key = { idx, line -> "pc_lrc_${idx}_${line.timeSecs}" },
                        contentType = { _, _ -> "pc_remote_lyric_row" },
                    ) { idx, line ->
                        val isActive = idx == activeIdx
                        val parts = remember(line.text) {
                            line.text.split('\n').map { it.trim() }.filter { it.isNotEmpty() }
                        }
                        val primary = parts.firstOrNull().orEmpty()
                        val secondary = parts.drop(1).joinToString(" / ")
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(8.dp))
                                .background(if (isActive) DapColors.goldMuted else DapColors.surface)
                                .clickable { onSeekPc(line.timeSecs) }
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = primary.ifBlank { line.text },
                                color = if (isActive) DapColors.gold else DapColors.textPrimary,
                                fontSize = if (isActive) 13.sp else 12.sp,
                                fontWeight = if (isActive) FontWeight.SemiBold else FontWeight.Normal,
                                lineHeight = 18.sp,
                            )
                            if (secondary.isNotBlank()) {
                                Text(
                                    text = secondary,
                                    color = if (isActive) DapColors.gold.copy(alpha = 0.85f) else DapColors.textSecondary,
                                    fontSize = 11.sp,
                                    lineHeight = 16.sp,
                                )
                            }
                        }
                    }
                }
            }

            !lyrics?.plainLyrics.isNullOrBlank() -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 360.dp)
                        .verticalScroll(rememberScrollState())
                        .padding(vertical = 6.dp),
                ) {
                    Text(
                        text = lyrics?.plainLyrics.orEmpty(),
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        lineHeight = 20.sp,
                    )
                }
            }

            else -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 32.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "电脑端该曲目暂无同步或内嵌歌词",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                    )
                    Surface(
                        onClick = onRetry,
                        modifier = Modifier.heightIn(min = 38.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("重新拉取", color = DapColors.textPrimary, fontSize = 12.sp)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun PcRemoteBookletPane(
    pcState: PcLibraryUiState,
    albumId: String,
    onDownloadBookletFile: (albumId: String, index: Int, fileName: String) -> Unit,
    onRetry: () -> Unit,
) {
    val manifest = pcState.remoteBooklet
    var section by rememberSaveable(albumId) { mutableStateOf("pdf") }
    var selectedBookletIdx by rememberSaveable(albumId) { mutableIntStateOf(0) }
    var selectedLogIdx by rememberSaveable(albumId) { mutableIntStateOf(0) }

    val booklets = manifest?.booklets.orEmpty()
    val ripLogs = manifest?.ripLogs.orEmpty()

    LaunchedEffect(manifest?.albumId, booklets.size, ripLogs.size) {
        if (booklets.isEmpty() && ripLogs.isNotEmpty()) {
            section = "log"
        }
        val first = booklets.getOrNull(selectedBookletIdx) ?: booklets.firstOrNull()
        if (first != null &&
            manifest != null &&
            pcState.remoteBookletLocalPdfPath == null &&
            !pcState.remoteBookletPdfDownloading
        ) {
            onDownloadBookletFile(manifest.albumId, first.index, first.fileName)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 240.dp, max = 440.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (pcState.remoteBookletLoading && manifest == null) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(220.dp),
                contentAlignment = Alignment.Center,
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(24.dp),
                    color = DapColors.gold,
                    strokeWidth = 2.dp,
                )
            }
            return
        }

        if (booklets.isEmpty() && ripLogs.isEmpty()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 32.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "电脑端该专辑未附带数字画册或抓轨日志",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                )
                Surface(
                    onClick = onRetry,
                    modifier = Modifier.heightIn(min = 38.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.elevated,
                    border = BorderStroke(0.75.dp, DapColors.border),
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text("重新扫描", color = DapColors.textPrimary, fontSize = 12.sp)
                    }
                }
            }
            return
        }

        if (booklets.isNotEmpty() && ripLogs.isNotEmpty()) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                listOf(
                    "pdf" to "数字画册 (${booklets.size})",
                    "log" to "抓轨日志 (${ripLogs.size})",
                ).forEach { (k, label) ->
                    val active = section == k
                    Surface(
                        onClick = { section = k },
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
                                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                            )
                        }
                    }
                }
            }
        }

        if (section == "log" && ripLogs.isNotEmpty()) {
            if (ripLogs.size > 1) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    ripLogs.forEachIndexed { idx, log ->
                        val active = idx == selectedLogIdx
                        Surface(
                            onClick = { selectedLogIdx = idx },
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(0.75.dp, if (active) DapColors.gold else DapColors.border),
                        ) {
                            Text(
                                text = log.fileName,
                                color = if (active) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                            )
                        }
                    }
                }
            }
            val activeLog = ripLogs.getOrNull(selectedLogIdx) ?: ripLogs.first()
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 350.dp),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.bg,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Column(
                    modifier = Modifier
                        .verticalScroll(rememberScrollState())
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = "${activeLog.fileName} · ${activeLog.ripper}",
                        color = DapColors.gold,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = activeLog.content,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        lineHeight = 16.sp,
                    )
                }
            }
        } else if (booklets.isNotEmpty()) {
            if (booklets.size > 1) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    booklets.forEachIndexed { idx, bk ->
                        val active = idx == selectedBookletIdx
                        Surface(
                            onClick = {
                                selectedBookletIdx = idx
                                if (manifest != null) {
                                    onDownloadBookletFile(manifest.albumId, bk.index, bk.fileName)
                                }
                            },
                            shape = RoundedCornerShape(7.dp),
                            color = if (active) DapColors.goldMuted else DapColors.bg,
                            border = BorderStroke(0.75.dp, if (active) DapColors.gold else DapColors.border),
                        ) {
                            Text(
                                text = bk.fileName,
                                color = if (active) DapColors.gold else DapColors.textSecondary,
                                fontSize = 11.sp,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                            )
                        }
                    }
                }
            }

            val localPath = pcState.remoteBookletLocalPdfPath
            if (pcState.remoteBookletPdfDownloading) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(220.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(24.dp),
                            color = DapColors.gold,
                            strokeWidth = 2.dp,
                        )
                        Text(
                            text = "正在流式缓存电脑端数字画册...",
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                        )
                    }
                }
            } else if (!localPath.isNullOrBlank()) {
                PcStreamedPdfPreview(localPdfPath = localPath)
            } else {
                val activeBk = booklets.getOrNull(selectedBookletIdx) ?: booklets.first()
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(160.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        onClick = {
                            if (manifest != null) {
                                onDownloadBookletFile(manifest.albumId, activeBk.index, activeBk.fileName)
                            }
                        },
                        modifier = Modifier.heightIn(min = 44.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.gold,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = "加载 ${activeBk.fileName}",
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

@Composable
private fun PcStreamedPdfPreview(
    localPdfPath: String,
) {
    val controller = remember(localPdfPath) { PdfBookletController(File(localPdfPath)) }
    var pageCount by remember(localPdfPath) { mutableIntStateOf(0) }
    var pageIndex by remember(localPdfPath) { mutableIntStateOf(0) }
    var renderedBitmap by remember(localPdfPath) { mutableStateOf<Bitmap?>(null) }
    val density = LocalDensity.current
    val targetWidthPx = with(density) {
        (LocalConfiguration.current.screenWidthDp.dp * 0.88f).toPx().roundToInt().coerceIn(540, 1440)
    }

    DisposableEffect(controller) {
        onDispose { controller.close() }
    }
    LaunchedEffect(controller) {
        pageCount = controller.open()
    }
    LaunchedEffect(controller, pageCount, pageIndex) {
        if (pageCount > 0) {
            renderedBitmap = controller.renderPage(pageIndex.coerceIn(0, pageCount - 1), targetWidthPx)
        }
    }

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Surface(
                onClick = { if (pageIndex > 0) pageIndex -= 1 },
                enabled = pageIndex > 0,
                modifier = Modifier.size(38.dp),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.KeyboardArrowLeft,
                        contentDescription = "上一页",
                        tint = if (pageIndex > 0) DapColors.textPrimary else DapColors.textMuted,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
            Text(
                text = if (pageCount > 0) "第 ${pageIndex + 1} / $pageCount 页" else "读取 PDF 中...",
                color = DapColors.textSecondary,
                style = DapTypography.tabularClock.copy(fontSize = 11.sp),
                textAlign = TextAlign.Center,
            )
            Surface(
                onClick = { if (pageIndex + 1 < pageCount) pageIndex += 1 },
                enabled = pageIndex + 1 < pageCount,
                modifier = Modifier.size(38.dp),
                shape = RoundedCornerShape(8.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                        contentDescription = "下一页",
                        tint = if (pageIndex + 1 < pageCount) DapColors.textPrimary else DapColors.textMuted,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }

        val bmp = renderedBitmap
        if (bmp != null && !bmp.isRecycled) {
            Image(
                bitmap = bmp.asImageBitmap(),
                contentDescription = "数字画册第 ${pageIndex + 1} 页",
                contentScale = ContentScale.Fit,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 200.dp, max = 330.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(DapColors.bg),
            )
        } else {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(220.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(DapColors.bg),
                contentAlignment = Alignment.Center,
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(22.dp),
                    color = DapColors.gold,
                    strokeWidth = 2.dp,
                )
            }
        }
    }
}

@Composable
private fun PcConnectPinDialog(
    host: String,
    port: String,
    pin: String,
    deviceName: String,
    connecting: Boolean,
    onHostChange: (String) -> Unit,
    onPortChange: (String) -> Unit,
    onPinChange: (String) -> Unit,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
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
                modifier = Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = if (deviceName.isNotBlank()) "连接 $deviceName" else "连接电脑家庭曲库",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Box(
                        modifier = Modifier
                            .size(44.dp)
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

                val fieldColors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = DapColors.gold,
                    unfocusedBorderColor = DapColors.border,
                    focusedTextColor = DapColors.textPrimary,
                    unfocusedTextColor = DapColors.textPrimary,
                    focusedLabelColor = DapColors.gold,
                    unfocusedLabelColor = DapColors.textSecondary,
                    cursorColor = DapColors.gold,
                )

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = host,
                        onValueChange = onHostChange,
                        label = { Text("电脑 IP 地址", fontSize = 12.sp) },
                        placeholder = { Text("192.168.1.100", fontSize = 12.sp) },
                        singleLine = true,
                        colors = fieldColors,
                        modifier = Modifier.weight(2f),
                    )
                    OutlinedTextField(
                        value = port,
                        onValueChange = { onPortChange(it.filter { ch -> ch.isDigit() }.take(5)) },
                        label = { Text("端口", fontSize = 12.sp) },
                        singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        colors = fieldColors,
                        modifier = Modifier.weight(1f),
                    )
                }

                OutlinedTextField(
                    value = pin,
                    onValueChange = onPinChange,
                    label = { Text("4 位配对 PIN 码", fontSize = 12.sp) },
                    placeholder = { Text("请输入桌面端显示的配对码", fontSize = 12.sp) },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    colors = fieldColors,
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        onClick = onDismiss,
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 68.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 16.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("取消", color = DapColors.textPrimary, fontSize = 12.sp)
                        }
                    }
                    Spacer(Modifier.width(8.dp))
                    Surface(
                        onClick = onConfirm,
                        enabled = !connecting && host.isNotBlank() && pin.isNotBlank(),
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 84.dp),
                        shape = RoundedCornerShape(8.dp),
                        color = DapColors.gold,
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 18.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = if (connecting) "连接中..." else "连接",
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
