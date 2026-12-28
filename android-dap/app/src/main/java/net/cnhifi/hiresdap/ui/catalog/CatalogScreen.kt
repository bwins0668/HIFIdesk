package net.cnhifi.hiresdap.ui.catalog

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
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
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyGridState
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Album
import androidx.compose.material.icons.rounded.CalendarToday
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.Inventory2
import androidx.compose.material.icons.rounded.Language
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Person
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import net.cnhifi.hiresdap.state.AlbumCard
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.ArtistSummary
import net.cnhifi.hiresdap.state.AuthWebViewMode
import net.cnhifi.hiresdap.state.CatalogSection
import net.cnhifi.hiresdap.state.CatalogUiState
import net.cnhifi.hiresdap.state.FilterGroup
import net.cnhifi.hiresdap.state.LabelCard
import net.cnhifi.hiresdap.state.OwnedAlbumDigest
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.AudioFormatBadge
import net.cnhifi.hiresdap.ui.components.BadgeTone
import net.cnhifi.hiresdap.ui.components.SpecBadgePill
import net.cnhifi.hiresdap.ui.components.splitFilterLabelAndCount
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.roundToInt

private val CATALOG_TABS: List<Pair<CatalogSection, String>> = listOf(
    CatalogSection.Home to "首页",
    CatalogSection.Hires to "Hi-Res",
    CatalogSection.Class to "DSD & WAV",
    CatalogSection.Chanpai to "厂牌",
    CatalogSection.Latest to "上新",
)

private enum class CollectorFilter(val shortLabel: String) {
    ALL("馆藏:全部"),
    HIDE_OWNED("未入库"),
    UPGRADE_ONLY("可洗版");

    fun next(): CollectorFilter = when (this) {
        ALL -> HIDE_OWNED
        HIDE_OWNED -> UPGRADE_ONLY
        UPGRADE_ONLY -> ALL
    }
}

private const val MAX_SAVED_SCROLL_POSITIONS = 16
private val SCROLL_ACTION_BAR_HEIGHT = 46.dp

private val BRACKET_SPEC_RE = Regex(
    "\\s*[(\\[【（][^)\\]】）]*(?:dsd\\s*\\d*|sacd|shm(?:-?cd)?|uhqcd|hqcd|xrcd|k2hd|mqa|flac|wav|aiff|alac|ape|iso|dsf|dff|hi-?res|hires|lossless|remaster(?:ed)?|master(?:ed)?|deluxe|bonus|edition|母带|无损|首版|头版|港版|日版|台版|美版|欧版|典藏版|限定版|豪华版|重制版|复刻版|bit|khz|mhz)[^)\\]】）]*[)\\]】）]",
    RegexOption.IGNORE_CASE,
)

private val PCM_PAIR_RE = Regex(
    "(?<![\\d.])(16|24|32)\\s*(?:bit)?\\s*[/\\-_\\s]\\s*(384|352\\.8|352|192|176\\.4|176|96|88\\.2|88|48|44\\.1|44)(?:\\s*k(?:hz)?)?(?![\\d.])",
    RegexOption.IGNORE_CASE,
)
private val KHZ_RE = Regex("(?<![\\d.])(384|352\\.8|352|192|176\\.4|176|96|88\\.2|88)\\s*k(?:hz)?\\b", RegexOption.IGNORE_CASE)
private val BIT_24_SPEC_RE = Regex(
    "(?<![\\d.])24\\s*(?:bit|位|b\\b|[/\\-_,]\\s*(?:44|48|88|96|176|192|352|384))",
    RegexOption.IGNORE_CASE,
)
private val ARTIST_TITLE_SPLIT_RE = Regex("^(.{1,48}?)\\s*[-—–－]\\s*(《.+》|.+)$")
private val YEAR_4_DIGIT_RE = Regex("^(?:19|20)\\d{2}$")

private val TRAD_TO_SIMP_MAP: Map<Char, Char> = mapOf(
    '陳' to '陈', '張' to '张', '鄭' to '郑', '鄧' to '邓', '譚' to '谭',
    '劉' to '刘', '黃' to '黄', '謝' to '谢', '楊' to '杨', '吳' to '吴',
    '羅' to '罗', '孫' to '孙', '葉' to '叶', '蘇' to '苏', '盧' to '卢',
    '華' to '华', '國' to '国', '樂' to '乐', '愛' to '爱', '夢' to '梦',
    '戀' to '恋', '粵' to '粤', '語' to '语', '廣' to '广', '東' to '东',
    '選' to '选', '輯' to '辑', '專' to '专', '復' to '复', '聲' to '声',
    '響' to '响', '錄' to '录', '紀' to '纪', '傳' to '传', '說' to '说',
    '風' to '风', '雲' to '云', '電' to '电', '頭' to '头', '鳳' to '凤',
    '飛' to '飞', '麗' to '丽', '輝' to '辉', '傑' to '杰', '學' to '学',
    '慶' to '庆', '藝' to '艺', '藍' to '蓝', '紅' to '红', '綠' to '绿',
    '歲' to '岁', '雙' to '双', '壓' to '压', '縮' to '缩', '無' to '无',
    '損' to '损', '現' to '现', '場' to '场', '會' to '会', '聽' to '听',
    '見' to '见', '過' to '过', '變' to '变', '讓' to '让', '給' to '给',
    '與' to '与', '為' to '为', '爲' to '为', '來' to '来', '歸' to '归',
    '離' to '离', '開' to '开', '關' to '关', '門' to '门', '問' to '问',
    '間' to '间', '時' to '时', '長' to '长', '進' to '进', '動' to '动',
    '點' to '点', '經' to '经', '結' to '结', '體' to '体', '實' to '实',
    '總' to '总', '萬' to '万', '億' to '亿', '趙' to '赵', '錢' to '钱',
    '周' to '周', '馮' to '冯', '蔣' to '蒋', '沈' to '沈', '韓' to '韩',
    '許' to '许', '呂' to '吕', '施' to '施', '馬' to '马', '鍾' to '钟',
    '陸' to '陆', '梁' to '梁', '蕭' to '萧', '蔡' to '蔡', '賈' to '贾',
    '鄒' to '邹', '閻' to '阎', '潘' to '潘', '戴' to '戴', '夏' to '夏',
    '韻' to '韵', '調' to '调', '曲' to '曲', '歌' to '歌', '單' to '单',
    '軌' to '轨', '盤' to '盘', '發' to '发', '燒' to '烧', '純' to '纯',
    '淨' to '净', '光' to '光', '黑' to '黑', '膠' to '胶',
    '齊' to '齐', '靈' to '灵', '寶' to '宝', '島' to '岛', '臺' to '台',
    '灣' to '湾', '港' to '港', '書' to '书', '畫' to '画', '詩' to '诗',
    '寫' to '写', '真' to '真', '影' to '影', '歷' to '历', '史' to '史',
    '帶' to '带', '樣' to '样', '獨' to '独', '家' to '家', '隱' to '隐',
    '藏' to '藏', '製' to '制', '終' to '终', '極' to '极', '標' to '标',
    '準' to '准', '裝' to '装', '限' to '限', '號' to '号', '碼' to '码',
    '親' to '亲', '簽' to '签', '千' to '千', '後' to '后',
    '裏' to '里', '裡' to '里', '舊' to '旧', '新' to '新', '淚' to '泪',
    '燈' to '灯', '車' to '车', '遠' to '远', '近' to '近', '溫' to '温',
    '暖' to '暖', '靜' to '静', '夜' to '夜', '月' to '月', '陽' to '阳',
    '鳥' to '鸟', '魚' to '鱼', '龍' to '龙', '鶴' to '鹤',
)

private fun putBoundedScrollPosition(
    map: MutableMap<String, Pair<Int, Int>>,
    key: String,
    value: Pair<Int, Int>,
) {
    map.remove(key)
    map[key] = value
    while (map.size > MAX_SAVED_SCROLL_POSITIONS) {
        val oldestKey = map.keys.firstOrNull() ?: break
        map.remove(oldestKey)
    }
}

private val SCROLL_MAP_SAVER: androidx.compose.runtime.saveable.Saver<MutableMap<String, Pair<Int, Int>>, ArrayList<String>> =
    androidx.compose.runtime.saveable.Saver(
        save = { map ->
            val entries = if (map.size > MAX_SAVED_SCROLL_POSITIONS) {
                map.entries.drop(map.size - MAX_SAVED_SCROLL_POSITIONS)
            } else {
                map.entries.toList()
            }
            ArrayList<String>(entries.size).apply {
                for ((k, v) in entries) {
                    add("$k\t${v.first}\t${v.second}")
                }
            }
        },
        restore = { list ->
            val trimmed = if (list.size > MAX_SAVED_SCROLL_POSITIONS) {
                list.subList(list.size - MAX_SAVED_SCROLL_POSITIONS, list.size)
            } else {
                list
            }
            val out = LinkedHashMap<String, Pair<Int, Int>>(trimmed.size)
            for (row in trimmed) {
                val parts = row.split('\t')
                if (parts.size == 3) {
                    val idx = parts[1].toIntOrNull() ?: 0
                    val off = parts[2].toIntOrNull() ?: 0
                    putBoundedScrollPosition(out, parts[0], idx to off)
                }
            }
            out
        },
    )

internal data class LocalMatchBadgeInfo(
    val owned: Boolean,
    val upgradeable: Boolean,
)

@Immutable
internal data class LocalOwnedEntry(
    val maxScore: Int,
    val bestDigest: OwnedAlbumDigest,
)

@Immutable
internal data class LocalOwnedLookupIndex(
    val byKey: Map<String, LocalOwnedEntry> = emptyMap(),
    val byAlbumId: Map<String, LocalOwnedEntry> = emptyMap(),
) {
    fun isEmpty(): Boolean = byKey.isEmpty() && byAlbumId.isEmpty()
}

private data class CoverAudioSpec(
    val format: String,
    val sampleRate: Int,
    val bitDepth: Int,
)

private data class CatalogAlbumEntry(
    val album: AlbumCard,
    val localBadge: LocalMatchBadgeInfo,
)

private data class CatalogLatestGroupEntry(
    val date: String,
    val summary: String,
    val items: List<CatalogAlbumEntry>,
)

private data class AnnotatedCatalogSnapshot(
    val latestGroups: List<CatalogLatestGroupEntry>,
    val flatItems: List<CatalogAlbumEntry>,
    val loadedCount: Int,
    val ownedCount: Int,
    val upgradeableCount: Int,
)

/**
 * Online Hi-Res Catalog screen tailored for 375x667dp (750x1334 @ 2x) DAP displays.
 *
 * - Adreno 610 60 FPS strictly opaque surfaces (zero blur / offscreen render passes).
 * - Pinned 44.dp section tab strip + 46.dp scroll-away unified Search / Filter / Collector bar
 *   (`NestedScrollConnection` + layout-phase offset so scrolling incurs zero recomposition).
 * - Default-collapsed semantic filters (`filterExpanded = false`), live `ownedAlbumDigests`
 *   ownership sync (0ms stale badge clearance after local delete), and max 2 dark-scrim cover badges.
 * - Bounded 16-entry LRU scroll restoration map + explicit `contentType` on every lazy container.
 */
@Composable
fun CatalogScreen(
    viewModel: AppViewModel,
    modifier: Modifier = Modifier,
    includeDetailSheet: Boolean = false,
    bottomContentPadding: Dp = 20.dp,
) {
    val focusManager = LocalFocusManager.current
    val density = LocalDensity.current
    val snapScope = rememberCoroutineScope()

    val catalogState by viewModel.catalogState.collectAsStateWithLifecycle()
    val uiPrefs by viewModel.uiPrefs.collectAsStateWithLifecycle()
    val ownedDigests by viewModel.ownedAlbumDigests.collectAsStateWithLifecycle()
    val siteAuth by remember(viewModel) {
        viewModel.settingsState.map { it.siteAuth }.distinctUntilChanged()
    }.collectAsStateWithLifecycle(initialValue = viewModel.settingsState.value.siteAuth)

    // Track once ownedAlbumDigests has loaded (persisted across tab switches via rememberSaveable)
    // so deleting even the last local album keeps liveLookup authoritative and clears badges in 0ms.
    var ownedDigestsSynced by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(ownedDigests) {
        if (ownedDigests.isNotEmpty() && !ownedDigestsSynced) {
            ownedDigestsSynced = true
        }
    }
    LaunchedEffect(viewModel) {
        viewModel.ownedAlbumDigests.drop(1).collect {
            ownedDigestsSynced = true
        }
    }
    val liveOwnershipAuthoritative = ownedDigestsSynced || ownedDigests.isNotEmpty()

    var searchInput by rememberSaveable { mutableStateOf(catalogState.searchQuery) }
    var searchFocused by remember { mutableStateOf(false) }
    var showDirectLoginDialog by remember { mutableStateOf(false) }
    var siteAuthOnDialogOpen by remember { mutableStateOf(siteAuth) }

    val openDirectLoginDialog: () -> Unit = {
        siteAuthOnDialogOpen = siteAuth
        showDirectLoginDialog = true
    }

    // Keep SiteDirectLoginDialog open on login failure; auto-dismiss strictly once siteAuth.loggedIn becomes true
    LaunchedEffect(siteAuth, showDirectLoginDialog) {
        if (showDirectLoginDialog &&
            siteAuth.loggedIn &&
            (!siteAuthOnDialogOpen.loggedIn || siteAuth != siteAuthOnDialogOpen)
        ) {
            showDirectLoginDialog = false
        }
    }

    // Dedicated LazyGridStates so each section & Chanpai overview preserves exact scroll position on return
    val albumGridState = rememberLazyGridState()
    val chanpaiLabelGridState = rememberLazyGridState()
    var savedChanpaiIndex by rememberSaveable { mutableIntStateOf(0) }
    var savedChanpaiOffset by rememberSaveable { mutableIntStateOf(0) }
    val sectionScrollPositions = rememberSaveable(saver = SCROLL_MAP_SAVER) {
        LinkedHashMap<String, Pair<Int, Int>>()
    }
    var lastSectionScrollKey by rememberSaveable { mutableStateOf("") }
    var restoredScrollKey by rememberSaveable { mutableStateOf("") }
    var collectorFilter by rememberSaveable { mutableStateOf(CollectorFilter.ALL) }

    LaunchedEffect(catalogState.searchQuery) {
        if (catalogState.searchQuery != searchInput && catalogState.section == CatalogSection.Search) {
            searchInput = catalogState.searchQuery
        }
    }

    val isChanpaiLabelDetail =
        catalogState.section == CatalogSection.Chanpai && !catalogState.activeLabelName.isNullOrBlank()
    val isChanpaiRoot =
        catalogState.section == CatalogSection.Chanpai && catalogState.activeLabelName.isNullOrBlank()
    val chanpaiLabels = remember(catalogState.page.labels, catalogState.page.section, isChanpaiRoot) {
        if (isChanpaiRoot && catalogState.page.section == CatalogSection.Chanpai) {
            catalogState.page.labels.distinctBy { it.id }
        } else {
            emptyList()
        }
    }
    val chanpaiFilterQuery = if (isChanpaiRoot) searchInput.trim() else ""
    val filteredChanpaiLabels = remember(chanpaiLabels, chanpaiFilterQuery) {
        if (chanpaiFilterQuery.isEmpty()) {
            chanpaiLabels
        } else {
            val needle = foldFullWidthAndTradCjk(chanpaiFilterQuery).lowercase(Locale.US)
            chanpaiLabels.filter { label ->
                foldFullWidthAndTradCjk(label.name).lowercase(Locale.US).contains(needle) ||
                    foldFullWidthAndTradCjk(label.description).lowercase(Locale.US).contains(needle)
            }
        }
    }
    val isLatestTimeline =
        catalogState.section == CatalogSection.Latest &&
            catalogState.page.section == CatalogSection.Latest &&
            catalogState.page.latestGroups.isNotEmpty()

    val currentSectionScrollKey = remember(
        catalogState.section,
        catalogState.activeLabelUrl,
        catalogState.activeFilters,
        catalogState.searchQuery,
    ) {
        val filterSig = catalogState.activeFilters.entries
            .sortedBy { it.key }
            .joinToString(",") { "${it.key}=${it.value}" }
        "${catalogState.section.wireValue}|${catalogState.activeLabelUrl.orEmpty()}|${catalogState.searchQuery}|$filterSig"
    }

    val saveCurrentSectionScroll: () -> Unit = {
        if (isChanpaiRoot) {
            if (!catalogState.loading && chanpaiLabels.isNotEmpty() && chanpaiFilterQuery.isEmpty()) {
                savedChanpaiIndex = chanpaiLabelGridState.firstVisibleItemIndex
                savedChanpaiOffset = chanpaiLabelGridState.firstVisibleItemScrollOffset
            }
        } else if (
            !catalogState.loading &&
            catalogState.page.section == catalogState.section &&
            lastSectionScrollKey.isNotEmpty()
        ) {
            putBoundedScrollPosition(
                sectionScrollPositions,
                lastSectionScrollKey,
                albumGridState.firstVisibleItemIndex to albumGridState.firstVisibleItemScrollOffset,
            )
        }
    }

    // Restore Chanpai label grid scroll position once labels are loaded upon returning from a label/tab
    LaunchedEffect(isChanpaiRoot, chanpaiLabels.isNotEmpty(), catalogState.loading, catalogState.activeLabelName) {
        if (
            isChanpaiRoot &&
            !catalogState.loading &&
            chanpaiLabels.isNotEmpty() &&
            (savedChanpaiIndex > 0 || savedChanpaiOffset > 0)
        ) {
            val idx = savedChanpaiIndex
            val off = savedChanpaiOffset
            savedChanpaiIndex = 0
            savedChanpaiOffset = 0
            chanpaiLabelGridState.scrollToItem(idx, off)
        }
    }

    LaunchedEffect(chanpaiFilterQuery) {
        if (isChanpaiRoot && chanpaiFilterQuery.isNotEmpty()) {
            chanpaiLabelGridState.scrollToItem(0)
        }
    }

    // Track outgoing section scroll offset (bounded LRU max 16) when section/filter/query key changes
    LaunchedEffect(currentSectionScrollKey) {
        if (lastSectionScrollKey.isNotEmpty() && lastSectionScrollKey != currentSectionScrollKey) {
            val wasChanpaiRoot = lastSectionScrollKey.startsWith("${CatalogSection.Chanpai.wireValue}||")
            if (!wasChanpaiRoot && !sectionScrollPositions.containsKey(lastSectionScrollKey)) {
                putBoundedScrollPosition(
                    sectionScrollPositions,
                    lastSectionScrollKey,
                    albumGridState.firstVisibleItemIndex to albumGridState.firstVisibleItemScrollOffset,
                )
            }
        }
        lastSectionScrollKey = currentSectionScrollKey
    }

    // Gate albumGridState.scrollToItem(...) restoration strictly on loaded matching section so
    // switches never clamp scroll indices against stale or loading items.
    LaunchedEffect(
        currentSectionScrollKey,
        isChanpaiRoot,
        catalogState.loading,
        catalogState.page.section,
        catalogState.section,
    ) {
        if (
            !isChanpaiRoot &&
            !catalogState.loading &&
            catalogState.page.section == catalogState.section &&
            restoredScrollKey != currentSectionScrollKey
        ) {
            restoredScrollKey = currentSectionScrollKey
            val saved = sectionScrollPositions[currentSectionScrollKey]
            if (saved != null) {
                albumGridState.scrollToItem(saved.first, saved.second)
            } else {
                albumGridState.scrollToItem(0, 0)
            }
        }
    }

    // Live lightweight ownership lookup built from `ownedAlbumDigests` (0ms update on local delete)
    val localLookup = remember(ownedDigests) {
        buildLocalOwnedLookupIndex(ownedDigests)
    }

    val showFilterSection =
        (catalogState.section == CatalogSection.Hires || catalogState.section == CatalogSection.Class) &&
            catalogState.page.filterGroups.isNotEmpty() &&
            !catalogState.authRequired

    val showCollectorPill = !isChanpaiRoot && !catalogState.authRequired
    val showActionBar = !catalogState.authRequired

    val canCollapseFilter = showFilterSection && catalogState.filterExpanded
    val hasChanpaiLocalFilter = isChanpaiRoot && searchInput.isNotBlank()

    // Hardware Back priority: collapse search focus/history -> collapse filter drawer -> clear Chanpai
    // local filter -> exit Chanpai label -> save scroll and return to Home.
    BackHandler(
        enabled = searchFocused ||
            canCollapseFilter ||
            hasChanpaiLocalFilter ||
            isChanpaiLabelDetail ||
            catalogState.section != CatalogSection.Home,
    ) {
        when {
            searchFocused -> {
                focusManager.clearFocus()
            }
            canCollapseFilter -> {
                viewModel.toggleFilterExpanded()
            }
            hasChanpaiLocalFilter -> {
                searchInput = ""
            }
            isChanpaiLabelDetail -> {
                saveCurrentSectionScroll()
                viewModel.backFromLabel()
            }
            else -> {
                saveCurrentSectionScroll()
                searchInput = ""
                focusManager.clearFocus()
                viewModel.fetchCatalog(CatalogSection.Home, forceRefresh = false)
            }
        }
    }

    val annotatedSnapshot = remember(
        catalogState.page,
        isChanpaiRoot,
        isLatestTimeline,
        localLookup,
        liveOwnershipAuthoritative,
    ) {
        if (isChanpaiRoot) {
            AnnotatedCatalogSnapshot(
                latestGroups = emptyList(),
                flatItems = emptyList(),
                loadedCount = 0,
                ownedCount = 0,
                upgradeableCount = 0,
            )
        } else if (isLatestTimeline) {
            val seenIds = HashSet<String>()
            var owned = 0
            var upgrade = 0
            val groups = catalogState.page.latestGroups.mapNotNull { group ->
                val uniqueEntries = group.items
                    .distinctBy { it.id }
                    .map { card ->
                        val badge = resolveLocalMatchBadge(card, localLookup, liveOwnershipAuthoritative)
                        if (seenIds.add(card.id)) {
                            if (badge.owned) owned++
                            if (badge.upgradeable) upgrade++
                        }
                        CatalogAlbumEntry(card, badge)
                    }
                if (uniqueEntries.isEmpty()) {
                    null
                } else {
                    CatalogLatestGroupEntry(
                        date = group.date,
                        summary = group.summary,
                        items = uniqueEntries,
                    )
                }
            }
            AnnotatedCatalogSnapshot(
                latestGroups = groups,
                flatItems = emptyList(),
                loadedCount = seenIds.size,
                ownedCount = owned,
                upgradeableCount = upgrade,
            )
        } else {
            val unique = catalogState.page.items.distinctBy { it.id }
            var owned = 0
            var upgrade = 0
            val entries = ArrayList<CatalogAlbumEntry>(unique.size)
            for (card in unique) {
                val badge = resolveLocalMatchBadge(card, localLookup, liveOwnershipAuthoritative)
                if (badge.owned) owned++
                if (badge.upgradeable) upgrade++
                entries.add(CatalogAlbumEntry(card, badge))
            }
            AnnotatedCatalogSnapshot(
                latestGroups = emptyList(),
                flatItems = entries,
                loadedCount = entries.size,
                ownedCount = owned,
                upgradeableCount = upgrade,
            )
        }
    }

    val loadedAlbumCount = annotatedSnapshot.loadedCount
    val hideOwnedCount = (loadedAlbumCount - annotatedSnapshot.ownedCount).coerceAtLeast(0)
    val upgradeableCount = annotatedSnapshot.upgradeableCount

    val filteredLatestGroups = remember(annotatedSnapshot, isLatestTimeline, collectorFilter) {
        if (!isLatestTimeline) {
            emptyList()
        } else if (collectorFilter == CollectorFilter.ALL) {
            annotatedSnapshot.latestGroups
        } else {
            annotatedSnapshot.latestGroups.mapNotNull { group ->
                val kept = group.items.filter { entry -> matchesCollectorMode(entry.localBadge, collectorFilter) }
                if (kept.isEmpty()) null else group.copy(items = kept)
            }
        }
    }

    val filteredFlatAlbums = remember(annotatedSnapshot, isLatestTimeline, collectorFilter) {
        if (isLatestTimeline) {
            emptyList()
        } else if (collectorFilter == CollectorFilter.ALL) {
            annotatedSnapshot.flatItems
        } else {
            annotatedSnapshot.flatItems.filter { entry -> matchesCollectorMode(entry.localBadge, collectorFilter) }
        }
    }

    val visibleAlbumCount = remember(filteredLatestGroups, filteredFlatAlbums, isLatestTimeline) {
        if (isLatestTimeline) {
            filteredLatestGroups.sumOf { it.items.size }
        } else {
            filteredFlatAlbums.size
        }
    }

    val hasNextPage = !catalogState.page.nextCursorUrl.isNullOrBlank()

    // Automatic infinite scroll watching last visible item within 4 items of end (halted on loadMoreError)
    val shouldAutoLoadNext by remember(
        albumGridState,
        hasNextPage,
        isChanpaiRoot,
        catalogState.loading,
        catalogState.loadingMore,
        catalogState.authRequired,
        catalogState.loadMoreError,
    ) {
        derivedStateOf {
            if (
                isChanpaiRoot ||
                !hasNextPage ||
                catalogState.loading ||
                catalogState.loadingMore ||
                catalogState.authRequired ||
                catalogState.loadMoreError != null
            ) {
                false
            } else {
                val info = albumGridState.layoutInfo
                val total = info.totalItemsCount
                val lastVisible = info.visibleItemsInfo.lastOrNull()?.index ?: -1
                total > 0 && lastVisible >= total - 4
            }
        }
    }

    LaunchedEffect(shouldAutoLoadNext) {
        if (shouldAutoLoadNext) {
            viewModel.loadNextCatalogPage()
        }
    }

    val submitSearch: () -> Unit = {
        val trimmed = searchInput.trim()
        if (trimmed.isNotEmpty()) {
            focusManager.clearFocus()
            viewModel.searchCatalog(trimmed)
        }
    }

    val exitSearchSection: () -> Unit = {
        searchInput = ""
        focusManager.clearFocus()
        if (catalogState.section == CatalogSection.Search) {
            saveCurrentSectionScroll()
            viewModel.fetchCatalog(CatalogSection.Home, forceRefresh = false)
        }
    }

    val clearSearchInput: () -> Unit = {
        if (catalogState.section == CatalogSection.Search && !searchFocused) {
            exitSearchSection()
        } else {
            searchInput = ""
        }
    }

    val showSearchHistory = catalogState.searchHistory.isNotEmpty() &&
        !(isChanpaiRoot && searchInput.isNotBlank()) &&
        (searchFocused || (catalogState.section == CatalogSection.Search && searchInput.isBlank()))

    val onOpenLabel: (LabelCard) -> Unit = { label ->
        if (chanpaiFilterQuery.isEmpty()) {
            savedChanpaiIndex = chanpaiLabelGridState.firstVisibleItemIndex
            savedChanpaiOffset = chanpaiLabelGridState.firstVisibleItemScrollOffset
        }
        searchInput = ""
        focusManager.clearFocus()
        viewModel.openLabel(label)
    }

    // Smooth 46.dp -> 0.dp scroll-away bar driven by NestedScrollConnection & layout-phase offset
    val actionBarHeightPx = with(density) { SCROLL_ACTION_BAR_HEIGHT.toPx() }
    var actionBarOffsetPx by remember { mutableFloatStateOf(0f) }
    var snapJob by remember { mutableStateOf<Job?>(null) }

    val keepActionBarExpanded =
        searchFocused ||
            (showFilterSection && catalogState.filterExpanded) ||
            showSearchHistory ||
            uiPrefs.bottomThumbMode ||
            !showActionBar ||
            (isChanpaiRoot && (filteredChanpaiLabels.isEmpty() || chanpaiFilterQuery.isNotEmpty())) ||
            (!isChanpaiRoot && (loadedAlbumCount == 0 || visibleAlbumCount == 0))

    LaunchedEffect(keepActionBarExpanded, currentSectionScrollKey, isChanpaiRoot) {
        snapJob?.cancel()
        snapJob = null
        if (keepActionBarExpanded || actionBarOffsetPx != 0f) {
            actionBarOffsetPx = 0f
        }
    }

    val keepActionBarExpandedRef = rememberUpdatedState(keepActionBarExpanded)
    val isChanpaiRootRef = rememberUpdatedState(isChanpaiRoot)

    val actionBarNestedScroll = remember(actionBarHeightPx, albumGridState, chanpaiLabelGridState, snapScope) {
        fun canActiveGridScrollForward(): Boolean =
            if (isChanpaiRootRef.value) {
                chanpaiLabelGridState.canScrollForward
            } else {
                albumGridState.canScrollForward
            }

        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (keepActionBarExpandedRef.value) return Offset.Zero
                val delta = available.y
                if (delta == 0f) return Offset.Zero
                if (delta < 0f && !canActiveGridScrollForward()) {
                    return Offset.Zero
                }
                val prev = actionBarOffsetPx
                val next = (prev + delta).coerceIn(-actionBarHeightPx, 0f)
                if (next == prev) return Offset.Zero
                snapJob?.cancel()
                snapJob = null
                actionBarOffsetPx = next
                return Offset(0f, next - prev)
            }

            override suspend fun onPostFling(consumed: Velocity, available: Velocity): Velocity {
                if (!keepActionBarExpandedRef.value &&
                    actionBarOffsetPx < 0f &&
                    actionBarOffsetPx > -actionBarHeightPx
                ) {
                    val target = if (actionBarOffsetPx < -actionBarHeightPx * 0.45f && canActiveGridScrollForward()) {
                        -actionBarHeightPx
                    } else {
                        0f
                    }
                    snapJob?.cancel()
                    snapJob = snapScope.launch {
                        animate(
                            initialValue = actionBarOffsetPx,
                            targetValue = target,
                            animationSpec = tween(durationMillis = 150),
                        ) { value, _ ->
                            actionBarOffsetPx = value
                        }
                    }
                }
                return Velocity.Zero
            }
        }
    }

    val activeCollectorCount = when (collectorFilter) {
        CollectorFilter.ALL -> loadedAlbumCount
        CollectorFilter.HIDE_OWNED -> hideOwnedCount
        CollectorFilter.UPGRADE_ONLY -> upgradeableCount
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(DapColors.bg)
            .imePadding(),
    ) {
        // Top sticky opaque graphite header: pinned 44.dp tabs + 46.dp scroll-away action bar
        Surface(
            color = DapColors.surface,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                // Row 1 (Pinned 44.dp): Section tabs (or Label breadcrumb back bar) + Login / Refresh
                if (isChanpaiLabelDetail) {
                    ChanpaiLabelTopBar(
                        labelName = catalogState.activeLabelName.orEmpty(),
                        loading = catalogState.loading,
                        onBack = {
                            saveCurrentSectionScroll()
                            viewModel.backFromLabel()
                        },
                        onRefresh = {
                            val url = catalogState.activeLabelUrl
                            val name = catalogState.activeLabelName
                            if (!url.isNullOrBlank() && !name.isNullOrBlank()) {
                                viewModel.openLabel(
                                    LabelCard(
                                        id = url,
                                        name = name,
                                        coverUrl = "",
                                        description = "",
                                        url = url,
                                    ),
                                )
                            } else {
                                viewModel.fetchCatalog(CatalogSection.Chanpai, forceRefresh = true)
                            }
                        },
                    )
                } else {
                    CatalogTabsHeader(
                        activeSection = catalogState.section,
                        searchQuery = catalogState.searchQuery,
                        loading = catalogState.loading,
                        loggedIn = siteAuth.loggedIn,
                        onSelectSection = { section ->
                            saveCurrentSectionScroll()
                            if (isChanpaiRoot && section != CatalogSection.Chanpai) {
                                searchInput = ""
                            }
                            focusManager.clearFocus()
                            viewModel.fetchCatalog(section, forceRefresh = false)
                        },
                        onClearSearchChip = exitSearchSection,
                        onRefresh = {
                            if (catalogState.section == CatalogSection.Search && catalogState.searchQuery.isNotBlank()) {
                                viewModel.searchCatalog(catalogState.searchQuery)
                            } else {
                                viewModel.fetchCatalog(catalogState.section, forceRefresh = true)
                            }
                        },
                        onOpenLogin = openDirectLoginDialog,
                    )
                }

                // Default mode (V06 disabled): 46.dp scroll-away unified Search / Filter / Collector bar
                if (!uiPrefs.bottomThumbMode && showActionBar) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clipToBounds()
                            .layout { measurable, constraints ->
                                val placeable = measurable.measure(constraints)
                                val offset = actionBarOffsetPx.roundToInt()
                                val visibleHeight = (placeable.height + offset).coerceIn(0, placeable.height)
                                layout(placeable.width, visibleHeight) {
                                    placeable.placeRelative(0, offset)
                                }
                            },
                    ) {
                        CatalogUnifiedActionBar(
                            query = searchInput,
                            searchPlaceholder = if (isChanpaiRoot) "筛选厂牌或全局搜专辑..." else "搜索专辑、艺人、厂牌...",
                            searchFocused = searchFocused,
                            showFilterToggle = showFilterSection,
                            filterExpanded = catalogState.filterExpanded,
                            activeFilterCount = catalogState.activeFilters.size,
                            showCollectorPill = showCollectorPill,
                            collectorFilter = collectorFilter,
                            collectorCount = activeCollectorCount,
                            loadedAlbumCount = loadedAlbumCount,
                            onQueryChange = { searchInput = it },
                            onFocusChange = { searchFocused = it },
                            onSubmitSearch = submitSearch,
                            onClearSearch = clearSearchInput,
                            onToggleFilter = { viewModel.toggleFilterExpanded() },
                            onCycleCollector = { collectorFilter = collectorFilter.next() },
                        )
                    }

                    if (showSearchHistory) {
                        CatalogSearchHistoryStrip(
                            history = catalogState.searchHistory,
                            onSelectQuery = { historyQuery ->
                                searchInput = historyQuery
                                focusManager.clearFocus()
                                viewModel.searchCatalog(historyQuery)
                            },
                            onRemoveQuery = { historyQuery ->
                                viewModel.removeSearchHistoryItem(historyQuery)
                            },
                            onClearAll = { viewModel.clearSearchHistory() },
                            modifier = Modifier.padding(start = 10.dp, end = 10.dp, bottom = 4.dp),
                        )
                    }

                    if (showFilterSection && catalogState.filterExpanded) {
                        CatalogSemanticFilterDrawer(
                            filterGroups = catalogState.page.filterGroups,
                            activeFilters = catalogState.activeFilters,
                            onSelectOption = { name, value -> viewModel.applyFilter(name, value) },
                            onClearFilters = { viewModel.clearFilters() },
                            onCollapse = { viewModel.toggleFilterExpanded() },
                            modifier = Modifier.padding(start = 10.dp, end = 10.dp, bottom = 4.dp),
                        )
                    }
                }

                HorizontalDivider(thickness = 1.dp, color = DapColors.border)
            }
        }

        // Main content viewport (connected to scroll-away 46.dp action bar via NestedScrollConnection)
        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .nestedScroll(actionBarNestedScroll),
        ) {
            when {
                catalogState.authRequired -> {
                    CatalogAuthRequiredCard(
                        onOpenDirectLogin = openDirectLoginDialog,
                        onOpenWebViewLogin = { viewModel.openAuthWebView(AuthWebViewMode.SITE) },
                        onRetry = { viewModel.fetchCatalog(catalogState.section, forceRefresh = true) },
                    )
                }

                catalogState.loading && (
                    if (isChanpaiRoot) {
                        chanpaiLabels.isEmpty()
                    } else {
                        loadedAlbumCount == 0 || catalogState.page.section != catalogState.section
                    }
                ) -> {
                    CatalogLoadingView()
                }

                catalogState.error != null && (if (isChanpaiRoot) chanpaiLabels.isEmpty() else loadedAlbumCount == 0) -> {
                    CatalogErrorCard(
                        message = catalogState.error.orEmpty(),
                        onRetry = { viewModel.fetchCatalog(catalogState.section, forceRefresh = true) },
                        onOpenLogin = openDirectLoginDialog,
                    )
                }

                isChanpaiRoot -> {
                    ChanpaiLabelsGrid(
                        labels = filteredChanpaiLabels,
                        totalLabelCount = chanpaiLabels.size,
                        filterQuery = chanpaiFilterQuery,
                        gridState = chanpaiLabelGridState,
                        bottomContentPadding = bottomContentPadding,
                        onSelectLabel = onOpenLabel,
                        onGlobalSearch = submitSearch,
                        onClearFilter = { searchInput = "" },
                        onRefresh = { viewModel.fetchCatalog(CatalogSection.Chanpai, forceRefresh = true) },
                    )
                }

                else -> {
                    CatalogAlbumsGrid(
                        catalogState = catalogState,
                        isLatestTimeline = isLatestTimeline,
                        loadedAlbumCount = loadedAlbumCount,
                        visibleAlbumCount = visibleAlbumCount,
                        latestGroups = filteredLatestGroups,
                        flatAlbums = filteredFlatAlbums,
                        collectorFilter = collectorFilter,
                        hasNextPage = hasNextPage,
                        gridState = albumGridState,
                        bottomContentPadding = bottomContentPadding,
                        onResetCollectorFilter = { collectorFilter = CollectorFilter.ALL },
                        onOpenAlbum = { card ->
                            saveCurrentSectionScroll()
                            viewModel.openAlbumDetail(card)
                        },
                        onLoadNextPage = { viewModel.loadNextCatalogPage() },
                        onRetryRefresh = { viewModel.fetchCatalog(catalogState.section, forceRefresh = true) },
                    )
                }
            }
        }

        // Bottom-Thumb Reach Mode: docks unified 46.dp bar & expandable filter drawer in thumb zone
        if (uiPrefs.bottomThumbMode && showActionBar) {
            Surface(
                color = DapColors.surface,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    HorizontalDivider(thickness = 1.dp, color = DapColors.border)
                    if (showFilterSection && catalogState.filterExpanded) {
                        CatalogSemanticFilterDrawer(
                            filterGroups = catalogState.page.filterGroups,
                            activeFilters = catalogState.activeFilters,
                            onSelectOption = { name, value -> viewModel.applyFilter(name, value) },
                            onClearFilters = { viewModel.clearFilters() },
                            onCollapse = { viewModel.toggleFilterExpanded() },
                            modifier = Modifier.padding(start = 10.dp, end = 10.dp, top = 4.dp),
                        )
                    }
                    if (showSearchHistory) {
                        CatalogSearchHistoryStrip(
                            history = catalogState.searchHistory,
                            onSelectQuery = { historyQuery ->
                                searchInput = historyQuery
                                focusManager.clearFocus()
                                viewModel.searchCatalog(historyQuery)
                            },
                            onRemoveQuery = { historyQuery ->
                                viewModel.removeSearchHistoryItem(historyQuery)
                            },
                            onClearAll = { viewModel.clearSearchHistory() },
                            modifier = Modifier.padding(start = 10.dp, end = 10.dp, top = 4.dp),
                        )
                    }
                    CatalogUnifiedActionBar(
                        query = searchInput,
                        searchPlaceholder = if (isChanpaiRoot) "筛选厂牌或全局搜专辑..." else "搜索专辑、艺人、厂牌...",
                        searchFocused = searchFocused,
                        showFilterToggle = showFilterSection,
                        filterExpanded = catalogState.filterExpanded,
                        activeFilterCount = catalogState.activeFilters.size,
                        showCollectorPill = showCollectorPill,
                        collectorFilter = collectorFilter,
                        collectorCount = activeCollectorCount,
                        loadedAlbumCount = loadedAlbumCount,
                        onQueryChange = { searchInput = it },
                        onFocusChange = { searchFocused = it },
                        onSubmitSearch = submitSearch,
                        onClearSearch = clearSearchInput,
                        onToggleFilter = { viewModel.toggleFilterExpanded() },
                        onCycleCollector = { collectorFilter = collectorFilter.next() },
                    )
                }
            }
        }
    }

    // Direct phone + password login modal (stays open on failure; auto-closes when siteAuth.loggedIn becomes true)
    if (showDirectLoginDialog) {
        SiteDirectLoginDialog(
            onDismiss = { showDirectLoginDialog = false },
            onSubmitLogin = { phone, pwd ->
                viewModel.siteLogin(phone, pwd)
            },
            onSwitchToWebView = {
                showDirectLoginDialog = false
                viewModel.openAuthWebView(AuthWebViewMode.SITE)
            },
        )
    }

    if (includeDetailSheet) {
        OnlineAlbumDetailSheet(viewModel = viewModel)
    }
}

// ============================================================================
// Pinned 44.dp Header Tabs, Label Breadcrumb & 46.dp Scroll-Away Action Bar
// ============================================================================

@Composable
private fun CatalogTabsHeader(
    activeSection: CatalogSection,
    searchQuery: String,
    loading: Boolean,
    loggedIn: Boolean,
    onSelectSection: (CatalogSection) -> Unit,
    onClearSearchChip: () -> Unit,
    onRefresh: () -> Unit,
    onOpenLogin: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp)
            .padding(start = 8.dp, end = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            modifier = Modifier
                .weight(1f)
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            for ((section, label) in CATALOG_TABS) {
                val selected = activeSection == section
                Box(
                    modifier = Modifier
                        .height(44.dp)
                        .widthIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable { onSelectSection(section) },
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
                        Text(
                            text = label,
                            color = if (selected) DapColors.bg else DapColors.textSecondary,
                            fontSize = 12.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            maxLines = 1,
                            softWrap = false,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                        )
                    }
                }
            }
            if (activeSection == CatalogSection.Search && searchQuery.isNotBlank()) {
                Box(
                    modifier = Modifier
                        .height(44.dp)
                        .widthIn(min = 44.dp)
                        .clip(RoundedCornerShape(7.dp))
                        .clickable(onClick = onClearSearchChip),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(7.dp),
                        color = DapColors.goldMuted,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                        ) {
                            Text(
                                text = "搜索: $searchQuery",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                                maxLines = 1,
                                softWrap = false,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Icon(
                                imageVector = Icons.Rounded.Close,
                                contentDescription = "清除搜索",
                                tint = DapColors.gold,
                                modifier = Modifier.size(12.dp),
                            )
                        }
                    }
                }
            }
        }

        if (!loggedIn) {
            IconButton(
                onClick = onOpenLogin,
                modifier = Modifier.size(44.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Lock,
                    contentDescription = "登录账号",
                    tint = DapColors.amber,
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        IconButton(
            onClick = onRefresh,
            enabled = !loading,
            modifier = Modifier.size(44.dp),
        ) {
            if (loading) {
                CircularProgressIndicator(
                    color = DapColors.gold,
                    strokeWidth = 1.8.dp,
                    modifier = Modifier.size(16.dp),
                )
            } else {
                Icon(
                    imageVector = Icons.Rounded.Refresh,
                    contentDescription = "刷新目录",
                    tint = DapColors.gold,
                    modifier = Modifier.size(18.dp),
                )
            }
        }
    }
}

@Composable
private fun ChanpaiLabelTopBar(
    labelName: String,
    loading: Boolean,
    onBack: () -> Unit,
    onRefresh: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(44.dp)
            .padding(start = 8.dp, end = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .height(44.dp)
                .widthIn(min = 44.dp)
                .clip(RoundedCornerShape(7.dp))
                .clickable(onClick = onBack),
            contentAlignment = Alignment.Center,
        ) {
            Surface(
                shape = RoundedCornerShape(7.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(3.dp),
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "返回厂牌列表",
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Text(
                        text = "厂牌",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                    )
                }
            }
        }

        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = labelName,
                color = DapColors.textPrimary,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        IconButton(
            onClick = onRefresh,
            enabled = !loading,
            modifier = Modifier.size(44.dp),
        ) {
            if (loading) {
                CircularProgressIndicator(
                    color = DapColors.gold,
                    strokeWidth = 1.8.dp,
                    modifier = Modifier.size(16.dp),
                )
            } else {
                Icon(
                    imageVector = Icons.Rounded.Refresh,
                    contentDescription = "刷新厂牌",
                    tint = DapColors.gold,
                    modifier = Modifier.size(18.dp),
                )
            }
        }
    }
}

@Composable
private fun CatalogUnifiedActionBar(
    query: String,
    searchPlaceholder: String = "搜索专辑、艺人、厂牌...",
    searchFocused: Boolean,
    showFilterToggle: Boolean,
    filterExpanded: Boolean,
    activeFilterCount: Int,
    showCollectorPill: Boolean,
    collectorFilter: CollectorFilter,
    collectorCount: Int,
    loadedAlbumCount: Int,
    onQueryChange: (String) -> Unit,
    onFocusChange: (Boolean) -> Unit,
    onSubmitSearch: () -> Unit,
    onClearSearch: () -> Unit,
    onToggleFilter: () -> Unit,
    onCycleCollector: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val focusRequester = remember { FocusRequester() }
    val searchClickInteraction = remember { MutableInteractionSource() }

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(SCROLL_ACTION_BAR_HEIGHT)
            .padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        // Inline search trigger/input (44.dp touch height over crisp 36.dp graphite capsule)
        Box(
            modifier = Modifier
                .weight(1f)
                .height(44.dp),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(36.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(DapColors.elevated)
                    .border(
                        0.75.dp,
                        if (searchFocused) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                        RoundedCornerShape(8.dp),
                    ),
            )
            Row(
                modifier = Modifier
                    .fillMaxSize()
                    .clickable(
                        interactionSource = searchClickInteraction,
                        indication = null,
                        onClick = { focusRequester.requestFocus() },
                    )
                    .padding(start = 9.dp, end = if (query.isNotEmpty() || searchFocused) 2.dp else 9.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Search,
                    contentDescription = null,
                    tint = if (searchFocused) DapColors.gold else DapColors.textMuted,
                    modifier = Modifier.size(15.dp),
                )
                Spacer(modifier = Modifier.width(6.dp))
                Box(
                    modifier = Modifier.weight(1f),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    if (query.isEmpty()) {
                        Text(
                            text = searchPlaceholder,
                            color = DapColors.textMuted,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    BasicTextField(
                        value = query,
                        onValueChange = onQueryChange,
                        singleLine = true,
                        textStyle = TextStyle(
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Normal,
                        ),
                        cursorBrush = SolidColor(DapColors.gold),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                        keyboardActions = KeyboardActions(onSearch = { onSubmitSearch() }),
                        modifier = Modifier
                            .fillMaxWidth()
                            .focusRequester(focusRequester)
                            .onFocusChanged { state -> onFocusChange(state.isFocused) },
                    )
                }
                if (query.isNotEmpty()) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(CircleShape)
                            .clickable(onClick = onClearSearch),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "清空搜索",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(15.dp),
                        )
                    }
                }
                if (searchFocused) {
                    Box(
                        modifier = Modifier
                            .height(44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onSubmitSearch),
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            color = DapColors.goldMuted,
                            border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                        ) {
                            Text(
                                text = "搜索",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                            )
                        }
                    }
                }
            }
        }

        // Compact [筛选·N] toggle pill (hidden while actively typing search to give full input width)
        if (!searchFocused && showFilterToggle) {
            val highlighted = filterExpanded || activeFilterCount > 0
            Box(
                modifier = Modifier
                    .height(44.dp)
                    .widthIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onToggleFilter),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = if (highlighted) DapColors.goldMuted else DapColors.elevated,
                    border = BorderStroke(
                        0.75.dp,
                        if (highlighted) DapColors.gold.copy(alpha = 0.55f) else DapColors.border,
                    ),
                    modifier = Modifier.height(36.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(
                            imageVector = if (filterExpanded) Icons.Rounded.ExpandLess else Icons.Rounded.FilterList,
                            contentDescription = if (filterExpanded) "收起筛选" else "展开筛选",
                            tint = if (highlighted) DapColors.gold else DapColors.textSecondary,
                            modifier = Modifier.size(14.dp),
                        )
                        Text(
                            text = if (activeFilterCount > 0) "筛选·$activeFilterCount" else "筛选",
                            color = if (highlighted) DapColors.gold else DapColors.textSecondary,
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

        // Single cycling Collector Mode pill: [馆藏:全部] -> [未入库·N] -> [可洗版·N]
        if (!searchFocused && showCollectorPill) {
            val (bg, border, fg) = when (collectorFilter) {
                CollectorFilter.ALL -> Triple(DapColors.elevated, DapColors.border, DapColors.textSecondary)
                CollectorFilter.HIDE_OWNED -> Triple(
                    DapColors.cyanMuted,
                    DapColors.cyan.copy(alpha = 0.55f),
                    DapColors.cyan,
                )
                CollectorFilter.UPGRADE_ONLY -> Triple(
                    DapColors.goldMuted,
                    DapColors.gold.copy(alpha = 0.55f),
                    DapColors.gold,
                )
            }
            val pillLabel = when {
                collectorFilter == CollectorFilter.ALL -> collectorFilter.shortLabel
                loadedAlbumCount > 0 -> "${collectorFilter.shortLabel}·$collectorCount"
                else -> collectorFilter.shortLabel
            }
            Box(
                modifier = Modifier
                    .height(44.dp)
                    .widthIn(min = 44.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onCycleCollector),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = bg,
                    border = BorderStroke(0.75.dp, border),
                    modifier = Modifier.height(36.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Inventory2,
                            contentDescription = "馆藏筛选",
                            tint = fg,
                            modifier = Modifier.size(13.dp),
                        )
                        Text(
                            text = pillLabel,
                            color = fg,
                            fontSize = 11.sp,
                            fontWeight = if (collectorFilter == CollectorFilter.ALL) {
                                FontWeight.Medium
                            } else {
                                FontWeight.SemiBold
                            },
                            maxLines = 1,
                            softWrap = false,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun CatalogSearchHistoryStrip(
    history: List<String>,
    onSelectQuery: (String) -> Unit,
    onRemoveQuery: (String) -> Unit,
    onClearAll: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val uniqueHistory = remember(history) { history.distinct() }

    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = 44.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(
            imageVector = Icons.Rounded.History,
            contentDescription = null,
            tint = DapColors.textMuted,
            modifier = Modifier.size(14.dp),
        )
        LazyRow(
            modifier = Modifier.weight(1f),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            items(
                items = uniqueHistory,
                key = { item -> "hist_$item" },
                contentType = { "search_history_chip" },
            ) { item ->
                Row(
                    modifier = Modifier.height(44.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = DapColors.elevated,
                        border = BorderStroke(0.75.dp, DapColors.border),
                    ) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Box(
                                modifier = Modifier
                                    .heightIn(min = 44.dp)
                                    .widthIn(min = 44.dp)
                                    .clickable { onSelectQuery(item) }
                                    .padding(start = 9.dp, end = 4.dp),
                                contentAlignment = Alignment.CenterStart,
                            ) {
                                Text(
                                    text = item,
                                    color = DapColors.textPrimary,
                                    fontSize = 11.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Box(
                                modifier = Modifier
                                    .size(44.dp)
                                    .clickable { onRemoveQuery(item) },
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = "移除搜索记录 $item",
                                    tint = DapColors.textMuted,
                                    modifier = Modifier.size(13.dp),
                                )
                            }
                        }
                    }
                }
            }
        }
        Box(
            modifier = Modifier
                .height(44.dp)
                .widthIn(min = 44.dp)
                .clip(RoundedCornerShape(6.dp))
                .clickable(onClick = onClearAll),
            contentAlignment = Alignment.Center,
        ) {
            Surface(
                shape = RoundedCornerShape(6.dp),
                color = DapColors.elevated,
                border = BorderStroke(0.75.dp, DapColors.border),
            ) {
                Text(
                    text = "清空",
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                )
            }
        }
    }
}

// ============================================================================
// Expandable 3-Row Semantic Filter Drawer (`流派` / `地区` / `规格`, Default Collapsed)
// ============================================================================

@Composable
private fun CatalogSemanticFilterDrawer(
    filterGroups: List<FilterGroup>,
    activeFilters: Map<String, String>,
    onSelectOption: (paramName: String, paramValue: String) -> Unit,
    onClearFilters: () -> Unit,
    onCollapse: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val activeSummary = remember(filterGroups, activeFilters) {
        if (activeFilters.isEmpty()) {
            null
        } else {
            val parts = buildList {
                for (group in filterGroups) {
                    for (opt in group.options) {
                        val isMatch = opt.active || activeFilters[opt.paramName] == opt.paramValue
                        if (isMatch && opt.paramValue.isNotBlank()) {
                            val (primary, _) = splitFilterLabelAndCount(opt.label)
                            add("${group.title}: $primary")
                        }
                    }
                }
            }
            parts.joinToString(" · ").ifBlank { activeFilters.values.joinToString(" · ") }
        }
    }

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(0.dp),
    ) {
        if (activeSummary != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = activeSummary,
                    color = DapColors.gold,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(
                        modifier = Modifier
                            .height(44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onClearFilters)
                            .padding(horizontal = 6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Close,
                                contentDescription = "清除筛选",
                                tint = DapColors.gold,
                                modifier = Modifier.size(13.dp),
                            )
                            Text(
                                text = "清除",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                    Box(
                        modifier = Modifier
                            .height(44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onCollapse)
                            .padding(horizontal = 6.dp),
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
            }
        }

        filterGroups.take(3).forEach { group ->
            val uniqueOptions = remember(group.options) {
                group.options.distinctBy { "${it.paramName}_${it.paramValue}_${it.label}" }
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = group.title.ifBlank { "分类" },
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    modifier = Modifier.width(30.dp),
                )
                LazyRow(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    items(
                        items = uniqueOptions,
                        key = { opt -> "${group.title}_${opt.paramName}_${opt.paramValue}_${opt.label}" },
                        contentType = { "filter_chip" },
                    ) { opt ->
                        val isSelected =
                            opt.active ||
                                (opt.paramValue.isNotBlank() &&
                                    activeFilters[opt.paramName] == opt.paramValue) ||
                                (opt.paramValue.isBlank() &&
                                    !activeFilters.containsKey(opt.paramName) &&
                                    opt.active)
                        val (primaryLabel, formattedCount) = remember(opt.label) {
                            splitFilterLabelAndCount(opt.label)
                        }
                        Box(
                            modifier = Modifier
                                .height(44.dp)
                                .widthIn(min = 44.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { onSelectOption(opt.paramName, opt.paramValue) },
                            contentAlignment = Alignment.Center,
                        ) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = if (isSelected) DapColors.gold else DapColors.elevated,
                                border = BorderStroke(
                                    0.75.dp,
                                    if (isSelected) DapColors.gold else DapColors.border,
                                ),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                                ) {
                                    Text(
                                        text = primaryLabel,
                                        color = if (isSelected) DapColors.bg else DapColors.textPrimary,
                                        fontSize = 11.sp,
                                        fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                                        maxLines = 1,
                                    )
                                    if (formattedCount != null) {
                                        Text(
                                            text = formattedCount,
                                            color = if (isSelected) {
                                                DapColors.bg.copy(alpha = 0.72f)
                                            } else {
                                                DapColors.textMuted
                                            },
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = FontWeight.Medium,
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
    }
}

// ============================================================================
// 2-Column Album Grid + Latest Timeline + Chanpai Label Grid
// ============================================================================

@Composable
private fun CatalogAlbumsGrid(
    catalogState: CatalogUiState,
    isLatestTimeline: Boolean,
    loadedAlbumCount: Int,
    visibleAlbumCount: Int,
    latestGroups: List<CatalogLatestGroupEntry>,
    flatAlbums: List<CatalogAlbumEntry>,
    collectorFilter: CollectorFilter,
    hasNextPage: Boolean,
    gridState: LazyGridState,
    bottomContentPadding: Dp = 20.dp,
    onResetCollectorFilter: () -> Unit,
    onOpenAlbum: (AlbumCard) -> Unit,
    onLoadNextPage: () -> Unit,
    onRetryRefresh: () -> Unit,
) {
    if (loadedAlbumCount == 0 && !catalogState.loading) {
        CatalogEmptyCard(onRefresh = onRetryRefresh)
        return
    }

    if (visibleAlbumCount == 0 && collectorFilter != CollectorFilter.ALL && !catalogState.loading) {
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
                    imageVector = Icons.Rounded.FilterList,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(30.dp),
                )
                Text(
                    text = if (collectorFilter == CollectorFilter.UPGRADE_ONLY) {
                        "当前已加载页暂无可洗版专辑"
                    } else {
                        "当前已加载专辑均已在本地曲库中"
                    },
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = onResetCollectorFilter,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.55f)),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Text("显示全部专辑", color = DapColors.gold, fontSize = 12.sp)
                    }
                    if (hasNextPage) {
                        Button(
                            onClick = onLoadNextPage,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = DapColors.gold,
                                contentColor = DapColors.bg,
                            ),
                            shape = RoundedCornerShape(8.dp),
                            modifier = Modifier.heightIn(min = 44.dp),
                        ) {
                            Text("加载下一页", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }
        return
    }

    LazyVerticalGrid(
        columns = GridCells.Fixed(2),
        state = gridState,
        contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        // Inline non-blocking error banner when already showing cached albums
        val inlineError = catalogState.error
        if (!inlineError.isNullOrBlank()) {
            item(
                key = "inline_error",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "inline_error",
            ) {
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = DapColors.dangerMuted,
                    border = BorderStroke(0.75.dp, DapColors.danger.copy(alpha = 0.45f)),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp, vertical = 8.dp),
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
                            text = inlineError,
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }

        // Artist summary banner for Search results
        val artistSummary = catalogState.page.artistSummary
        if (catalogState.section == CatalogSection.Search && artistSummary != null) {
            item(
                key = "artist_summary_${artistSummary.name}",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "artist_summary",
            ) {
                ArtistSummaryCard(summary = artistSummary)
            }
        }

        // Latest chronological day-grouped timeline OR flat 2-column album grid
        if (isLatestTimeline) {
            latestGroups.forEachIndexed { groupIdx, dayGroup ->
                if (dayGroup.items.isEmpty()) return@forEachIndexed
                item(
                    key = "day_header_${groupIdx}_${dayGroup.date}",
                    span = { GridItemSpan(maxLineSpan) },
                    contentType = "section_header",
                ) {
                    LatestDaySectionHeader(
                        date = dayGroup.date,
                        summary = dayGroup.summary,
                        count = dayGroup.items.size,
                    )
                }
                items(
                    items = dayGroup.items,
                    key = { entry -> "day_${groupIdx}_${dayGroup.date}_${entry.album.id}" },
                    contentType = { "album_card" },
                ) { entry ->
                    CatalogAlbumGridCard(
                        album = entry.album,
                        localBadge = entry.localBadge,
                        onClick = { onOpenAlbum(entry.album) },
                    )
                }
            }
        } else {
            items(
                items = flatAlbums,
                key = { entry -> "cat_alb_${entry.album.id}" },
                contentType = { "album_card" },
            ) { entry ->
                CatalogAlbumGridCard(
                    album = entry.album,
                    localBadge = entry.localBadge,
                    onClick = { onOpenAlbum(entry.album) },
                )
            }
        }

        // Auto-pagination status footer + manual fallback / retry button
        item(
            key = "pagination_footer",
            span = { GridItemSpan(maxLineSpan) },
            contentType = "loading_footer",
        ) {
            CatalogPaginationFooter(
                loadedCount = loadedAlbumCount,
                hasNextPage = hasNextPage,
                loadingMore = catalogState.loadingMore,
                loadMoreError = catalogState.loadMoreError,
                onLoadNextPage = onLoadNextPage,
            )
        }
    }
}

@Composable
private fun CatalogAlbumGridCard(
    album: AlbumCard,
    localBadge: LocalMatchBadgeInfo,
    onClick: () -> Unit,
) {
    val coverSpec = remember(album.formatBadge, album.isHires) {
        parseCatalogCoverAudioSpec(album.formatBadge, album.isHires)
    }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.borderSubtle),
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onClick),
    ) {
        Column(modifier = Modifier.fillMaxWidth()) {
            // 1:1 240x240 RGB_565 cover with strict max-2 dark-scrim corner badges
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(1f)
                    .background(DapColors.elevated),
            ) {
                AlbumThumbImage(
                    pathOrUrl = album.coverUrl,
                    sizeDp = Dp.Unspecified,
                    isFullStage = false,
                    cornerRadius = 0.dp,
                    contentDescription = album.title,
                    modifier = Modifier.fillMaxSize(),
                )

                // Badge #1 (Top-Right): Owned / Upgradeable pill with dark scrim ONLY when matched
                if (localBadge.owned || localBadge.upgradeable) {
                    val isUpgrade = localBadge.upgradeable
                    SpecBadgePill(
                        text = if (isUpgrade) "可洗版" else "已入库",
                        tone = if (isUpgrade) BadgeTone.GOLD else BadgeTone.EMERALD,
                        compact = true,
                        darkScrim = true,
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(6.dp),
                    )
                }

                // Badge #2 (Bottom-Left): Ultra-compact audio format spec with dark scrim
                if (coverSpec != null) {
                    AudioFormatBadge(
                        format = coverSpec.format,
                        sampleRate = coverSpec.sampleRate,
                        bitDepth = coverSpec.bitDepth,
                        ultraCompact = true,
                        darkScrim = true,
                        modifier = Modifier
                            .align(Alignment.BottomStart)
                            .padding(6.dp),
                    )
                }
            }

            // Album title + artist metadata + secondary VIP tag cleanly below title
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 8.dp, vertical = 7.dp),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Text(
                    text = album.title,
                    color = DapColors.textPrimary,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = album.artist.ifBlank { "群星" },
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (album.isVipExclusive) {
                        Text(
                            text = "专享",
                            color = DapColors.gold.copy(alpha = 0.82f),
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                        )
                    }
                    val updateDate = album.updateDate
                    if (!updateDate.isNullOrBlank()) {
                        Text(
                            text = updateDate,
                            color = DapColors.textMuted,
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

@Composable
private fun LatestDaySectionHeader(
    date: String,
    summary: String,
    count: Int,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 6.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(7.dp),
    ) {
        Row(
            modifier = Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(DapColors.gold),
            )
            Icon(
                imageVector = Icons.Rounded.CalendarToday,
                contentDescription = null,
                tint = DapColors.gold,
                modifier = Modifier.size(13.dp),
            )
            Text(
                text = date,
                color = DapColors.textPrimary,
                fontSize = 13.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                softWrap = false,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
            if (summary.isNotBlank()) {
                Text(
                    text = summary,
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
            }
        }
        Text(
            text = "$count 张",
            color = DapColors.textMuted,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            maxLines = 1,
            softWrap = false,
            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        )
    }
}

@Composable
private fun ArtistSummaryCard(summary: ArtistSummary) {
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = DapColors.surface,
        border = BorderStroke(0.75.dp, DapColors.border),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            val avatarUrl = summary.avatarUrl
            if (!avatarUrl.isNullOrBlank()) {
                AlbumThumbImage(
                    pathOrUrl = avatarUrl,
                    sizeDp = 46.dp,
                    cornerRadius = 23.dp,
                    contentDescription = summary.name,
                )
            } else {
                Box(
                    modifier = Modifier
                        .size(46.dp)
                        .clip(CircleShape)
                        .background(DapColors.elevated)
                        .border(1.dp, DapColors.gold.copy(alpha = 0.4f), CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Person,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(22.dp),
                    )
                }
            }
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = summary.name,
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if ((summary.albumCount ?: 0) > 0) {
                        Text(
                            text = "${summary.albumCount} 张专辑",
                            color = DapColors.textMuted,
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        )
                    }
                }
                val bio = summary.bio
                if (!bio.isNullOrBlank()) {
                    Text(
                        text = bio,
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        lineHeight = 15.sp,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun ChanpaiLabelsGrid(
    labels: List<LabelCard>,
    totalLabelCount: Int,
    filterQuery: String,
    gridState: LazyGridState,
    bottomContentPadding: Dp = 20.dp,
    onSelectLabel: (LabelCard) -> Unit,
    onGlobalSearch: () -> Unit,
    onClearFilter: () -> Unit,
    onRefresh: () -> Unit,
) {
    if (totalLabelCount == 0) {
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
                    imageVector = Icons.Rounded.Album,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(34.dp),
                )
                Text(
                    text = "暂无发烧厂牌数据",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "点击重新加载同步最新厂牌目录",
                    color = DapColors.textMuted,
                    fontSize = 12.sp,
                    textAlign = TextAlign.Center,
                )
                OutlinedButton(
                    onClick = onRefresh,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.heightIn(min = 44.dp),
                ) {
                    Text(text = "重新加载", color = DapColors.gold, fontSize = 12.sp)
                }
            }
        }
        return
    }

    val uniqueLabels = remember(labels) { labels.distinctBy { it.id } }

    if (uniqueLabels.isEmpty() && filterQuery.isNotBlank()) {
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
                    imageVector = Icons.Rounded.Search,
                    contentDescription = null,
                    tint = DapColors.textMuted,
                    modifier = Modifier.size(32.dp),
                )
                Text(
                    text = "未找到包含「$filterQuery」的厂牌",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    textAlign = TextAlign.Center,
                )
                Text(
                    text = "可直接全局检索全站专辑与艺人曲库",
                    color = DapColors.textMuted,
                    fontSize = 12.sp,
                    textAlign = TextAlign.Center,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = onGlobalSearch,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.bg,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Search,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                        )
                        Spacer(modifier = Modifier.width(5.dp))
                        Text(
                            text = "全站搜专辑",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                    OutlinedButton(
                        onClick = onClearFilter,
                        border = BorderStroke(0.75.dp, DapColors.border),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Text(
                            text = "清空筛选",
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                }
            }
        }
        return
    }

    LazyVerticalGrid(
        columns = GridCells.Fixed(2),
        state = gridState,
        contentPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = bottomContentPadding),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        if (filterQuery.isNotBlank()) {
            item(
                key = "chanpai_local_filter_bar",
                span = { GridItemSpan(maxLineSpan) },
                contentType = "chanpai_filter_bar",
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "匹配 ${uniqueLabels.size}/$totalLabelCount 厂牌",
                        color = DapColors.textSecondary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                        modifier = Modifier.weight(1f),
                    )
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = DapColors.goldMuted,
                        border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.48f)),
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .widthIn(min = 44.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onGlobalSearch),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Search,
                                contentDescription = null,
                                tint = DapColors.gold,
                                modifier = Modifier.size(13.dp),
                            )
                            Text(
                                text = "全站搜「$filterQuery」",
                                color = DapColors.gold,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.widthIn(max = 148.dp),
                            )
                        }
                    }
                }
            }
        }

        items(
            items = uniqueLabels,
            key = { "cat_lbl_${it.id}" },
            contentType = { "label_card" },
        ) { label ->
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = DapColors.surface,
                border = BorderStroke(0.75.dp, DapColors.border),
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .clickable { onSelectLabel(label) },
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(9.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    AlbumThumbImage(
                        pathOrUrl = label.coverUrl,
                        sizeDp = 44.dp,
                        cornerRadius = 7.dp,
                        contentDescription = label.name,
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                text = label.name,
                                color = DapColors.textPrimary,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Icon(
                                imageVector = Icons.Rounded.ChevronRight,
                                contentDescription = null,
                                tint = DapColors.textMuted,
                                modifier = Modifier.size(15.dp),
                            )
                        }
                        Text(
                            text = label.description.ifBlank { "浏览厂牌全部母带专辑" },
                            color = DapColors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 15.sp,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun CatalogPaginationFooter(
    loadedCount: Int,
    hasNextPage: Boolean,
    loadingMore: Boolean,
    loadMoreError: String?,
    onLoadNextPage: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 8.dp, bottom = 18.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (hasNextPage || loadMoreError != null) {
            val isErrorState = loadMoreError != null && !loadingMore
            OutlinedButton(
                onClick = onLoadNextPage,
                enabled = !loadingMore,
                border = BorderStroke(
                    0.75.dp,
                    if (isErrorState) DapColors.amber.copy(alpha = 0.55f) else DapColors.border,
                ),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                when {
                    loadingMore -> {
                        CircularProgressIndicator(
                            color = DapColors.gold,
                            strokeWidth = 1.8.dp,
                            modifier = Modifier.size(14.dp),
                        )
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = "正在加载下一页...",
                            color = DapColors.textPrimary,
                            fontSize = 12.sp,
                        )
                    }

                    isErrorState -> {
                        Icon(
                            imageVector = Icons.Rounded.Refresh,
                            contentDescription = null,
                            tint = DapColors.gold,
                            modifier = Modifier.size(14.dp),
                        )
                        Spacer(modifier = Modifier.width(6.dp))
                        Text(
                            text = "加载下一页失败，点击重试",
                            color = DapColors.gold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }

                    else -> {
                        Text(
                            text = "加载下一页",
                            color = DapColors.gold,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }
            if (isErrorState && loadMoreError.orEmpty().isNotBlank()) {
                Text(
                    text = loadMoreError.orEmpty(),
                    color = DapColors.textSecondary,
                    fontSize = 11.sp,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    textAlign = TextAlign.Center,
                )
            } else {
                Text(
                    text = "已加载 $loadedCount 张专辑 · 下滑自动加载下一页",
                    color = DapColors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
                )
            }
        } else if (loadedCount > 0) {
            Text(
                text = "已加载全部 $loadedCount 张专辑",
                color = DapColors.textMuted,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
            )
        }
    }
}

// ============================================================================
// Loading, Empty, Error & Auth-Required Cards + Direct Login Dialog
// ============================================================================

@Composable
private fun CatalogLoadingView() {
    Box(
        modifier = Modifier.fillMaxSize(),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            CircularProgressIndicator(
                color = DapColors.gold,
                strokeWidth = 2.2.dp,
                modifier = Modifier.size(28.dp),
            )
            Text(
                text = "正在同步在线无损曲库...",
                color = DapColors.textSecondary,
                fontSize = 12.sp,
            )
        }
    }
}

@Composable
private fun CatalogEmptyCard(onRefresh: () -> Unit) {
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
                imageVector = Icons.Rounded.Album,
                contentDescription = null,
                tint = DapColors.textMuted,
                modifier = Modifier.size(34.dp),
            )
            Text(
                text = "当前条件暂无匹配专辑",
                color = DapColors.textPrimary,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "可调整流派、地区、规格筛选或点击刷新",
                color = DapColors.textMuted,
                fontSize = 12.sp,
                textAlign = TextAlign.Center,
            )
            OutlinedButton(
                onClick = onRefresh,
                border = BorderStroke(0.75.dp, DapColors.border),
                shape = RoundedCornerShape(8.dp),
                modifier = Modifier.heightIn(min = 44.dp),
            ) {
                Text(text = "重新加载", color = DapColors.gold, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun CatalogErrorCard(
    message: String,
    onRetry: () -> Unit,
    onOpenLogin: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.danger.copy(alpha = 0.4f)),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.padding(18.dp),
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
                    text = "在线曲库同步失败",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = message,
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    textAlign = TextAlign.Center,
                    lineHeight = 16.sp,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = onRetry,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = DapColors.gold,
                            contentColor = DapColors.bg,
                        ),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Text(text = "重试", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                    }
                    OutlinedButton(
                        onClick = onOpenLogin,
                        border = BorderStroke(0.75.dp, DapColors.border),
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.heightIn(min = 44.dp),
                    ) {
                        Text(text = "检查登录", color = DapColors.textPrimary, fontSize = 12.sp)
                    }
                }
            }
        }
    }
}

@Composable
private fun CatalogAuthRequiredCard(
    onOpenDirectLogin: () -> Unit,
    onOpenWebViewLogin: () -> Unit,
    onRetry: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = DapColors.surface,
            border = BorderStroke(1.dp, DapColors.border),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.padding(20.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(44.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .background(DapColors.goldMuted)
                        .border(0.75.dp, DapColors.gold.copy(alpha = 0.45f), RoundedCornerShape(10.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Lock,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(22.dp),
                    )
                }
                Text(
                    text = "需要登录官网账号",
                    color = DapColors.textPrimary,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "登录后即可浏览曲库、在线试听与下载专辑",
                    color = DapColors.textSecondary,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    textAlign = TextAlign.Center,
                )
                Button(
                    onClick = onOpenDirectLogin,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.bg,
                    ),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Person,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "账号密码登录",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                OutlinedButton(
                    onClick = onOpenWebViewLogin,
                    border = BorderStroke(0.75.dp, DapColors.gold.copy(alpha = 0.45f)),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Language,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "网页登录（支持验证码）",
                        color = DapColors.textPrimary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onRetry)
                        .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "重新检测会话状态",
                        color = DapColors.textMuted,
                        fontSize = 12.sp,
                    )
                }
            }
        }
    }
}

@Composable
private fun SiteDirectLoginDialog(
    onDismiss: () -> Unit,
    onSubmitLogin: (phone: String, password: String) -> Unit,
    onSwitchToWebView: () -> Unit,
) {
    var phone by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var passwordVisible by remember { mutableStateOf(false) }
    var validationError by remember { mutableStateOf<String?>(null) }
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
            border = BorderStroke(1.dp, DapColors.border),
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
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "账号密码登录",
                        color = DapColors.textPrimary,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    IconButton(onClick = onDismiss, modifier = Modifier.size(44.dp)) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "关闭",
                            tint = DapColors.textSecondary,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }

                if (validationError != null) {
                    Text(
                        text = validationError.orEmpty(),
                        color = DapColors.danger,
                        fontSize = 12.sp,
                    )
                }

                OutlinedTextField(
                    value = phone,
                    onValueChange = {
                        phone = it
                        validationError = null
                    },
                    label = { Text("手机号 / 账号", fontSize = 12.sp) },
                    singleLine = true,
                    textStyle = TextStyle(
                        color = DapColors.textPrimary,
                        fontSize = 13.sp,
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                    ),
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Phone,
                        imeAction = ImeAction.Next,
                    ),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = DapColors.gold,
                        unfocusedBorderColor = DapColors.border,
                        focusedTextColor = DapColors.textPrimary,
                        unfocusedTextColor = DapColors.textPrimary,
                        focusedLabelColor = DapColors.gold,
                        unfocusedLabelColor = DapColors.textSecondary,
                        cursorColor = DapColors.gold,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )

                OutlinedTextField(
                    value = password,
                    onValueChange = {
                        password = it
                        validationError = null
                    },
                    label = { Text("登录密码", fontSize = 12.sp) },
                    singleLine = true,
                    visualTransformation = if (passwordVisible) {
                        VisualTransformation.None
                    } else {
                        PasswordVisualTransformation()
                    },
                    trailingIcon = {
                        IconButton(
                            onClick = { passwordVisible = !passwordVisible },
                            modifier = Modifier.size(44.dp),
                        ) {
                            Icon(
                                imageVector = if (passwordVisible) {
                                    Icons.Rounded.VisibilityOff
                                } else {
                                    Icons.Rounded.Visibility
                                },
                                contentDescription = if (passwordVisible) "隐藏密码" else "显示密码",
                                tint = DapColors.textSecondary,
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    },
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Password,
                        imeAction = ImeAction.Done,
                    ),
                    keyboardActions = KeyboardActions(
                        onDone = {
                            if (phone.isBlank() || password.isEmpty()) {
                                validationError = "请输入手机号和登录密码"
                            } else {
                                onSubmitLogin(phone.trim(), password)
                            }
                        },
                    ),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = DapColors.gold,
                        unfocusedBorderColor = DapColors.border,
                        focusedTextColor = DapColors.textPrimary,
                        unfocusedTextColor = DapColors.textPrimary,
                        focusedLabelColor = DapColors.gold,
                        unfocusedLabelColor = DapColors.textSecondary,
                        cursorColor = DapColors.gold,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                )

                Button(
                    onClick = {
                        if (phone.isBlank() || password.isEmpty()) {
                            validationError = "请输入手机号和登录密码"
                        } else {
                            onSubmitLogin(phone.trim(), password)
                        }
                    },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = DapColors.gold,
                        contentColor = DapColors.bg,
                    ),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Text(
                        text = "登录",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }

                OutlinedButton(
                    onClick = onSwitchToWebView,
                    border = BorderStroke(0.75.dp, DapColors.border),
                    shape = RoundedCornerShape(8.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Language,
                        contentDescription = null,
                        tint = DapColors.gold,
                        modifier = Modifier.size(15.dp),
                    )
                    Spacer(modifier = Modifier.width(6.dp))
                    Text(
                        text = "遇到验证码？使用网页登录",
                        color = DapColors.textSecondary,
                        fontSize = 12.sp,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

// ============================================================================
// Unified CJK Local Library Owned / Upgrade Spec Comparison Helpers
// ============================================================================

internal fun has24BitSpecToken(raw: String?): Boolean {
    val text = raw.orEmpty().trim()
    if (text.isEmpty()) return false
    return BIT_24_SPEC_RE.containsMatchIn(text) || PCM_PAIR_RE.find(text)?.groupValues?.getOrNull(1) == "24"
}

private fun foldFullWidthAndTradCjk(raw: String): String {
    val sb = StringBuilder(raw.length)
    for (ch in raw) {
        when {
            ch == '\u3000' -> sb.append(' ')
            ch in '\uFF01'..'\uFF5E' -> sb.append((ch.code - 0xFEE0).toChar())
            else -> sb.append(TRAD_TO_SIMP_MAP[ch] ?: ch)
        }
    }
    return sb.toString()
}

private fun stripBookTitleQuotesFast(raw: String): String {
    var hasQuote = false
    for (ch in raw) {
        if (ch == '《' || ch == '》' || ch == '〈' || ch == '〉' || ch == '「' || ch == '」' || ch == '『' || ch == '』') {
            hasQuote = true
            break
        }
    }
    if (!hasQuote) return raw
    val sb = StringBuilder(raw.length)
    for (ch in raw) {
        if (ch != '《' && ch != '》' && ch != '〈' && ch != '〉' && ch != '「' && ch != '」' && ch != '『' && ch != '』') {
            sb.append(ch)
        }
    }
    return sb.toString()
}

private fun retainLettersAndDigitsFast(raw: String): String {
    val sb = StringBuilder(raw.length)
    var i = 0
    while (i < raw.length) {
        val cp = raw.codePointAt(i)
        if (Character.isLetterOrDigit(cp)) {
            sb.appendCodePoint(cp)
        }
        i += Character.charCount(cp)
    }
    return sb.toString()
}

internal fun splitArtistAndAlbumTitle(rawTitle: String, rawArtist: String = ""): Pair<String, String> {
    val cleanTitle = foldFullWidthAndTradCjk(rawTitle).trim()
    val cleanArtist = foldFullWidthAndTradCjk(rawArtist).trim()
    var hasDash = false
    for (ch in cleanTitle) {
        if (ch == '-' || ch == '—' || ch == '–' || ch == '－') {
            hasDash = true
            break
        }
    }
    if (hasDash) {
        val m = ARTIST_TITLE_SPLIT_RE.matchEntire(cleanTitle)
        if (m != null) {
            val left = m.groupValues[1].trim()
            val right = stripBookTitleQuotesFast(m.groupValues[2].trim()).trim()
            val looksLikeArtistPrefix = cleanArtist.isEmpty() ||
                normalizeCjkAlbumMatchKey(left) == normalizeCjkAlbumMatchKey(cleanArtist) ||
                (m.groupValues[2].contains('《') && left.length in 1..20)
            if (looksLikeArtistPrefix && left.isNotEmpty() && right.isNotEmpty() && !YEAR_4_DIGIT_RE.matches(left)) {
                return (if (cleanArtist.isNotEmpty()) cleanArtist else left) to right
            }
        }
    }
    return cleanArtist to stripBookTitleQuotesFast(cleanTitle).trim()
}

internal fun normalizeCjkAlbumMatchKey(raw: String): String {
    if (raw.isEmpty()) return ""
    val sb = StringBuilder(raw.length)
    var hasBracket = false
    for (ch in raw) {
        val mapped = when {
            ch == '\u3000' -> ' '
            ch in '\uFF01'..'\uFF5E' -> (ch.code - 0xFEE0).toChar()
            ch == '《' || ch == '》' || ch == '〈' || ch == '〉' ||
                ch == '「' || ch == '」' || ch == '『' || ch == '』' -> ' '
            else -> TRAD_TO_SIMP_MAP[ch] ?: ch
        }
        val lc = if (mapped in 'A'..'Z') (mapped.code + 32).toChar() else mapped.lowercaseChar()
        if (lc == '(' || lc == '[' || lc == '【') {
            hasBracket = true
        }
        sb.append(lc)
    }
    val base = sb.toString().trim()
    if (base.isEmpty()) return ""
    if (!hasBracket) {
        return retainLettersAndDigitsFast(base)
    }
    val stripped = retainLettersAndDigitsFast(base.replace(BRACKET_SPEC_RE, " "))
    return stripped.ifEmpty { retainLettersAndDigitsFast(base) }
}

private fun normalizeAlbumMatchKey(raw: String): String = normalizeCjkAlbumMatchKey(raw)

internal fun computeOwnedDigestCatalogScore(digest: OwnedAlbumDigest): Int {
    val tierIsHires = digest.resTier.equals("hires", ignoreCase = true) ||
        digest.resTier.equals("dsd", ignoreCase = true)
    val computedScore = computeCatalogSpecScore(
        badge = digest.formatBadge,
        sampleRate = digest.sampleRate,
        bitDepth = digest.bitDepth,
        isHires = tierIsHires,
    )
    return if (computedScore > 0) {
        computedScore
    } else if (digest.specScore > 0L) {
        when {
            digest.specScore >= 1_000_000_000L -> 800
            digest.specScore >= 800_000L -> 680
            else -> 400
        }
    } else {
        0
    }
}

private fun scorePcmSpec(bitDepth: Int, sampleRateHz: Int): Int {
    if (bitDepth >= 24) {
        return when {
            sampleRateHz >= 350_000 -> 760
            sampleRateHz >= 170_000 -> 720
            sampleRateHz >= 92_000 -> 680
            sampleRateHz >= 80_000 -> 660
            sampleRateHz >= 47_000 -> 620
            else -> 600
        }
    }
    if (bitDepth >= 16) {
        return if (sampleRateHz >= 47_000) 420 else 400
    }
    return 0
}

internal fun computeCatalogSpecScore(
    badge: String?,
    sampleRate: Int = 0,
    bitDepth: Int = 0,
    isHires: Boolean = false,
): Int {
    val numericScore = when {
        sampleRate >= 22_000_000 -> 950
        sampleRate >= 11_000_000 -> 900
        sampleRate >= 5_500_000 -> 850
        sampleRate >= 2_500_000 || bitDepth == 1 -> 800
        bitDepth >= 16 -> scorePcmSpec(bitDepth, sampleRate)
        sampleRate >= 80_000 -> scorePcmSpec(24, sampleRate)
        sampleRate >= 44_000 -> scorePcmSpec(16, sampleRate)
        else -> 0
    }

    val text = badge.orEmpty().trim().lowercase(Locale.US)
    val badgeScore = if (text.isNotEmpty()) {
        when {
            text.contains("dsd512") || text.contains("dsd 512") || text.contains("22.5m") -> 950
            text.contains("dsd256") || text.contains("dsd 256") || text.contains("11.2m") -> 900
            text.contains("dsd128") || text.contains("dsd 128") || text.contains("5.6m") -> 850
            text.contains("dsd") || text.contains("sacd") || text.contains("dsf") || text.contains("dff") -> 800
            text.contains("dxd") -> 760
            else -> {
                val pair = PCM_PAIR_RE.find(text)
                if (pair != null) {
                    val bits = pair.groupValues[1].toIntOrNull() ?: 16
                    val hz = ((pair.groupValues[2].toDoubleOrNull() ?: 44.1) * 1000.0).toInt()
                    scorePcmSpec(bits, hz)
                } else {
                    val khz = KHZ_RE.find(text)
                    if (khz != null) {
                        val hz = ((khz.groupValues[1].toDoubleOrNull() ?: 96.0) * 1000.0).toInt()
                        scorePcmSpec(24, hz)
                    } else if (has24BitSpecToken(text) || text.contains("hires") || text.contains("hi-res") || text.contains("mqa")) {
                        620
                    } else if (text.contains("16bit") || text.contains("flac") || text.contains("wav") || text.contains("aiff") || text.contains("alac") || text.contains("ape")) {
                        if (isHires) 600 else 400
                    } else if (text.contains("mp3") || text.contains("aac")) {
                        200
                    } else {
                        0
                    }
                }
            }
        }
    } else if (isHires) {
        600
    } else {
        0
    }

    return maxOf(numericScore, badgeScore)
}

private fun matchesCollectorMode(
    badge: LocalMatchBadgeInfo,
    collectorFilter: CollectorFilter,
): Boolean = when (collectorFilter) {
    CollectorFilter.ALL -> true
    CollectorFilter.HIDE_OWNED -> !badge.owned
    CollectorFilter.UPGRADE_ONLY -> badge.upgradeable
}

private fun khzTextToSampleRateHz(rawKhz: String): Int {
    val value = rawKhz.toDoubleOrNull() ?: return 0
    return when {
        value in 43.9..44.3 -> 44_100
        value in 47.9..48.1 -> 48_000
        value in 87.9..88.4 -> 88_200
        value in 95.9..96.1 -> 96_000
        value in 175.9..176.6 -> 176_400
        value in 191.9..192.1 -> 192_000
        value in 351.9..353.0 -> 352_800
        value in 383.9..384.2 -> 384_000
        else -> (value * 1000.0).roundToInt()
    }
}

private fun extractCompactCodecToken(text: String): String {
    val upper = text.uppercase(Locale.US)
    return when {
        upper.contains("DSD512") || upper.contains("DSD 512") -> "DSD512"
        upper.contains("DSD256") || upper.contains("DSD 256") -> "DSD256"
        upper.contains("DSD128") || upper.contains("DSD 128") -> "DSD128"
        upper.contains("DSD64") || upper.contains("DSD 64") -> "DSD64"
        upper.contains("SACD") -> "SACD"
        upper.contains("DSD") || upper.contains("DSF") || upper.contains("DFF") -> "DSD64"
        upper.contains("DXD") -> "DXD"
        upper.contains("MQA") -> "MQA"
        upper.contains("FLAC") -> "FLAC"
        upper.contains("WAV") -> "WAV"
        upper.contains("AIFF") -> "AIFF"
        upper.contains("ALAC") -> "ALAC"
        upper.contains("APE") -> "APE"
        upper.contains("MP3") -> "MP3"
        upper.contains("AAC") -> "AAC"
        else -> ""
    }
}

private fun parseCatalogCoverAudioSpec(rawBadge: String, isHires: Boolean): CoverAudioSpec? {
    val trimmed = rawBadge.trim()
    if (trimmed.isEmpty()) return null
    val lower = trimmed.lowercase(Locale.US)

    when {
        lower.contains("dsd512") || lower.contains("dsd 512") || lower.contains("22.5m") ->
            return CoverAudioSpec(format = "DSD512", sampleRate = 22_579_200, bitDepth = 1)
        lower.contains("dsd256") || lower.contains("dsd 256") || lower.contains("11.2m") ->
            return CoverAudioSpec(format = "DSD256", sampleRate = 11_289_600, bitDepth = 1)
        lower.contains("dsd128") || lower.contains("dsd 128") || lower.contains("5.6m") ->
            return CoverAudioSpec(format = "DSD128", sampleRate = 5_644_800, bitDepth = 1)
        lower.contains("sacd") ->
            return CoverAudioSpec(format = "SACD", sampleRate = 2_822_400, bitDepth = 1)
        lower.contains("dsd") || lower.contains("dsf") || lower.contains("dff") ->
            return CoverAudioSpec(format = "DSD64", sampleRate = 2_822_400, bitDepth = 1)
    }

    val codec = extractCompactCodecToken(trimmed)

    val pcmPair = PCM_PAIR_RE.find(trimmed)
    if (pcmPair != null) {
        val bits = pcmPair.groupValues[1].toIntOrNull() ?: 16
        val sr = khzTextToSampleRateHz(pcmPair.groupValues[2])
        if (sr > 0) {
            return CoverAudioSpec(format = codec.ifEmpty { "PCM" }, sampleRate = sr, bitDepth = bits)
        }
    }

    val khzMatch = KHZ_RE.find(trimmed)
    if (khzMatch != null) {
        val sr = khzTextToSampleRateHz(khzMatch.groupValues[1])
        val bits = if (has24BitSpecToken(trimmed)) 24 else 0
        if (sr > 0) {
            return CoverAudioSpec(format = codec.ifEmpty { "PCM" }, sampleRate = sr, bitDepth = bits)
        }
    }

    val fallbackBitDepth = if (isHires || has24BitSpecToken(trimmed) || codec == "DXD" || codec == "MQA") 24 else 0
    val fallbackFormat = when {
        codec.isNotEmpty() -> codec
        has24BitSpecToken(trimmed) -> "24bit"
        isHires || lower.contains("hi-res") || lower.contains("hires") -> "Hi-Res"
        else -> trimmed.take(10)
    }
    return CoverAudioSpec(format = fallbackFormat, sampleRate = 0, bitDepth = fallbackBitDepth)
}

internal fun buildLocalOwnedLookupIndex(ownedDigests: List<OwnedAlbumDigest>): LocalOwnedLookupIndex {
    if (ownedDigests.isEmpty()) return LocalOwnedLookupIndex()
    val map = HashMap<String, LocalOwnedEntry>(ownedDigests.size * 4)
    val byId = HashMap<String, LocalOwnedEntry>(ownedDigests.size * 2)

    fun register(key: String, entry: LocalOwnedEntry) {
        if (key.isEmpty()) return
        val prev = map[key]
        if (
            prev == null ||
            entry.maxScore > prev.maxScore ||
            (entry.maxScore == prev.maxScore && entry.bestDigest.specScore > prev.bestDigest.specScore)
        ) {
            map[key] = entry
        }
    }

    for (digest in ownedDigests) {
        val score = computeOwnedDigestCatalogScore(digest)
        val entry = LocalOwnedEntry(maxScore = score, bestDigest = digest)
        if (digest.albumId.isNotBlank()) {
            byId[digest.albumId] = entry
        }

        // Index normalized cross-edition workKey directly (`artist::title` or `title`)
        val workKey = digest.workKey.trim()
        if (workKey.isNotEmpty()) {
            register(workKey, entry)
            val sepIdx = workKey.indexOf("::")
            if (sepIdx >= 0) {
                val wkArtist = normalizeCjkAlbumMatchKey(workKey.substring(0, sepIdx))
                val wkTitle = normalizeCjkAlbumMatchKey(workKey.substring(sepIdx + 2))
                if (wkArtist.isNotEmpty() && wkTitle.isNotEmpty()) {
                    register("$wkArtist::$wkTitle", entry)
                    register("$wkArtist$wkTitle", entry)
                }
                if (wkTitle.isNotEmpty() && !YEAR_4_DIGIT_RE.matches(wkTitle)) {
                    register(wkTitle, entry)
                }
            } else {
                val wkNorm = normalizeCjkAlbumMatchKey(workKey)
                if (wkNorm.isNotEmpty() && !YEAR_4_DIGIT_RE.matches(wkNorm)) {
                    register(wkNorm, entry)
                }
            }
        }

        val (artistPart, titlePart) = splitArtistAndAlbumTitle(digest.title, digest.artist)
        val titleKey = normalizeAlbumMatchKey(titlePart)
        val rawTitleKey = normalizeAlbumMatchKey(digest.title)
        val isGenericYearOnly = YEAR_4_DIGIT_RE.matches(titleKey)
        if (!isGenericYearOnly) {
            register(titleKey, entry)
        }
        if (rawTitleKey != titleKey && !YEAR_4_DIGIT_RE.matches(rawTitleKey)) {
            register(rawTitleKey, entry)
        }
        if (artistPart.isNotBlank() && artistPart != "未知艺人" && artistPart != "群星") {
            val artistKey = normalizeAlbumMatchKey(artistPart)
            if (artistKey.isNotEmpty() && titleKey.isNotEmpty()) {
                register("$artistKey::$titleKey", entry)
                register("$artistKey$titleKey", entry)
            }
        }
    }
    return LocalOwnedLookupIndex(byKey = map, byAlbumId = byId)
}

internal fun resolveLocalMatchBadge(
    album: AlbumCard,
    localLookup: LocalOwnedLookupIndex,
    liveLookupAuthoritative: Boolean,
): LocalMatchBadgeInfo {
    // Evaluate live ownedAlbumDigests lookup FIRST whenever initialized/loaded so deleting a
    // local album removes stale "已入库"/"可洗版" badges on cached catalog pages in 0ms.
    if (liveLookupAuthoritative) {
        if (localLookup.isEmpty()) {
            return LocalMatchBadgeInfo(owned = false, upgradeable = false)
        }
        val (artistPart, titlePart) = splitArtistAndAlbumTitle(album.title, album.artist)
        val titleKey = normalizeAlbumMatchKey(titlePart)
        val artistKey = normalizeAlbumMatchKey(artistPart)
        val byKey = localLookup.byKey
        val match = when {
            artistKey.isNotEmpty() && titleKey.isNotEmpty() ->
                byKey["$artistKey::$titleKey"]
                    ?: byKey["$artistKey$titleKey"]
                    ?: if (!YEAR_4_DIGIT_RE.matches(titleKey)) byKey[titleKey] else null
            titleKey.isNotEmpty() && !YEAR_4_DIGIT_RE.matches(titleKey) ->
                byKey[titleKey]
            else -> null
        } ?: return LocalMatchBadgeInfo(owned = false, upgradeable = false)
        val onlineScore = computeCatalogSpecScore(album.formatBadge, 0, 0, album.isHires)
        val upgradeable = match.maxScore > 0 && onlineScore > match.maxScore + 40
        return LocalMatchBadgeInfo(owned = true, upgradeable = upgradeable)
    }

    // Cold-start fallback strictly before ownedAlbumDigests has loaded its initial snapshot
    if (album.upgradeAvailable) {
        return LocalMatchBadgeInfo(owned = true, upgradeable = true)
    }
    if (album.ownedInLocal) {
        return LocalMatchBadgeInfo(owned = true, upgradeable = false)
    }
    return LocalMatchBadgeInfo(owned = false, upgradeable = false)
}
