package net.cnhifi.hiresdap.state

import androidx.compose.runtime.Immutable
import net.cnhifi.hiresdap.ui.components.extractEditionTag
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import org.json.JSONArray
import org.json.JSONObject

// ============================================================================
// Navigation, UI Preferences, Toast & Ephemeral Auth WebView Models
// ============================================================================

enum class DapTab(val label: String) {
    CATALOG("精选"),
    DOWNLOADS("下载"),
    LIBRARY("曲库"),
    STORAGE("存储"),
    SETTINGS("设置"),
}

@Immutable
data class NavReturnTarget(
    val tab: DapTab,
    val nowPlayingExpanded: Boolean = false,
    val librarySubTab: String? = null,
    val enteredLibraryAlbumId: String? = null,
    val previousLibraryAlbum: LocalAlbum? = null,
    val enteredStoragePath: String? = null,
    val previousStoragePath: String? = null,
)

@Immutable
data class UiPrefs(
    val pureBlackMode: Boolean = false,
    val bottomThumbMode: Boolean = false,
    val splitDeckMode: Boolean = false,
    val zeroImageTrackMode: Boolean = false,
    val peakMeterEnabled: Boolean = true,
    val hardwareMediaKeysEnabled: Boolean = true,
    val quickNowPlayingDelete: Boolean = false,
)

enum class ToastTone {
    INFO,
    SUCCESS,
    WARNING,
    ERROR,
}

@Immutable
data class ToastMessage(
    val id: Long,
    val text: String,
    val tone: ToastTone = ToastTone.INFO,
    val createdAtMs: Long = System.currentTimeMillis(),
)

enum class AuthWebViewMode(val wireValue: String) {
    SITE("site"),
    BAIDU("baidu"),
}

@Immutable
data class AuthWebViewRequest(
    val mode: AuthWebViewMode,
    val initialUrl: String,
    val title: String,
    val hint: String,
)

class DapNativeException(
    val code: String,
    override val message: String,
) : RuntimeException(message) {
    val isSiteAuthRequired: Boolean
        get() = code.equals("SITE_AUTH_REQUIRED", ignoreCase = true) ||
            code.equals("SiteAuthRequired", ignoreCase = true)

    val isBaiduLoginRequired: Boolean
        get() = code.equals("NEED_BAIDU_LOGIN", ignoreCase = true) ||
            code.equals("BaiduAuthRequired", ignoreCase = true) ||
            code.equals("NEED_CAPTCHA", ignoreCase = true)

    val isWrongPassword: Boolean
        get() = code.equals("NEED_PASSWORD", ignoreCase = true) ||
            code.equals("WrongArchivePassword", ignoreCase = true)
}

// ============================================================================
// Online Hi-Res Catalog & Auth DTOs (1:1 with Rust `models.rs`)
// ============================================================================

enum class CatalogSection(val wireValue: String, val label: String) {
    Home("Home", "首页推荐"),
    Hires("Hires", "Hi-Res"),
    Class("Class", "DSD & WAV"),
    Chanpai("Chanpai", "发烧厂牌"),
    FreeAudition("FreeAudition", "首页推荐"),
    Latest("Latest", "每日上新"),
    Search("Search", "搜索");

    companion object {
        fun fromWire(value: String?): CatalogSection =
            entries.firstOrNull { it.wireValue.equals(value, ignoreCase = true) } ?: Home
    }
}

@Immutable
data class SiteAuthStatus(
    val loggedIn: Boolean = false,
    val phoneMasked: String? = null,
    val checkedAt: Long = 0L,
)

@Immutable
data class BaiduConfig(
    val appKey: String = "",
    val hasSecretKey: Boolean = false,
    val appDirName: String = "HiResDesk",
)

@Immutable
data class BaiduAuthStatus(
    val configured: Boolean = false,
    val oauthConnected: Boolean = false,
    val webSessionReady: Boolean = false,
    val userName: String? = null,
    val vipType: Int = 0,
    val totalBytes: Long = 0L,
    val usedBytes: Long = 0L,
)

@Immutable
data class FilterOption(
    val label: String,
    val paramName: String,
    val paramValue: String,
    val active: Boolean = false,
)

@Immutable
data class FilterGroup(
    val title: String,
    val options: List<FilterOption> = emptyList(),
)

@Immutable
data class ArtistSummary(
    val name: String,
    val avatarUrl: String? = null,
    val albumCount: Int? = null,
    val bio: String? = null,
)

@Immutable
data class AlbumCard(
    val id: String,
    val title: String,
    val artist: String,
    val coverUrl: String,
    val formatBadge: String,
    val isHires: Boolean = false,
    val isVipExclusive: Boolean = false,
    val isFree: Boolean = false,
    val updateDate: String? = null,
    val detailUrl: String = "",
    val ownedInLocal: Boolean = false,
    val upgradeAvailable: Boolean = false,
    val localSpecSummary: String? = null,
)

@Immutable
data class LatestDayGroup(
    val date: String,
    val summary: String,
    val items: List<AlbumCard> = emptyList(),
)

@Immutable
data class LabelCard(
    val id: String,
    val name: String,
    val coverUrl: String,
    val description: String,
    val url: String,
)

@Immutable
data class CatalogPage(
    val section: CatalogSection = CatalogSection.Home,
    val items: List<AlbumCard> = emptyList(),
    val latestGroups: List<LatestDayGroup> = emptyList(),
    val labels: List<LabelCard> = emptyList(),
    val filterGroups: List<FilterGroup> = emptyList(),
    val artistSummary: ArtistSummary? = null,
    val nextCursorUrl: String? = null,
    val fetchedAt: Long = 0L,
    val fromCache: Boolean = false,
)

@Immutable
data class AuditionTrack(
    val title: String,
    val artist: String,
    val url: String,
    val coverUrl: String? = null,
    val shareUrl: String? = null,
    val sharePwd: String? = null,
    val fsId: Long? = null,
    val isCloudStream: Boolean = false,
)

@Immutable
data class DownloadLink(
    val label: String,
    val url: String,
    val shareId: String? = null,
    val pwd: String? = null,
)

@Immutable
data class AlbumDetail(
    val id: String,
    val title: String,
    val artist: String,
    val coverUrl: String,
    val formatSpec: String,
    val priceText: String? = null,
    val specs: List<Pair<String, String>> = emptyList(),
    val descriptionHtml: String = "",
    val descriptionText: String = "",
    val auditionTracks: List<AuditionTrack> = emptyList(),
    val downloadLinks: List<DownloadLink> = emptyList(),
    val unzipPassword: String? = null,
    val detailUrl: String = "",
    val tracklist: List<String> = emptyList(),
    val ownedInLocal: Boolean = false,
    val upgradeAvailable: Boolean = false,
    val localFormatBadge: String? = null,
)

@Immutable
data class BaiduShareFileEntry(
    val fsId: Long,
    val filename: String,
    val path: String,
    val size: Long,
    val isDir: Boolean = false,
    val isAudio: Boolean = false,
    val isArchive: Boolean = false,
    val formatLabel: String = "",
)

@Immutable
data class BaiduSharePreview(
    val shareUrl: String,
    val shareId: String,
    val uk: String,
    val files: List<BaiduShareFileEntry> = emptyList(),
    val audioCount: Int = 0,
    val archiveCount: Int = 0,
    val totalBytes: Long = 0L,
    val hasDirectAudio: Boolean = false,
)

@Immutable
data class NewReleaseNotice(
    val latestDate: String,
    val newCount: Int,
    val latestTitles: List<String> = emptyList(),
)

// ============================================================================
// Downloads Pipeline DTOs
// ============================================================================

enum class TaskStage(val wireValue: String, val label: String) {
    Queued("Queued", "排队中"),
    Parsing("Parsing", "解析链接"),
    Transferring("Transferring", "转存中"),
    FetchingLink("FetchingLink", "获取直链"),
    Downloading("Downloading", "高速下载"),
    Verifying("Verifying", "完整性校验"),
    Extracting("Extracting", "无损解压"),
    Importing("Importing", "扫描入库"),
    Cleaning("Cleaning", "整理入库"),
    Completed("Completed", "已完成"),
    Paused("Paused", "已暂停"),
    NeedPassword("NeedPassword", "需要密码"),
    NeedBaiduLogin("NeedBaiduLogin", "需同步网盘凭证"),
    Failed("Failed", "任务失败");

    val isActive: Boolean
        get() = this == Queued ||
            this == Parsing ||
            this == Transferring ||
            this == FetchingLink ||
            this == Downloading ||
            this == Verifying ||
            this == Extracting ||
            this == Importing ||
            this == Cleaning

    companion object {
        fun fromWire(value: String?): TaskStage =
            entries.firstOrNull { it.wireValue.equals(value, ignoreCase = true) } ?: Failed
    }
}

@Immutable
data class DownloadTask(
    val id: String,
    val albumId: String,
    val albumTitle: String,
    val artist: String,
    val coverUrl: String,
    val formatBadge: String,
    val shareUrl: String,
    val sharePwd: String? = null,
    val unzipPassword: String? = null,
    val targetDir: String = "",
    val outputDir: String? = null,
    val stage: TaskStage = TaskStage.Queued,
    val progress: Double = 0.0,
    val speedBytesPerSec: Long = 0L,
    val downloadedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val etaSeconds: Long? = null,
    val message: String = "",
    val errorDetail: String? = null,
    val cloudTempPath: String? = null,
    val localArchivePaths: List<String> = emptyList(),
    val selectedFsIds: List<Long>? = null,
    val selectedTrackNames: List<String>? = null,
    val importedAlbumIds: List<String> = emptyList(),
    val syncToDap: Boolean = false,
    val dapSynced: Boolean = false,
    val createdAt: Long = 0L,
    val updatedAt: Long = 0L,
)

// ============================================================================
// Local Library, Playlist & Audio Analysis DTOs
// ============================================================================

@Immutable
data class LocalAlbum(
    val id: String,
    val title: String,
    val artist: String,
    val formatBadge: String,
    val sampleRate: Int,
    val bitDepth: Int,
    val coverPath: String? = null,
    val coverUpdatedAt: Long = 0L,
    val folderPath: String = "",
    val trackCount: Int = 0,
    val totalDurationSecs: Double = 0.0,
    val isFavorite: Boolean = false,
    val addedAt: Long = 0L,
    val playCount: Int = 0,
    val editionTag: String? = null,
    val discCount: Int = 1,
    val releaseYear: Int? = null,
    val edition: String = "",
    val workKey: String = "",
    val albumArtist: String = "",
    val sourceType: String = "folder",
    val resTier: String = "",
    val container: String = "",
    val composer: String = "",
    val label: String = "",
    val catalogNo: String = "",
    val officialDr: Int = 0,
    val lastPlayedAt: Long = 0L,
)

@Immutable
data class LibraryArtistSummary(
    val name: String,
    val albumCount: Int = 0,
    val trackCount: Int = 0,
    val coverPath: String? = null,
)

@Immutable
data class PlayHistoryEntry(
    val id: Long = 0L,
    val trackKey: String,
    val filePath: String,
    val cuePath: String? = null,
    val title: String,
    val artist: String = "",
    val albumTitle: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val format: String = "",
    val playedAt: Long = 0L,
    val listenedSecs: Double = 0.0,
)

@Immutable
data class TrackPlayStat(
    val trackKey: String,
    val filePath: String,
    val cuePath: String? = null,
    val title: String,
    val artist: String = "",
    val albumTitle: String = "",
    val playCount: Int = 0,
    val skipCount: Int = 0,
    val lastPlayedAt: Long = 0L,
    val totalListenedSecs: Double = 0.0,
)

@Immutable
data class LibraryFolderEntry(
    val path: String,
    val name: String,
    val subFolderCount: Int = 0,
    val albumCount: Int = 0,
    val trackCount: Int = 0,
    val coverPath: String? = null,
)

@Immutable
data class LibraryFolderView(
    val currentPath: String = "",
    val parentPath: String? = null,
    val subFolders: List<LibraryFolderEntry> = emptyList(),
    val albums: List<LocalAlbum> = emptyList(),
)

@Immutable
data class BatchDeleteSummary(
    val removedTrackIds: List<String> = emptyList(),
    val removedAlbumIds: List<String> = emptyList(),
    val updatedAlbums: List<LocalAlbum> = emptyList(),
    val filesDeleted: Int = 0,
    val sharedCuePreserved: Boolean = false,
    val deletedPhysicalPaths: List<String> = emptyList(),
    val invalidatedCoverUris: List<String> = emptyList(),
)

@Immutable
data class LibraryDeleteResult(
    val deletedAlbumId: String? = null,
    val deletedTrackId: String? = null,
    val albumRemoved: Boolean = false,
    val filesDeleted: Int = 0,
    val folderRemoved: Boolean = false,
    val sharedCuePreserved: Boolean = false,
    val updatedAlbum: LocalAlbum? = null,
    val deletedPhysicalPaths: List<String> = emptyList(),
    val invalidatedCoverUris: List<String> = emptyList(),
)

@Immutable
data class OwnedAlbumDigest(
    val albumId: String,
    val title: String,
    val artist: String,
    val workKey: String = "",
    val formatBadge: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val resTier: String = "",
    val specScore: Long = 0L,
    val folderPath: String = "",
    val coverPath: String? = null,
    val trackCount: Int = 0,
) {
    fun toFallbackLocalAlbum(): LocalAlbum = LocalAlbum(
        id = albumId,
        title = title,
        artist = artist,
        formatBadge = formatBadge,
        sampleRate = sampleRate,
        bitDepth = bitDepth,
        coverPath = coverPath,
        folderPath = folderPath,
        trackCount = trackCount,
        workKey = workKey,
        resTier = resTier,
    )
}

/**
 * Rust-aligned album spec ranking score (`db.rs:list_owned_album_digests`):
 * `dsdBonus(100_000_000L) + sampleRate * 10L + bitDepth`.
 */
fun computeAlignedAlbumSpecScore(
    formatBadge: String,
    sampleRate: Int,
    bitDepth: Int,
): Long {
    val upper = formatBadge.uppercase(java.util.Locale.ROOT)
    val isDsd = upper.contains("DSD") ||
        upper.contains("SACD") ||
        upper.contains("DSF") ||
        upper.contains("DFF") ||
        upper.contains("DST") ||
        sampleRate >= 2_822_400
    val dsdBonus = if (isDsd) 100_000_000L else 0L
    return dsdBonus + sampleRate.toLong().coerceAtLeast(0L) * 10L + bitDepth.toLong().coerceAtLeast(0L)
}

private val LOOKUP_LEADING_BRACKET_TAG_RE = Regex("^(?:\\s*【[^】]*】\\s*)+")
private val LOOKUP_TRAILING_DATE_RE = Regex("\\s+\\d{4}[-./]\\d{1,2}[-./]\\d{1,2}$")
private val LOOKUP_TRAILING_SPEC_OR_DISC_TAG_RE = Regex(
    "(?i)\\s*(?:\\[[^]]*]|\\((?:cd\\s*\\d+|disc\\s*\\d+|disk\\s*\\d+|flac[^)]*|wav[^)]*|dsd[^)]*|sacd[^)]*|hi-?res[^)]*|24[-/ ]?\\d+[^)]*|16[-/ ]?\\d+[^)]*)\\)|（(?:cd\\s*\\d+|disc\\s*\\d+|flac[^）]*|wav[^）]*|dsd[^）]*|sacd[^）]*)）|\\b(?:cd|disc|disk)\\s*\\d+)\\s*$",
)
private val LOOKUP_TITLE_PUNCT_NORMALIZE_RE = Regex("[\\s·•._\\-—–/\\\\:：]+")

internal fun canonicalizeAndroidStoragePathPreservingCase(path: String?): String {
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

internal fun normalizeStorageDirKey(path: String?): String =
    canonicalizeAndroidStoragePathPreservingCase(path).lowercase(java.util.Locale.US)

internal fun stripAlbumTitleForLookup(rawTitle: String?, artistHint: String? = null): String {
    var cur = rawTitle.orEmpty().trim()
    if (cur.isEmpty()) return ""
    cur = cur.replace(LOOKUP_LEADING_BRACKET_TAG_RE, "").trim()

    val artist = artistHint.orEmpty().trim()
    if (artist.isNotEmpty()) {
        val afterArtist = cur.stripPrefixIgnoreCaseSafe(artist)?.trimStart()
        if (afterArtist != null &&
            (afterArtist.startsWith("-") || afterArtist.startsWith("—") || afterArtist.startsWith("–") || afterArtist.startsWith(":"))
        ) {
            cur = afterArtist.drop(1).trim()
        }
    }

    var prev: String
    do {
        prev = cur
        cur = cur.replace(LOOKUP_TRAILING_SPEC_OR_DISC_TAG_RE, "").trim()
        cur = cur.replace(LOOKUP_TRAILING_DATE_RE, "").trim()
    } while (cur != prev && cur.isNotEmpty())

    return cur
        .lowercase(java.util.Locale.US)
        .replace("《", "")
        .replace("》", "")
        .replace(LOOKUP_TITLE_PUNCT_NORMALIZE_RE, " ")
        .trim()
}

private fun isVolumeRootPathKey(normDir: String): Boolean {
    if (normDir.isEmpty() || normDir == "/" || normDir == "/storage" || normDir == "/storage/emulated" || normDir == "/storage/emulated/0") {
        return true
    }
    // Reject bare `/storage/<uuid>` or `/mnt/<vol>` roots as parent buckets
    val parts = normDir.trimStart('/').split('/')
    return (parts.size <= 2 && (parts.firstOrNull() == "storage" || parts.firstOrNull() == "mnt"))
}

/**
 * O(1) hash lookup index over the full owned-album catalog (`OwnedAlbumDigest`) so
 * `DownloadsScreen` and `AppViewModel` resolve completed downloads (including multi-disc
 * subfolders and cold-start paginated libraries where `libraryState.albums` is empty)
 * without ever loading or scanning unpaged `LocalAlbum` lists.
 */
@Immutable
class OwnedAlbumLookupIndex private constructor(
    val size: Int,
    private val byId: Map<String, OwnedAlbumDigest>,
    private val byExactDir: Map<String, List<OwnedAlbumDigest>>,
    private val byParentDir: Map<String, List<OwnedAlbumDigest>>,
    private val byExactRawTitle: Map<String, List<OwnedAlbumDigest>>,
    private val byStrippedTitle: Map<String, List<OwnedAlbumDigest>>,
) {
    fun matchDigestsForTask(task: DownloadTask): List<OwnedAlbumDigest> {
        if (size == 0) return emptyList()

        // 1. Explicit imported album IDs recorded by the download pipeline (single or multi-disc)
        if (task.importedAlbumIds.isNotEmpty()) {
            val matchedById = task.importedAlbumIds
                .mapNotNull { byId[it] }
                .distinctBy { it.albumId }
                .sortedBy { it.folderPath.lowercase(java.util.Locale.US) }
            if (matchedById.isNotEmpty()) return matchedById
        }

        // 2. Exact outputDir match or multi-disc subfolder match (`$outDir/CD1`, `$outDir/CD2`, ...)
        val outDir = normalizeStorageDirKey(task.outputDir)
        if (outDir.isNotEmpty()) {
            val exact = byExactDir[outDir].orEmpty()
            val sub = byParentDir[outDir].orEmpty()
            if (exact.isNotEmpty() || sub.isNotEmpty()) {
                return if (exact.isEmpty()) {
                    sub
                } else if (sub.isEmpty()) {
                    exact
                } else {
                    (exact + sub).distinctBy { it.albumId }
                }
            }
        }

        // 3. Exact case-insensitive title + artist match
        val rawTitle = task.albumTitle.trim().lowercase(java.util.Locale.US)
        val rawArtist = task.artist.trim().lowercase(java.util.Locale.US)
        if (rawTitle.isNotEmpty()) {
            val candidates = byExactRawTitle[rawTitle].orEmpty()
            if (candidates.isNotEmpty()) {
                val exactTitle = candidates.filter { d ->
                    rawArtist.isEmpty() || d.artist.trim().lowercase(java.util.Locale.US) == rawArtist
                }
                if (exactTitle.isNotEmpty()) return exactTitle
            }
        }

        // 4. Stripped title matching (`[FLAC 24-48]`, `(CD1)`, `Artist - Album`)
        val strippedTaskTitle = stripAlbumTitleForLookup(task.albumTitle, task.artist)
        if (strippedTaskTitle.isEmpty()) return emptyList()
        val strippedCandidates = byStrippedTitle[strippedTaskTitle].orEmpty()
        if (strippedCandidates.isEmpty()) return emptyList()

        val strippedArtist = stripAlbumTitleForLookup(task.artist)
        if (strippedArtist.isNotEmpty()) {
            val withArtistMatches = strippedCandidates.filter { d ->
                val dArtist = stripAlbumTitleForLookup(d.artist)
                dArtist.isEmpty() ||
                    dArtist == strippedArtist ||
                    dArtist.contains(strippedArtist) ||
                    strippedArtist.contains(dArtist)
            }
            if (withArtistMatches.isNotEmpty()) return withArtistMatches
        }

        return strippedCandidates
    }

    companion object {
        val EMPTY = OwnedAlbumLookupIndex(
            size = 0,
            byId = emptyMap(),
            byExactDir = emptyMap(),
            byParentDir = emptyMap(),
            byExactRawTitle = emptyMap(),
            byStrippedTitle = emptyMap(),
        )

        fun fromDigests(digests: List<OwnedAlbumDigest>): OwnedAlbumLookupIndex {
            if (digests.isEmpty()) return EMPTY
            val byId = HashMap<String, OwnedAlbumDigest>(digests.size * 2)
            val byExactDir = HashMap<String, MutableList<OwnedAlbumDigest>>(digests.size * 2)
            val byParentDir = HashMap<String, MutableList<OwnedAlbumDigest>>(digests.size * 2)
            val byExactRawTitle = HashMap<String, MutableList<OwnedAlbumDigest>>(digests.size * 2)
            val byStrippedTitle = HashMap<String, MutableList<OwnedAlbumDigest>>(digests.size * 2)

            for (d in digests) {
                if (d.albumId.isNotEmpty()) {
                    byId[d.albumId] = d
                }
                val normDir = normalizeStorageDirKey(d.folderPath)
                if (normDir.isNotEmpty()) {
                    byExactDir.getOrPut(normDir) { ArrayList(1) }.add(d)
                    var cur = normDir
                    var depth = 0
                    while (depth < 4) {
                        val slash = cur.lastIndexOf('/')
                        if (slash <= 0) break
                        val parent = cur.substring(0, slash)
                        if (isVolumeRootPathKey(parent)) break
                        byParentDir.getOrPut(parent) { ArrayList(2) }.add(d)
                        cur = parent
                        depth++
                    }
                }
                val rawTitle = d.title.trim().lowercase(java.util.Locale.US)
                if (rawTitle.isNotEmpty()) {
                    byExactRawTitle.getOrPut(rawTitle) { ArrayList(1) }.add(d)
                }
                val stripped = stripAlbumTitleForLookup(d.title, d.artist)
                if (stripped.isNotEmpty()) {
                    byStrippedTitle.getOrPut(stripped) { ArrayList(1) }.add(d)
                }
            }

            // Ensure deterministic multi-disc subfolder order (`CD1`, `CD2`, ...) once at build time
            val sortedParentDir = HashMap<String, List<OwnedAlbumDigest>>(byParentDir.size * 2)
            for ((k, v) in byParentDir) {
                sortedParentDir[k] = if (v.size > 1) {
                    v.distinctBy { it.albumId }.sortedBy { normalizeStorageDirKey(it.folderPath) }
                } else {
                    v
                }
            }

            return OwnedAlbumLookupIndex(
                size = digests.size,
                byId = byId,
                byExactDir = byExactDir,
                byParentDir = sortedParentDir,
                byExactRawTitle = byExactRawTitle,
                byStrippedTitle = byStrippedTitle,
            )
        }
    }
}

@Immutable
data class NowPlayingDeleteResult(
    val scope: String = "singleTrack",
    val removedTrackIds: List<String> = emptyList(),
    val removedAlbumIds: List<String> = emptyList(),
    val updatedAlbum: LocalAlbum? = null,
    val deletedPhysicalPaths: List<String> = emptyList(),
    val invalidatedCoverUris: List<String> = emptyList(),
    val filesDeleted: Int = 0,
    val folderRemoved: Boolean = false,
    val sharedCuePreserved: Boolean = false,
    val advancedToTrack: LocalTrack? = null,
)

@Immutable
data class LocalTrack(
    val id: String,
    val albumId: String,
    val discNo: Int = 1,
    val trackNo: Int = 1,
    val title: String,
    val artist: String,
    val filePath: String,
    val cuePath: String? = null,
    val startSecs: Double = 0.0,
    val endSecs: Double? = null,
    val durationSecs: Double = 0.0,
    val format: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val channels: Int = 2,
    val bitrateKbps: Int = 0,
    val isFavorite: Boolean = false,
    val coverPath: String? = null,
)

@Immutable
data class Playlist(
    val id: String,
    val name: String,
    val trackCount: Int = 0,
    val createdAt: Long = 0L,
)

@Immutable
data class LibraryScanSummary(
    val albumsCount: Int = 0,
    val tracksCount: Int = 0,
    val scannedDirs: Int = 0,
)

@Immutable
data class LibraryScanProgressEvent(
    val running: Boolean = false,
    val stage: String = "",
    val dirsDone: Int = 0,
    val dirsTotal: Int = 0,
    val filesDone: Int = 0,
    val filesTotal: Int = 0,
    val albumsIndexed: Int = 0,
    val tracksIndexed: Int = 0,
    val progress: Double = 0.0,
    val etaSeconds: Long? = null,
    val currentDir: String = "",
)

@Immutable
data class AlbumPlayStat(
    val albumId: String,
    val playCount: Int = 0,
    val lastPlayedAt: Long = 0L,
)

@Immutable
data class UltrasonicSpectrumReport(
    val binsDbfs: List<Double> = emptyList(),
    val maxFreqHz: Int = 48_000,
    val nyquistHz: Int = 48_000,
    val cutoffFreqHz: Int? = null,
    val fCutKhz: Double? = null,
    val audibleBandMeanDbfs: Double = -120.0,
    val ultrasonicBandMeanDbfs: Double? = null,
    val ultrasonicFloorDbfs: Double? = null,
    val verdict: String = "redBook44k",
    val verdictLabel: String = "",
) {
    val resolvedCutoffKhz: Double?
        get() = fCutKhz ?: cutoffFreqHz?.let { it / 1000.0 }

    val resolvedUltrasonicDbfs: Double?
        get() = ultrasonicBandMeanDbfs ?: ultrasonicFloorDbfs
}

@Immutable
data class MasterPurityReport(
    val filePath: String = "",
    val format: String = "",
    val containerBitDepth: Int = 0,
    val effectiveBitDepth: Int = 0,
    val purityVerdict: String = "standardLossless",
    val purityLabel: String = "",
    val sampleRate: Int = 0,
    val channels: Int = 2,
    val totalFrames: Long = 0L,
    val dynamicRangeDr: Int? = null,
    val peakDbfs: Double? = null,
    val rmsDbfs: Double? = null,
    val clippedSamples: Long = 0L,
    val integrityOk: Boolean = true,
    val integrityDetail: String = "",
    val ultrasonicSpectrum: UltrasonicSpectrumReport? = null,
) {
    /** Alias for callers matching desktop `MasterPurityReport.spectrum`. */
    val spectrum: UltrasonicSpectrumReport?
        get() = ultrasonicSpectrum
}

@Immutable
data class WaveformEnvelope(
    val filePath: String = "",
    val peaks: List<Float> = emptyList(),
)

@Immutable
data class LyricLine(
    val timeSecs: Double,
    val text: String,
)

@Immutable
data class BookletImageItem(
    val path: String,
    val fileName: String,
    val sizeBytes: Long = 0L,
)

@Immutable
data class BookletPdfItem(
    val path: String,
    val fileName: String,
    val sizeBytes: Long = 0L,
)

@Immutable
data class TrackMediaAssets(
    val trackId: String = "",
    val syncedLyrics: List<LyricLine> = emptyList(),
    val plainLyrics: String? = null,
    val lyricSource: String? = null,
    val bookletImages: List<BookletImageItem> = emptyList(),
    val bookletPdfs: List<BookletPdfItem> = emptyList(),
    val lyricOffsetMs: Long = 0L,
    val canSaveLrcToAlbum: Boolean = false,
)

@Immutable
data class UsbHardwareVolumeState(
    val supported: Boolean = false,
    val muteSupported: Boolean = false,
    val muted: Boolean = false,
    val unitId: Int = 0,
    val channels: List<Int> = emptyList(),
    val minRaw: Int = 0,
    val maxRaw: Int = 0,
    val resRaw: Int = 256,
    val currentRaw: Int = 0,
    val minDb: Float = -64f,
    val maxDb: Float = 0f,
    val stepDb: Float = 0.5f,
    val currentDb: Float = 0f,
    val safetyClampedOnAttach: Boolean = false,
)

@Immutable
data class UacVolumeHudState(
    val visible: Boolean = false,
    val currentDb: Float = 0f,
    val minDb: Float = -64f,
    val maxDb: Float = 0f,
    val muted: Boolean = false,
    val deviceName: String = "",
    val revision: Long = 0L,
)

@Immutable
data class OmniSearchUiState(
    val query: String = "",
    val loading: Boolean = false,
    val artists: List<LibraryArtistSummary> = emptyList(),
    val artistDimension: String = "artist",
    val artistsTotal: Int = 0,
    val albums: List<LocalAlbum> = emptyList(),
    val albumsTotal: Int = 0,
    val tracks: List<LocalTrack> = emptyList(),
    val tracksTotal: Int = 0,
)

// ============================================================================
// Playback, Signal Path, Pressing A/B & Hardware Audio Capabilities
// Strictly ZERO EQ / ZERO DSP / ZERO ReplayGain / ZERO Software Volume Gain
// ============================================================================

@Immutable
data class AudioSignalPath(
    val quality: String = "idle",
    val summaryLabel: String = "待机",
    val sourceCodec: String = "",
    val sourceSampleRate: Int = 0,
    val sourceBitDepth: Int = 0,
    val sourceChannels: Int = 2,
    val sourceBitrateKbps: Int = 0,
    val decoderName: String = "无损 PCM 解码",
    val dspState: String = "0.0 dB 直通",
    val bitPerfectActive: Boolean = false,
    val exclusiveActive: Boolean = false,
    val outputDeviceId: String = "auto",
    val outputDeviceName: String = "机身内置音频通道",
    val outputSampleRate: Int = 0,
    val outputFormat: String = "",
    val outputChannels: Int = 2,
)

/**
 * Low-frequency structural playback state.
 *
 * High-frequency telemetry (`playbackProgressRatio`, `playbackPositionSecs`, `liveBitrateKbps`,
 * `peakLeftDbfs`, `peakRightDbfs`) is deliberately isolated OUTSIDE this class in [AppViewModel]
 * so 4Hz/10Hz updates trigger ZERO screen recompositions.
 */
@Immutable
data class PlaybackMeta(
    val isPlaying: Boolean = false,
    val isAudition: Boolean = false,
    val currentTrack: LocalTrack? = null,
    val auditionTrack: AuditionTrack? = null,
    val positionSecs: Double = 0.0,
    val durationSecs: Double = 0.0,
    val loopMode: String = "list",
    val codecInfo: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val channels: Int = 2,
    val bitPerfectMode: Boolean = true,
    val exclusiveActive: Boolean = false,
    val dsdOutputMode: String = "dop",
    val activeOutputChannel: String = "builtinDirect",
    val activeDeviceName: String = "",
    val deviceFallbackReason: String? = null,
    val playbackError: String? = null,
    val buffering: Boolean = false,
    val bufferingText: String? = null,
    val gracefulStopMode: String = "off",
    val gracefulStopTargetAt: Long? = null,
    val ramPreloadActive: Boolean = false,
    val ramPreloadBytes: Long = 0L,
    val dopActive: Boolean = false,
    val directHardwareActive: Boolean = false,
    val usbUac2Active: Boolean = false,
    val cloudStagedFilePath: String? = null,
    val channelGuardEnabled: Boolean = true,
    val channelGuardActive: Boolean = false,
    val channelGuardNote: String? = null,
    val signalPath: AudioSignalPath = AudioSignalPath(),
    val queueIndex: Int = 0,
    val queueRevision: Long = 0L,
    val queueTotal: Int = 0,
) {
    val activeTitle: String
        get() = currentTrack?.title ?: auditionTrack?.title ?: "未播放"

    val activeArtist: String
        get() = currentTrack?.artist ?: auditionTrack?.artist ?: ""

    val activeCoverPathOrUrl: String?
        get() = currentTrack?.coverPath ?: auditionTrack?.coverUrl

    val activeFolderFallbackLabel: String
        get() {
            val track = currentTrack ?: return ""
            val fromCue = extractParentFolderLabel(track.cuePath, isAudition)
            if (fromCue.isNotEmpty()) return fromCue
            return extractParentFolderLabel(track.filePath, isAudition)
        }

    val hasActiveTrack: Boolean
        get() = currentTrack != null || auditionTrack != null
}

/**
 * Unicode case-folding safe prefix stripper immune to UTF-16 length-changing folds
 * (`"İ"` <-> `"i\u0307"`, `"ß"` <-> `"SS"`, `"K"` <-> `"k"`, ligatures, and astral surrogate pairs).
 *
 * Uses a zero-allocation ASCII fast path for standard schemes/paths, and falls back to
 * deterministic codepoint-level folding so callers never compute `substring(prefix.length)`
 * against mismatched UTF-16 code unit counts.
 */
fun String.stripPrefixIgnoreCaseSafe(prefix: String): String? {
    if (prefix.isEmpty()) return this
    val pLen = prefix.length
    val sLen = this.length

    // Zero-allocation pure-ASCII fast path
    if (sLen >= pLen) {
        var allAscii = true
        var asciiMatches = true
        for (i in 0 until pLen) {
            val sc = this[i].code
            val pc = prefix[i].code
            if (sc >= 0x80 || pc >= 0x80) {
                allAscii = false
                break
            }
            val sl = if (sc in 'A'.code..'Z'.code) sc + 32 else sc
            val pl = if (pc in 'A'.code..'Z'.code) pc + 32 else pc
            if (sl != pl) {
                asciiMatches = false
                break
            }
        }
        if (allAscii) {
            if (!asciiMatches) return null
            if (pLen < sLen && this[pLen] == '\u0307' &&
                (prefix[pLen - 1] == 'i' || prefix[pLen - 1] == 'I')
            ) {
                return null
            }
            return this.substring(pLen)
        }
    }

    fun foldCodePoint(cp: Int): String = when (cp) {
        0x00DF, 0x1E9E -> "ss"
        0x0130 -> "i"
        0x212A -> "k"
        0x017F -> "s"
        0xFB00 -> "ff"
        0xFB01 -> "fi"
        0xFB02 -> "fl"
        0xFB03 -> "ffi"
        0xFB04 -> "ffl"
        else -> {
            val folded = String(Character.toChars(cp)).lowercase(java.util.Locale.ROOT)
            if (folded == "i\u0307") "i" else folded
        }
    }

    fun foldSequence(str: String): String {
        val sb = StringBuilder(str.length)
        var idx = 0
        while (idx < str.length) {
            val cp = Character.codePointAt(str, idx)
            idx += Character.charCount(cp)
            if (cp == 0x0307 && sb.isNotEmpty() && sb[sb.length - 1] == 'i') {
                continue
            }
            sb.append(foldCodePoint(cp))
        }
        return sb.toString()
    }

    val targetFolded = foldSequence(prefix)
    if (targetFolded.isEmpty()) return this

    val acc = StringBuilder(targetFolded.length + 4)
    var sIdx = 0
    while (sIdx < sLen && acc.length < targetFolded.length) {
        val cp = Character.codePointAt(this, sIdx)
        val charLen = Character.charCount(cp)
        if (cp == 0x0307 && acc.isNotEmpty() && acc[acc.length - 1] == 'i') {
            sIdx += charLen
            continue
        }
        acc.append(foldCodePoint(cp))
        sIdx += charLen
        if (acc.length <= targetFolded.length && !targetFolded.startsWith(acc)) {
            return null
        }
    }
    if (acc.toString() != targetFolded) return null

    while (sIdx < sLen && this[sIdx] == '\u0307' && targetFolded.endsWith('i')) {
        sIdx += 1
    }
    if (sIdx > sLen) return null
    return this.substring(sIdx)
}

fun String.removePrefixIgnoreCaseSafe(prefix: String): String =
    stripPrefixIgnoreCaseSafe(prefix) ?: this

private fun extractParentFolderLabel(rawPath: String?, isAudition: Boolean): String {
    val trimmed = rawPath?.trim().orEmpty()
    if (trimmed.isEmpty()) return ""
    if (
        trimmed.startsWith("sacd-iso://track/", ignoreCase = true) ||
        trimmed.startsWith("embedded-cue://track/", ignoreCase = true) ||
        trimmed.startsWith("http://", ignoreCase = true) ||
        trimmed.startsWith("https://", ignoreCase = true) ||
        trimmed.startsWith("baidu://", ignoreCase = true) ||
        trimmed.startsWith("dap-pending://", ignoreCase = true) ||
        trimmed.startsWith("content://", ignoreCase = true)
    ) {
        return ""
    }

    var hasKnownScheme = false
    var clean = when {
        trimmed.stripPrefixIgnoreCaseSafe("sacd-iso://") != null -> {
            hasKnownScheme = true
            trimmed.stripPrefixIgnoreCaseSafe("sacd-iso://")!!
        }
        trimmed.stripPrefixIgnoreCaseSafe("embedded-cue://") != null -> {
            hasKnownScheme = true
            trimmed.stripPrefixIgnoreCaseSafe("embedded-cue://")!!
        }
        trimmed.stripPrefixIgnoreCaseSafe("file://localhost/") != null -> {
            hasKnownScheme = true
            "/" + trimmed.stripPrefixIgnoreCaseSafe("file://localhost/")!!
        }
        trimmed.stripPrefixIgnoreCaseSafe("file://") != null -> {
            hasKnownScheme = true
            trimmed.stripPrefixIgnoreCaseSafe("file://")!!
        }
        else -> trimmed
    }

    val isoFragIdx = maxOf(
        clean.lastIndexOf(".iso#", ignoreCase = true),
        clean.lastIndexOf(".iso?", ignoreCase = true),
    )
    if (isoFragIdx >= 0) {
        clean = clean.substring(0, isoFragIdx + 4)
    } else {
        val trackFragIdx = maxOf(
            clean.lastIndexOf("#track=", ignoreCase = true),
            clean.lastIndexOf("#track/", ignoreCase = true),
        )
        if (trackFragIdx >= 0) {
            clean = clean.substring(0, trackFragIdx)
        }
        val queryIdx = clean.indexOf('?')
        val lastSepBeforeQuery = clean.lastIndexOfAny(charArrayOf('/', '\\'))
        if (queryIdx >= 0 && (hasKnownScheme || queryIdx > lastSepBeforeQuery)) {
            clean = clean.substring(0, queryIdx)
        }
        val lastSep = clean.lastIndexOfAny(charArrayOf('/', '\\'))
        val tailHashIdx = clean.indexOf('#', startIndex = (lastSep + 1).coerceAtLeast(0))
        if (tailHashIdx >= 0) {
            clean = clean.substring(0, tailHashIdx)
        }
    }

    val normalized = clean.replace('\\', '/').trimEnd('/')
    val lastSlash = normalized.lastIndexOf('/')
    if (lastSlash <= 0) return ""

    val parentPath = normalized.substring(0, lastSlash).trimEnd('/')
    if (parentPath.isEmpty()) return ""

    val parentName = parentPath.substringAfterLast('/').trim()
    if (parentName.isEmpty() || parentName == "." || parentName == "..") return ""
    if (parentName.length == 2 && parentName[1] == ':') return ""
    if (
        parentPath.equals("/storage/emulated/0", ignoreCase = true) ||
        parentPath.equals("/sdcard", ignoreCase = true) ||
        parentPath.equals("/storage", ignoreCase = true) ||
        parentPath.equals("/mnt", ignoreCase = true)
    ) {
        return ""
    }
    if (isAudition && parentName.equals("cloud_stream", ignoreCase = true)) {
        return ""
    }
    return parentName
}

@Immutable
data class QueueWindowState(
    val total: Int = 0,
    val windowOffset: Int = 0,
    val items: List<LocalTrack> = emptyList(),
    val loading: Boolean = false,
    val error: String? = null,
    val upcomingClockSwitches: Int = 0,
    val upcomingDomainSwitches: Int = 0,
)

@Immutable
data class AlternateMasteringsState(
    val sourceTrackId: String = "",
    val items: List<LocalTrack> = emptyList(),
    val loading: Boolean = false,
    val error: String? = null,
)

@Immutable
data class PlaybackQueueSnapshot(
    val queueRevision: Long = 0L,
    val queueIndex: Int = 0,
    val queueTotal: Int = 0,
)

@Immutable
data class AbCompareSlot(
    val track: LocalTrack,
    val editionLabel: String = "",
    val specBadge: String = "",
    val ramReady: Boolean = false,
)

@Immutable
data class AbCompareState(
    val active: Boolean = false,
    val slotA: AbCompareSlot? = null,
    val slotB: AbCompareSlot? = null,
    val currentSlot: String = "A",
    val displayChannel: String = "A",
    val blindMode: Boolean = false,
    val blindRevealed: Boolean = false,
    val blindSwapped: Boolean = false,
    val abxMode: Boolean = false,
    val abxActiveSource: String = "A",
    val abxTrials: Int = 0,
    val abxHits: Int = 0,
    val abxRevealedX: String? = null,
    val abxLastGuessCorrect: Boolean? = null,
)

@Immutable
data class HardwareAudioCapabilities(
    val deviceName: String = "机身内置音频通道",
    val activeRouteType: String = "builtinDirect",
    val directPcmSupported: Boolean = false,
    val usbUac2Connected: Boolean = false,
    val usbDacName: String? = null,
    val usbDacVid: Int = 0,
    val usbDacPid: Int = 0,
    val supportedSampleRates: List<Int> = listOf(44100, 48000, 88200, 96000, 176400, 192000),
    val supportedBitDepths: List<Int> = listOf(16, 24, 32),
    val maxChannels: Int = 2,
    val dop64Supported: Boolean = false,
    val dop128Supported: Boolean = false,
    val dop256Supported: Boolean = false,
    val nativeDsdSupported: Boolean = false,
    val routedSampleRate: Int = 0,
    val hwVolumeSupported: Boolean = false,
    val hwVolumeMuted: Boolean = false,
    val hwVolumeCurDb: Float = 0f,
    val hwVolumeMinDb: Float = -64f,
    val hwVolumeMaxDb: Float = 0f,
    val hwVolumeStepDb: Float = 0.5f,
    val probedAt: Long = 0L,
)

// ============================================================================
// Dual Storage, LAN Sync, Lossless Tools, Cover Manager, Settings & Updater
// ============================================================================

@Immutable
data class DualStorageVolume(
    val id: String,
    val name: String,
    val kind: String,
    val rootPath: String,
    val musicPath: String,
    val totalBytes: Long = 0L,
    val freeBytes: Long = 0L,
    val usedBytes: Long = 0L,
    val removable: Boolean = false,
    val writable: Boolean = true,
    val isDefaultTarget: Boolean = false,
)

@Immutable
data class JunkCleanupProgress(
    val running: Boolean = false,
    val deleted: Int = 0,
    val done: Int = 0,
    val total: Int = 0,
    val failed: Int = 0,
    val freedBytes: Long = 0L,
    val progress: Double = 0.0,
    val cancelled: Boolean = false,
    val message: String = "",
)

@Immutable
data class JunkCleanupResult(
    val deletedCount: Int = 0,
    val failedCount: Int = 0,
    val freedBytes: Long = 0L,
    val elapsedMs: Long = 0L,
    val cancelled: Boolean = false,
    val message: String = "",
)

@Immutable
data class DualStorageSnapshot(
    val volumes: List<DualStorageVolume> = emptyList(),
    val defaultMusicDir: String = "",
    val extraLibraryDirs: List<String> = emptyList(),
    val hiddenJunkCount: Int = 0,
    val hiddenJunkBytes: Long = 0L,
    val totalAlbums: Int = 0,
    val totalTracks: Int = 0,
    val hasAllFilesAccess: Boolean = false,
    val scannedAt: Long = 0L,
)

@Immutable
data class FsEntryItem(
    val name: String,
    val path: String,
    val isDir: Boolean = false,
    val sizeBytes: Long = 0L,
    val modifiedAt: Long = 0L,
    val extension: String = "",
    val isAudio: Boolean = false,
    val isCue: Boolean = false,
    val isSacdIso: Boolean = false,
    val isArchive: Boolean = false,
    val childCount: Int = 0,
    val isSystemDir: Boolean = false,
    val hasPlayableMedia: Boolean = true,
)

@Immutable
data class FsDirListing(
    val currentPath: String = "",
    val parentPath: String? = null,
    val volumeRoot: String = "",
    val volumeName: String = "",
    val freeBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val writable: Boolean = true,
    val entries: List<FsEntryItem> = emptyList(),
)

@Immutable
data class FsTransferProgress(
    val running: Boolean = false,
    val operation: String = "",
    val currentFile: String = "",
    val filesDone: Int = 0,
    val filesTotal: Int = 0,
    val bytesDone: Long = 0L,
    val bytesTotal: Long = 0L,
    val speedBytesPerSec: Long = 0L,
    val progress: Double = 0.0,
    val cancelled: Boolean = false,
    val message: String = "",
)

@Immutable
data class FsTransferResult(
    val operation: String = "",
    val filesTransferred: Int = 0,
    val bytesTransferred: Long = 0L,
    val destPaths: List<String> = emptyList(),
    val affectedDirs: List<String> = emptyList(),
    val cancelled: Boolean = false,
)

@Immutable
data class FsDeleteResult(
    val deletedFiles: Int = 0,
    val deletedDirs: Int = 0,
    val freedBytes: Long = 0L,
    val deletedPaths: List<String> = emptyList(),
)

@Immutable
data class LanSyncStatus(
    val running: Boolean = false,
    val bindAddress: String = "0.0.0.0",
    val port: Int = 28920,
    val displayUrl: String = "",
    val targetDir: String = "",
    val receivedAlbums: Int = 0,
    val receivedFiles: Int = 0,
    val receivedBytes: Long = 0L,
    val speedBytesPerSec: Long = 0L,
    val lastClientIp: String? = null,
    val currentFile: String? = null,
    val message: String = "",
    val pairingPin: String = "",
)

/**
 * Pure audiophile DAP settings (1:1 with Rust `AppSettings`).
 * Strictly ZERO EQ, ZERO sound presets, ZERO ReplayGain, ZERO software volume boost.
 */
@Immutable
data class AppSettings(
    val defaultDownloadDir: String = "",
    val folderTemplate: String = "{artist} - {album} [{format}]",
    val maxConcurrentDownloads: Int = 1,
    val autoDeleteArchives: Boolean = true,
    val autoCleanCloudTemp: Boolean = true,
    val syncIntervalMinutes: Int = 30,
    val wasapiExclusive: Boolean = true,
    val bitPerfectMode: Boolean = true,
    val audioDeviceId: String = "auto",
    val audioDeviceName: String? = null,
    val dsdOutputMode: String = "dop",
    val dsdTargetSampleRate: Int = 0,
    val ramPreloadMaxMb: Int = 64,
    val antiPopDrainEnabled: Boolean = true,
    val autoSwitchUsbDac: Boolean = true,
    val dacLockDelayMs: Int = 150,
    val channelGuardEnabled: Boolean = true,
    val extraLibraryDirs: List<String> = emptyList(),
    val baiduAppDirName: String = "HiResDesk",
    val preferredDapDeviceId: String? = null,
    val dapTargetStorageId: String? = null,
    val dapTargetRootDir: String = "Music",
    val dapCustomRoots: List<String> = emptyList(),
    val autoSyncDownloadsToDap: Boolean = false,
    val autoFetchOnlineCovers: Boolean = true,
    val mediaKeysEnabled: Boolean = true,
    val closeToBackground: Boolean = false,
    val pureBlackTheme: Boolean = false,
    val bottomThumbMode: Boolean = false,
    val splitDeckMode: Boolean = false,
    val zeroImageTrackMode: Boolean = false,
    val peakMeterEnabled: Boolean = true,
    val quickNowPlayingDelete: Boolean = false,
    val preferredStorageRoot: String? = null,
    val usbHwVolumeGuardEnabled: Boolean = true,
    val usbHwVolumeSafeCeilingDb: Float = -24f,
    val rawJson: String? = null,
)

@Immutable
data class AppUpdateCheckResult(
    val currentVersion: String = "1.0.0",
    val latestVersion: String = "1.0.0",
    val hasUpdate: Boolean = false,
    val assetName: String? = null,
    val assetSize: Long = 0L,
    val downloadUrl: String? = null,
    val expectedSha256: String? = null,
    val releaseUrl: String = "",
    val publishedAt: String? = null,
)

@Immutable
data class AppUpdateProgressEvent(
    val stage: String = "idle",
    val progress: Double = 0.0,
    val downloadedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val speedBytesPerSec: Long = 0L,
    val currentVersion: String = "1.0.0",
    val latestVersion: String? = null,
    val message: String = "",
    val downloadedApkPath: String? = null,
)

@Immutable
data class OnlineCoverCandidate(
    val id: String,
    val source: String,
    val title: String,
    val artist: String,
    val imageUrl: String,
    val previewUrl: String,
    val width: Int = 0,
    val height: Int = 0,
    val score: Float = 0f,
)

@Immutable
data class AlbumCoverUpdateResult(
    val albumId: String,
    val coverPath: String? = null,
    val coverUpdatedAt: Long = 0L,
    val writtenToFolder: Boolean = false,
    val embeddedTracksUpdated: Int = 0,
)

@Immutable
data class CueSplitTrackItem(
    val trackNo: Int,
    val title: String,
    val artist: String,
    val startSecs: Double,
    val endSecs: Double,
    val durationSecs: Double,
    val sectorAligned: Boolean = true,
    val outputFilename: String = "",
)

@Immutable
data class CueSplitPreview(
    val cuePath: String,
    val audioPath: String,
    val albumTitle: String,
    val artist: String,
    val sourceFormat: String,
    val sampleRate: Int,
    val bitDepth: Int,
    val channels: Int,
    val defaultOutputDir: String,
    val tracks: List<CueSplitTrackItem> = emptyList(),
)

@Immutable
data class CueSplitProgressEvent(
    val running: Boolean = false,
    val cuePath: String = "",
    val currentTrack: String = "",
    val tracksDone: Int = 0,
    val tracksTotal: Int = 0,
    val progress: Double = 0.0,
    val cancelled: Boolean = false,
    val message: String = "",
)

@Immutable
data class CueSplitResult(
    val cuePath: String = "",
    val outputDir: String = "",
    val filesWritten: List<String> = emptyList(),
    val tracksSplit: Int = 0,
    val bytesWritten: Long = 0L,
    val importedAlbumCount: Int = 0,
    val cancelled: Boolean = false,
)

@Immutable
data class SacdIsoTrackInfo(
    val trackNo: Int,
    val title: String,
    val artist: String,
    val startLsn: Long = 0L,
    val lengthLsn: Long = 0L,
    val durationSecs: Double = 0.0,
    val isrc: String? = null,
)

@Immutable
data class SacdIsoInfo(
    val isoPath: String,
    val albumTitle: String,
    val artist: String,
    val catalogNumber: String = "",
    val year: Int? = null,
    val sampleRate: Int = 2_822_400,
    val isDstCompressed: Boolean = false,
    val hasMultichannelArea: Boolean = false,
    val tracks: List<SacdIsoTrackInfo> = emptyList(),
)

@Immutable
data class SacdExportProgressEvent(
    val running: Boolean = false,
    val isoPath: String = "",
    val currentTrack: String = "",
    val tracksDone: Int = 0,
    val tracksTotal: Int = 0,
    val progress: Double = 0.0,
    val cancelled: Boolean = false,
    val message: String = "",
)

@Immutable
data class SacdExportResult(
    val isoPath: String = "",
    val outputDir: String = "",
    val filesWritten: List<String> = emptyList(),
    val tracksExported: Int = 0,
    val bytesWritten: Long = 0L,
    val cancelled: Boolean = false,
)

@Immutable
data class DffRemuxTrackItem(
    val trackNo: Int = 0,
    val sourcePath: String = "",
    val fileName: String = "",
    val title: String = "",
    val artist: String = "",
    val dsdSampleRate: Int = 2_822_400,
    val dsdTier: String = "DSD64",
    val channels: Int = 2,
    val durationSecs: Double = 0.0,
    val sizeBytes: Long = 0L,
)

@Immutable
data class DffRemuxPreview(
    val inputPath: String = "",
    val outputDir: String = "",
    val albumTitle: String = "",
    val artist: String = "",
    val hasCover: Boolean = false,
    val coverPath: String? = null,
    val totalSourceBytes: Long = 0L,
    val tracks: List<DffRemuxTrackItem> = emptyList(),
)

@Immutable
data class DffRemuxProgressEvent(
    val inputPath: String = "",
    val tracksDone: Int = 0,
    val tracksTotal: Int = 0,
    val currentTrack: String = "",
    val progress: Double = 0.0,
    val running: Boolean = false,
    val message: String = "",
)

@Immutable
data class DffRemuxTrackResult(
    val sourcePath: String = "",
    val outputPath: String = "",
    val title: String = "",
    val dsdTier: String = "DSD64",
    val sampleCount: Long = 0L,
    val bitstreamHashHex: String = "",
    val verifiedBitExact: Boolean = false,
    val coverEmbedded: Boolean = false,
    val bytesWritten: Long = 0L,
)

@Immutable
data class DffRemuxResult(
    val inputPath: String = "",
    val outputDir: String = "",
    val tracksConverted: Int = 0,
    val tracksTotal: Int = 0,
    val totalBytesWritten: Long = 0L,
    val coverEmbedded: Boolean = false,
    val allVerifiedBitExact: Boolean = false,
    val cancelled: Boolean = false,
    val tracks: List<DffRemuxTrackResult> = emptyList(),
)

@Immutable
data class AlbumDrTrackRow(
    val trackId: String = "",
    val discNo: Int = 1,
    val trackNo: Int = 0,
    val title: String = "",
    val durationSecs: Double = 0.0,
    val format: String = "",
    val sampleRate: Int = 0,
    val containerBitDepth: Int = 0,
    val effectiveBitDepth: Int = 0,
    val drValue: Int? = null,
    val peakDbfs: Double? = null,
    val rmsDbfs: Double? = null,
    val clippedSamples: Long = 0L,
)

@Immutable
data class AlbumDrProgressEvent(
    val albumId: String = "",
    val done: Int = 0,
    val total: Int = 0,
    val currentTrack: String = "",
    val running: Boolean = false,
)

@Immutable
data class AlbumDrReport(
    val albumId: String = "",
    val albumTitle: String = "",
    val artist: String = "",
    val folderPath: String = "",
    val formatSummary: String = "",
    val officialAlbumDr: Int = 0,
    val meanDr: Double = 0.0,
    val minDr: Int = 0,
    val maxDr: Int = 0,
    val scannedTracks: Int = 0,
    val totalTracks: Int = 0,
    val cancelled: Boolean = false,
    val tracks: List<AlbumDrTrackRow> = emptyList(),
    val reportText: String = "",
)

@Immutable
data class BackupRestoreSummary(
    val restoredFavorites: Int = 0,
    val restoredPlaylists: Int = 0,
    val restoredTracksLinked: Int = 0,
    val settingsRestored: Boolean = false,
    val restoredPlayStats: Int = 0,
    val restoredHistoryEntries: Int = 0,
)

// ============================================================================
// Atomic Screen UI State Holders (Held by AppViewModel StateFlows)
// ============================================================================

@Immutable
data class CatalogUiState(
    val section: CatalogSection = CatalogSection.Home,
    val page: CatalogPage = CatalogPage(),
    val loading: Boolean = false,
    val loadingMore: Boolean = false,
    val loadMoreError: String? = null,
    val authRequired: Boolean = false,
    val error: String? = null,
    val searchQuery: String = "",
    val searchHistory: List<String> = emptyList(),
    val activeFilters: Map<String, String> = emptyMap(),
    val activeLabelName: String? = null,
    val activeLabelUrl: String? = null,
    val filterExpanded: Boolean = false,
    val newReleaseNotice: NewReleaseNotice? = null,
)

@Immutable
data class AlbumDetailUiState(
    val open: Boolean = false,
    val loading: Boolean = false,
    val detail: AlbumDetail? = null,
    val error: String? = null,
    val sharePreview: BaiduSharePreview? = null,
    val sharePreviewLoading: Boolean = false,
    val sharePreviewError: String? = null,
    val selectedLinkIndex: Int = 0,
    val selectedFsIds: Set<Long> = emptySet(),
    val localMatchAlbum: LocalAlbum? = null,
)

@Immutable
data class DownloadsUiState(
    val tasks: List<DownloadTask> = emptyList(),
    val loading: Boolean = false,
    val passwordPromptTask: DownloadTask? = null,
    val error: String? = null,
)

@Immutable
data class LibraryUiState(
    val subTab: String = "albums",
    val sortMode: String = "alpha",
    val albums: List<LocalAlbum> = emptyList(),
    val selectedAlbum: LocalAlbum? = null,
    val selectedAlbumTracks: List<LocalTrack> = emptyList(),
    val selectedDiscNo: Int? = null,
    val pagedTracks: List<LocalTrack> = emptyList(),
    val pagedTracksTotal: Int = 0,
    val pagedTracksLoading: Boolean = false,
    val hasMoreTracks: Boolean = false,
    val trackAlphaBuckets: Map<String, Int> = emptyMap(),
    val favoriteTracks: List<LocalTrack> = emptyList(),
    val folderCurrentPath: String = "",
    val folderParentPath: String? = null,
    val folderSubDirs: List<LibraryFolderEntry> = emptyList(),
    val folderAlbums: List<LocalAlbum> = emptyList(),
    val playlists: List<Playlist> = emptyList(),
    val activePlaylistId: String? = null,
    val activePlaylistTracks: List<LocalTrack> = emptyList(),
    val searchQuery: String = "",
    val formatFilter: String = "ALL",
    val gridColumns: Int = 2,
    val multiSelectActive: Boolean = false,
    val selectedTrackIds: Set<String> = emptySet(),
    val selectedAlbumIds: Set<String> = emptySet(),
    val preferPhysicalDelete: Boolean = false,
    val scanProgress: LibraryScanProgressEvent = LibraryScanProgressEvent(),
    val playStats: Map<String, AlbumPlayStat> = emptyMap(),
    val error: String? = null,
    val toolboxOpen: Boolean = false,
    val toolboxMode: String = "cue",
    val cueSplitPreview: CueSplitPreview? = null,
    val cueSplitProgress: CueSplitProgressEvent = CueSplitProgressEvent(),
    val lastCueSplitResult: CueSplitResult? = null,
    val sacdIsoInfo: SacdIsoInfo? = null,
    val sacdExportProgress: SacdExportProgressEvent = SacdExportProgressEvent(),
    val lastSacdExportResult: SacdExportResult? = null,
    val dffRemuxPreview: DffRemuxPreview? = null,
    val dffRemuxProgress: DffRemuxProgressEvent = DffRemuxProgressEvent(),
    val lastDffRemuxResult: DffRemuxResult? = null,
    val resTierFilter: String = "ALL",
    val containerFilter: String = "ALL",
    val pagedAlbums: List<LocalAlbum> = emptyList(),
    val pagedAlbumsTotal: Int = 0,
    val pagedAlbumsLoading: Boolean = false,
    val hasMoreAlbums: Boolean = false,
    val albumAlphaBuckets: Map<String, Int> = emptyMap(),
    val artists: List<LibraryArtistSummary> = emptyList(),
    val artistDimension: String = "artist",
    val artistsTotal: Int = 0,
    val artistsLoading: Boolean = false,
    val hasMoreArtists: Boolean = false,
    val artistAlphaBuckets: Map<String, Int> = emptyMap(),
    val selectedArtistName: String? = null,
    val selectedArtistAlbums: List<LocalAlbum> = emptyList(),
    val selectedArtistTracks: List<LocalTrack> = emptyList(),
    val selectedAlbumAlternateEditions: List<LocalAlbum> = emptyList(),
    val playHistory: List<PlayHistoryEntry> = emptyList(),
    val mostPlayedTracks: List<TrackPlayStat> = emptyList(),
    val historyLoading: Boolean = false,
)

@Immutable
data class StorageUiState(
    val snapshot: DualStorageSnapshot = DualStorageSnapshot(),
    val loading: Boolean = false,
    val activeBrowsePath: String = "",
    val parentBrowsePath: String? = null,
    val dirEntries: List<FsEntryItem> = emptyList(),
    val dirLoading: Boolean = false,
    val selectedPaths: Set<String> = emptySet(),
    val clipboardPaths: List<String> = emptyList(),
    val clipboardIsMove: Boolean = false,
    val transferProgress: FsTransferProgress = FsTransferProgress(),
    val junkScanLoading: Boolean = false,
    val junkProgress: JunkCleanupProgress = JunkCleanupProgress(),
    val lastJunkResult: JunkCleanupResult? = null,
    val lanSync: LanSyncStatus = LanSyncStatus(),
    val containerTracks: Map<String, List<LocalTrack>> = emptyMap(),
    val expandingContainerPath: String? = null,
    val containerExpandError: String? = null,
    val error: String? = null,
)

@Immutable
data class SettingsUiState(
    val settings: AppSettings = AppSettings(),
    val hardwareCaps: HardwareAudioCapabilities = HardwareAudioCapabilities(),
    val siteAuth: SiteAuthStatus = SiteAuthStatus(),
    val baiduConfig: BaiduConfig = BaiduConfig(),
    val baiduAuth: BaiduAuthStatus = BaiduAuthStatus(),
    val updateCheck: AppUpdateCheckResult? = null,
    val updateProgress: AppUpdateProgressEvent = AppUpdateProgressEvent(),
    val saving: Boolean = false,
    val checkingUpdate: Boolean = false,
    val keystoreActive: Boolean = true,
    val error: String? = null,
)

@Immutable
data class RipLogEntry(
    val fileName: String = "",
    val path: String = "",
    val sizeBytes: Long = 0L,
    val ripper: String = "抓轨日志",
    val encoding: String = "UTF-8",
    val content: String = "",
)

@Immutable
data class TrackIntegrityReport(
    val trackId: String = "",
    val trackNo: Int = 0,
    val title: String = "",
    val filePath: String = "",
    val container: String = "",
    val status: String = "",
    val verdict: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val channels: Int = 2,
    val declaredFrames: Long = 0L,
    val decodedFrames: Long = 0L,
    val corruptPackets: Int = 0,
    val embeddedMd5: String? = null,
    val computedMd5: String? = null,
    val computedCrc32: String = "",
    val computedCrc32NoNulls: String = "",
    val expectedRipCrc: String? = null,
    val ripCrcStatus: String = "none",
    val ripCrcLabel: String = "",
    val detail: String = "",
)

@Immutable
data class IntegrityProgressEvent(
    val albumId: String = "",
    val done: Int = 0,
    val total: Int = 0,
    val currentTrack: String = "",
    val running: Boolean = false,
)

@Immutable
data class AlbumIntegrityReport(
    val albumId: String = "",
    val albumTitle: String = "",
    val totalTracks: Int = 0,
    val verifiedCount: Int = 0,
    val cleanDecodeCount: Int = 0,
    val ripCrcMatchedCount: Int = 0,
    val failedCount: Int = 0,
    val cancelled: Boolean = false,
    val tracks: List<TrackIntegrityReport> = emptyList(),
)

@Immutable
data class SmartCollectionRule(
    val presetKey: String? = null,
    val containers: List<String> = emptyList(),
    val minSampleRate: Int = 0,
    val includeDsd: Boolean = false,
    val minDr: Int = 0,
    val composerKeyword: String = "",
    val labelKeyword: String = "",
    val yearMin: Int? = null,
    val yearMax: Int? = null,
    val favoritesOnly: Boolean = false,
    val unplayedOnly: Boolean = false,
    val sortBy: String = "added_desc",
    val limitAlbums: Int = 200,
) {
    fun toJson(): JSONObject = JSONObject().apply {
        presetKey?.takeIf { it.isNotBlank() }?.let { put("presetKey", it) }
        put("containers", JSONArray(containers))
        put("minSampleRate", minSampleRate)
        put("includeDsd", includeDsd)
        put("minDr", minDr)
        put("composerKeyword", composerKeyword)
        put("labelKeyword", labelKeyword)
        yearMin?.let { put("yearMin", it) }
        yearMax?.let { put("yearMax", it) }
        put("favoritesOnly", favoritesOnly)
        put("unplayedOnly", unplayedOnly)
        put("sortBy", sortBy)
        put("limitAlbums", limitAlbums)
    }
}

@Immutable
data class SmartCollectionSummary(
    val id: String = "",
    val name: String = "",
    val subtitle: String = "",
    val builtIn: Boolean = false,
    val rules: SmartCollectionRule = SmartCollectionRule(),
    val matchingAlbums: Int = 0,
    val matchingTracks: Int = 0,
    val updatedAt: Long = 0L,
)

@Immutable
data class SmartCollectionsUiState(
    val loading: Boolean = false,
    val items: List<SmartCollectionSummary> = emptyList(),
    val selectedCollection: SmartCollectionSummary? = null,
    val selectedAlbums: List<LocalAlbum> = emptyList(),
    val selectedTracks: List<LocalTrack> = emptyList(),
    val detailLoading: Boolean = false,
    val saving: Boolean = false,
    val error: String? = null,
)

@Immutable
data class PcRemoteLyrics(
    val trackId: String = "",
    val hasLyrics: Boolean = false,
    val lyricSource: String? = null,
    val lyricOffsetMs: Long = 0L,
    val syncedLyrics: List<LyricLine> = emptyList(),
    val plainLyrics: String? = null,
)

@Immutable
data class PcRemoteBookletItem(
    val index: Int = 0,
    val fileName: String = "",
    val kind: String = "pdf",
    val mimeType: String = "application/pdf",
    val sizeBytes: Long = 0L,
)

@Immutable
data class PcRemoteBookletManifest(
    val albumId: String = "",
    val booklets: List<PcRemoteBookletItem> = emptyList(),
    val ripLogs: List<RipLogEntry> = emptyList(),
)

@Immutable
data class EditionDiffSlotReport(
    val label: String = "",
    val title: String = "",
    val filePath: String = "",
    val format: String = "",
    val sampleRate: Int = 0,
    val channels: Int = 2,
    val containerBitDepth: Int = 0,
    val effectiveBitDepth: Int = 0,
    val isZeroPaddedFakeBitDepth: Boolean = false,
    val purityVerdict: String = "",
    val purityLabel: String = "",
    val drValue: Int? = null,
    val peakDbfs: Double? = null,
    val rmsDbfs: Double? = null,
    val crestDb: Double? = null,
    val clippedSamples: Long = 0L,
    val cutoffFreqHz: Int? = null,
    val maxFreqHz: Int = 22_050,
    val binsDbfs: List<Float> = emptyList(),
)

@Immutable
data class EditionDiffReport(
    val slotA: EditionDiffSlotReport = EditionDiffSlotReport(),
    val slotB: EditionDiffSlotReport = EditionDiffSlotReport(),
    val sharedMaxFreqHz: Int = 22_050,
    val alignedBinsA: List<Float> = emptyList(),
    val alignedBinsB: List<Float> = emptyList(),
    val drDelta: Int = 0,
    val rmsDeltaDb: Double? = null,
    val clipDelta: Long = 0L,
    val summaryVerdict: String = "",
)

@Immutable
data class TrackBookmark(
    val id: String = "",
    val trackId: String = "",
    val positionSecs: Double = 0.0,
    val label: String = "",
    val createdAt: Long = 0L,
    val updatedAt: Long = 0L,
)

@Immutable
data class AbLoopUiState(
    /** "off" | "armedA" | "looping" */
    val mode: String = "off",
    val pointASecs: Double? = null,
    val pointBSecs: Double? = null,
)

@Immutable
data class PcAlbumUploadProgress(
    val albumId: String = "",
    val albumTitle: String = "",
    val currentFile: String = "",
    val uploadedFiles: Int = 0,
    val totalFiles: Int = 0,
    val skippedFiles: Int = 0,
    val uploadedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val running: Boolean = false,
    val cancelled: Boolean = false,
)

@Immutable
data class PurityUiState(
    val open: Boolean = false,
    val loading: Boolean = false,
    val trackTitle: String = "",
    val trackNo: Int = 0,
    val filePath: String = "",
    val folderPath: String = "",
    val albumId: String = "",
    val report: MasterPurityReport? = null,
    val error: String? = null,
    val initialTab: String = "purity",
    val ripLogsLoading: Boolean = false,
    val ripLogs: List<RipLogEntry> = emptyList(),
    val albumDrLoading: Boolean = false,
    val albumDrProgress: AlbumDrProgressEvent = AlbumDrProgressEvent(),
    val albumDrReport: AlbumDrReport? = null,
    val albumDrError: String? = null,
    val albumDrExportedPath: String? = null,
    val trackIntegrityLoading: Boolean = false,
    val trackIntegrityReport: TrackIntegrityReport? = null,
    val albumIntegrityLoading: Boolean = false,
    val albumIntegrityProgress: IntegrityProgressEvent = IntegrityProgressEvent(),
    val albumIntegrityReport: AlbumIntegrityReport? = null,
    val integrityError: String? = null,
    val editionDiffLoading: Boolean = false,
    val editionDiffReport: EditionDiffReport? = null,
    val editionDiffError: String? = null,
)

@Immutable
data class PcDiscoveredHost(
    val host: String = "",
    val httpPort: Int = 28930,
    val deviceName: String = "",
    val deviceId: String = "",
    val protocolVersion: Int = 1,
)

@Immutable
data class PcRemoteAlbum(
    val id: String = "",
    val title: String = "",
    val artist: String = "",
    val formatSpec: String = "",
    val formatBadge: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val trackCount: Int = 0,
    val totalDurationSecs: Double = 0.0,
    val relativePath: String = "",
    val folderName: String = "",
    val hasCover: Boolean = false,
    val isFavorite: Boolean = false,
    val totalBytes: Long = 0L,
    val coverUrl: String? = null,
)

@Immutable
data class PcRemoteTrack(
    val id: String = "",
    val albumId: String = "",
    val title: String = "",
    val artist: String = "",
    val album: String = "",
    val trackNo: Int = 0,
    val discNo: Int = 1,
    val fileName: String = "",
    val relativePath: String = "",
    val format: String = "",
    val sampleRate: Int = 0,
    val bitDepth: Int = 0,
    val bitrateKbps: Int = 0,
    val durationSecs: Double = 0.0,
    val sizeBytes: Long = 0L,
    val isFavorite: Boolean = false,
    val streamUrl: String = "",
    val coverUrl: String? = null,
)

@Immutable
data class PcRemotePlaylist(
    val id: String = "",
    val name: String = "",
    val trackCount: Int = 0,
    val tracks: List<PcRemoteTrack> = emptyList(),
)

@Immutable
data class PcRemoteNowPlaying(
    val ok: Boolean = false,
    val isPlaying: Boolean = false,
    val positionSecs: Double = 0.0,
    val durationSecs: Double = 0.0,
    val loopMode: String = "list",
    val queueIndex: Int = 0,
    val deviceName: String = "",
    val outputDevice: String = "",
    val bitPerfect: Boolean = true,
    val signalSummary: String = "",
    val coverUrl: String? = null,
    val volumeScalar: Double? = null,
    val volumeLockedBitPerfect: Boolean = true,
    val currentTrack: PcRemoteTrack? = null,
    val queue: List<PcRemoteTrack> = emptyList(),
)

@Immutable
data class PcLibraryUiState(
    val connected: Boolean = false,
    val host: String? = null,
    val httpPort: Int = 28930,
    val deviceName: String? = null,
    val deviceId: String? = null,
    val hasSavedPairing: Boolean = false,
    val discovering: Boolean = false,
    val connecting: Boolean = false,
    val loadingDetail: Boolean = false,
    val syncingFavorites: Boolean = false,
    val syncingPlaylists: Boolean = false,
    val syncingJournal: Boolean = false,
    val handoffBusy: Boolean = false,
    val remoteSheetOpen: Boolean = false,
    val remoteLoading: Boolean = false,
    val remoteSending: Boolean = false,
    val remoteNowPlaying: PcRemoteNowPlaying? = null,
    val remoteError: String? = null,
    val remoteLyricsLoading: Boolean = false,
    val remoteLyrics: PcRemoteLyrics? = null,
    val remoteBookletLoading: Boolean = false,
    val remoteBooklet: PcRemoteBookletManifest? = null,
    val remoteBookletPdfDownloading: Boolean = false,
    val remoteBookletLocalPdfPath: String? = null,
    val remoteBookletLocalMime: String? = null,
    val discoveredHosts: List<PcDiscoveredHost> = emptyList(),
    val albums: List<PcRemoteAlbum> = emptyList(),
    val playlists: List<PcRemotePlaylist> = emptyList(),
    val trackCount: Int = 0,
    val selectedAlbum: PcRemoteAlbum? = null,
    val selectedAlbumTracks: List<PcRemoteTrack> = emptyList(),
    val downloadingAlbumId: String? = null,
    val downloadCompletedTracks: Int = 0,
    val downloadTotalTracks: Int = 0,
    val downloadBytes: Long = 0L,
    val uploadProgress: PcAlbumUploadProgress? = null,
    val error: String? = null,
)

@Immutable
data class TagFilenameNormItem(
    val trackId: String = "",
    val discNo: Int = 1,
    val trackNo: Int = 1,
    val beforeLabel: String = "",
    val afterLabel: String = "",
    val oldPath: String = "",
    val newPath: String = "",
    val willChange: Boolean = false,
    val skippedReason: String? = null,
)

@Immutable
data class TagFilenameNormPreview(
    val albumId: String = "",
    val direction: String = "tags_to_filename",
    val template: String = "{track:02} {title}",
    val totalTracks: Int = 0,
    val changedCount: Int = 0,
    val skippedCount: Int = 0,
    val conflictCount: Int = 0,
    val items: List<TagFilenameNormItem> = emptyList(),
)

@Immutable
data class CoverManagerUiState(
    val open: Boolean = false,
    val album: LocalAlbum? = null,
    val targetTrack: LocalTrack? = null,
    val searching: Boolean = false,
    val applying: Boolean = false,
    val normLoading: Boolean = false,
    val normPreview: TagFilenameNormPreview? = null,
    val query: String = "",
    val candidates: List<OnlineCoverCandidate> = emptyList(),
    val error: String? = null,
)

@Immutable
data class MediaAssetsUiState(
    val loading: Boolean = false,
    val trackId: String = "",
    val assets: TrackMediaAssets? = null,
    val error: String? = null,
)

// ============================================================================
// Full-Library Dedup DTOs (Rust serde camelCase JSON)
// ============================================================================

@Immutable
data class DedupTrackMember(
    val track: LocalTrack,
    val sizeBytes: Long = 0L,
    val qualityScore: Long = 0L,
    val recommendedKeep: Boolean = false,
    val sharedBacking: Boolean = false,
    val isLive: Boolean = false,
    val isNativeMaster: Boolean = false,
    val specLabel: String = "",
)

@Immutable
data class DedupTrackGroup(
    val groupKey: String = "",
    val normalizedTitle: String = "",
    val normalizedArtist: String = "",
    val matchKind: String = "",
    val similarity: Double = 0.0,
    val recoverableBytes: Long = 0L,
    val members: List<DedupTrackMember> = emptyList(),
)

@Immutable
data class DedupAlbumMember(
    val album: LocalAlbum,
    val sizeBytes: Long = 0L,
    val qualityScore: Long = 0L,
    val recommendedKeep: Boolean = false,
    val trackCount: Int = 0,
    val isLive: Boolean = false,
    val isNativeMaster: Boolean = false,
    val specLabel: String = "",
)

@Immutable
data class DedupAlbumGroup(
    val groupKey: String = "",
    val normalizedTitle: String = "",
    val normalizedArtist: String = "",
    val matchKind: String = "",
    val similarity: Double = 0.0,
    val recoverableBytes: Long = 0L,
    val editions: List<DedupAlbumMember> = emptyList(),
)

@Immutable
data class FullLibraryDedupReport(
    val scannedTracks: Int = 0,
    val scannedAlbums: Int = 0,
    val includeSimilar: Boolean = true,
    val preferOriginalDropLive: Boolean = true,
    val includeStandaloneLive: Boolean = false,
    val trackGroups: List<DedupTrackGroup> = emptyList(),
    val albumGroups: List<DedupAlbumGroup> = emptyList(),
    val trackRecoverableBytes: Long = 0L,
    val albumRecoverableBytes: Long = 0L,
    val elapsedMs: Long = 0L,
)

@Immutable
data class DedupScanProgressEvent(
    val phase: String = "",
    val done: Int = 0,
    val total: Int = 0,
    val progress: Double = 0.0,
    val running: Boolean = false,
    val message: String = "",
)

@Immutable
data class DedupCleanupPair(
    val deleteId: String,
    val keepId: String? = null,
)

@Immutable
data class DedupCleanupRequest(
    /** "tracks" or "albums". */
    val targetKind: String = "tracks",
    val items: List<DedupCleanupPair> = emptyList(),
    val deleteFiles: Boolean = true,
) {
    fun toJson(): JSONObject = JSONObject().apply {
        put("targetKind", targetKind)
        put(
            "items",
            JSONArray().apply {
                items.forEach { pair ->
                    put(
                        JSONObject().apply {
                            put("deleteId", pair.deleteId)
                            put("keepId", pair.keepId ?: JSONObject.NULL)
                        },
                    )
                }
            },
        )
        put("deleteFiles", deleteFiles)
    }
}

@Immutable
data class DedupCleanupResult(
    val deletedTracks: Int = 0,
    val deletedAlbums: Int = 0,
    val filesDeleted: Int = 0,
    val freedBytes: Long = 0L,
    val migratedFavorites: Int = 0,
    val migratedPlaylistEntries: Int = 0,
    val deletedTrackIds: List<String> = emptyList(),
    val deletedAlbumIds: List<String> = emptyList(),
)

@Immutable
data class DedupUiState(
    val open: Boolean = false,
    val loading: Boolean = false,
    val cleaning: Boolean = false,
    /** "tracks" or "albums". */
    val modeTab: String = "tracks",
    val includeSimilar: Boolean = true,
    val preferOriginalDropLive: Boolean = true,
    val includeStandaloneLive: Boolean = false,
    val deleteFiles: Boolean = true,
    val filterKind: String = "all",
    val searchQuery: String = "",
    val progress: DedupScanProgressEvent = DedupScanProgressEvent(),
    val report: FullLibraryDedupReport? = null,
    val selectedDeleteIds: Set<String> = emptySet(),
    val keeperByGroupKey: Map<String, String> = emptyMap(),
    val lastCleanupResult: DedupCleanupResult? = null,
    val error: String? = null,
)

// ============================================================================
// Lightweight org.json Parsers & Serializers (Zero Reflection, Zero Extra Deps)
// ============================================================================

object DapJson {
    private fun JSONObject.optStringOrNull(key: String): String? {
        if (!has(key) || isNull(key)) return null
        val value = optString(key, "")
        return value.takeIf { it.isNotEmpty() && !it.equals("null", ignoreCase = true) }
    }

    private fun JSONObject.optIntOrNull(key: String): Int? =
        if (!has(key) || isNull(key)) null else optInt(key)

    private fun JSONObject.optLongOrNull(key: String): Long? =
        if (!has(key) || isNull(key)) null else optLong(key)

    private fun JSONObject.optDoubleOrNull(key: String): Double? {
        if (!has(key) || isNull(key)) return null
        val v = optDouble(key, Double.NaN)
        return if (v.isFinite()) v else null
    }

    private fun JSONObject.optStringList(key: String): List<String> {
        val arr = optJSONArray(key) ?: return emptyList()
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val item = arr.optString(i, "")
                if (item.isNotEmpty()) add(item)
            }
        }
    }

    private fun JSONObject.optLongListOrNull(key: String): List<Long>? {
        if (!has(key) || isNull(key)) return null
        val arr = optJSONArray(key) ?: return null
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                add(arr.optLong(i))
            }
        }
    }

    private fun JSONObject.optIntList(key: String, fallback: List<Int> = emptyList()): List<Int> {
        val arr = optJSONArray(key) ?: return fallback
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                add(arr.optInt(i))
            }
        }
    }

    private fun JSONObject.optDoubleList(key: String): List<Double> {
        val arr = optJSONArray(key) ?: return emptyList()
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val v = arr.optDouble(i, Double.NaN)
                if (v.isFinite()) add(v)
            }
        }
    }

    private fun JSONObject.optFloatList(key: String): List<Float> {
        val arr = optJSONArray(key) ?: return emptyList()
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val v = arr.optDouble(i, 0.0)
                add(if (v.isFinite()) v.toFloat() else 0f)
            }
        }
    }

    /**
     * Zero-reserialization JNI envelope unwrapper: parses `raw` ONCE and returns the inner
     * `JSONObject`, `JSONArray`, primitive, or `null` directly without calling `.toString()` + reparsing.
     */
    fun unwrapEnvelopeElement(raw: String): Any? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        if (trimmed.startsWith("[")) return JSONArray(trimmed)
        if (!trimmed.startsWith("{")) return trimmed

        val root = JSONObject(trimmed)
        if (root.has("ok")) {
            val ok = root.optBoolean("ok", false)
            if (!ok) {
                val errObj = root.optJSONObject("error")
                val code = errObj?.optString("code")?.takeIf { it.isNotEmpty() }
                    ?: root.optString("code", "INTERNAL")
                val message = errObj?.optString("message")?.takeIf { it.isNotEmpty() }
                    ?: root.optString("message", "操作失败")
                throw DapNativeException(code, message)
            }
            if (root.has("data") && !root.isNull("data")) {
                return root.opt("data")
            }
            if (root.has("result") && !root.isNull("result")) {
                return root.opt("result")
            }
            return JSONObject()
        }

        if (root.has("error") && !root.isNull("error")) {
            val errObj = root.optJSONObject("error")
            val code = errObj?.optString("code", "INTERNAL") ?: "INTERNAL"
            val message = errObj?.optString("message", root.optString("error", "操作失败")) ?: "操作失败"
            throw DapNativeException(code, message)
        }

        return root
    }

    /**
     * Unwraps Rust JNI response envelopes (`{"ok":true,"data":...}` / `{"ok":false,"code":"...","message":"..."}`)
     * or returns raw JSON directly if un-enveloped. Delegates cleanly to [unwrapEnvelopeElement].
     */
    fun unwrapEnvelope(raw: String): String {
        return when (val elem = unwrapEnvelopeElement(raw)) {
            null -> "{}"
            is JSONObject -> elem.toString()
            is JSONArray -> elem.toString()
            else -> elem.toString()
        }
    }

    fun asJsonObject(elem: Any?): JSONObject = when (elem) {
        is JSONObject -> elem
        is String -> {
            val trimmed = elem.trim()
            if (trimmed.startsWith("{")) JSONObject(trimmed) else JSONObject()
        }
        else -> JSONObject()
    }

    fun asJsonArray(elem: Any?): JSONArray = when (elem) {
        is JSONArray -> elem
        is String -> {
            val trimmed = elem.trim()
            if (trimmed.startsWith("[")) JSONArray(trimmed) else JSONArray()
        }
        else -> JSONArray()
    }

    fun parseSiteAuthStatus(raw: String): SiteAuthStatus = parseSiteAuthStatus(JSONObject(raw))

    fun parseSiteAuthStatus(obj: JSONObject): SiteAuthStatus = SiteAuthStatus(
        loggedIn = obj.optBoolean("loggedIn", false),
        phoneMasked = obj.optStringOrNull("phoneMasked"),
        checkedAt = obj.optLong("checkedAt", 0L),
    )

    fun parseBaiduConfig(raw: String): BaiduConfig = parseBaiduConfig(JSONObject(raw))

    fun parseBaiduConfig(obj: JSONObject): BaiduConfig = BaiduConfig(
        appKey = obj.optString("appKey", ""),
        hasSecretKey = obj.optBoolean("hasSecretKey", false),
        appDirName = obj.optString("appDirName", "HiResDesk"),
    )

    fun parseBaiduAuthStatus(raw: String): BaiduAuthStatus = parseBaiduAuthStatus(JSONObject(raw))

    fun parseBaiduAuthStatus(obj: JSONObject): BaiduAuthStatus = BaiduAuthStatus(
        configured = obj.optBoolean("configured", false),
        oauthConnected = obj.optBoolean("oauthConnected", false),
        webSessionReady = obj.optBoolean("webSessionReady", false),
        userName = obj.optStringOrNull("userName"),
        vipType = obj.optInt("vipType", 0),
        totalBytes = obj.optLong("totalBytes", 0L),
        usedBytes = obj.optLong("usedBytes", 0L),
    )

    fun parseFilterOption(obj: JSONObject): FilterOption = FilterOption(
        label = obj.optString("label", ""),
        paramName = obj.optString("paramName", ""),
        paramValue = obj.optString("paramValue", ""),
        active = obj.optBoolean("active", false),
    )

    fun parseFilterGroup(obj: JSONObject): FilterGroup {
        val arr = obj.optJSONArray("options")
        val options = if (arr != null) {
            List(arr.length()) { i -> parseFilterOption(arr.getJSONObject(i)) }
        } else {
            emptyList()
        }
        return FilterGroup(
            title = obj.optString("title", ""),
            options = options,
        )
    }

    fun parseArtistSummary(obj: JSONObject): ArtistSummary = ArtistSummary(
        name = obj.optString("name", ""),
        avatarUrl = obj.optStringOrNull("avatarUrl"),
        albumCount = obj.optIntOrNull("albumCount"),
        bio = obj.optStringOrNull("bio"),
    )

    fun parseAlbumCard(obj: JSONObject): AlbumCard = AlbumCard(
        id = obj.optString("id", ""),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        coverUrl = obj.optString("coverUrl", ""),
        formatBadge = obj.optString("formatBadge", ""),
        isHires = obj.optBoolean("isHires", false),
        isVipExclusive = obj.optBoolean("isVipExclusive", false),
        isFree = obj.optBoolean("isFree", false),
        updateDate = obj.optStringOrNull("updateDate"),
        detailUrl = obj.optString("detailUrl", ""),
        ownedInLocal = obj.optBoolean("ownedInLocal", false),
        upgradeAvailable = obj.optBoolean("upgradeAvailable", false),
        localSpecSummary = obj.optStringOrNull("localFormatBadge") ?: obj.optStringOrNull("localSpecSummary"),
    )

    fun parseLatestDayGroup(obj: JSONObject): LatestDayGroup {
        val arr = obj.optJSONArray("items")
        val items = if (arr != null) {
            List(arr.length()) { i -> parseAlbumCard(arr.getJSONObject(i)) }
        } else {
            emptyList()
        }
        return LatestDayGroup(
            date = obj.optString("date", ""),
            summary = obj.optString("summary", ""),
            items = items,
        )
    }

    fun parseLabelCard(obj: JSONObject): LabelCard = LabelCard(
        id = obj.optString("id", ""),
        name = obj.optString("name", ""),
        coverUrl = obj.optString("coverUrl", ""),
        description = obj.optString("description", ""),
        url = obj.optString("url", ""),
    )

    fun parseCatalogPage(raw: String): CatalogPage = parseCatalogPage(JSONObject(raw))

    fun parseCatalogPage(obj: JSONObject): CatalogPage {
        val itemsArr = obj.optJSONArray("items")
        val latestArr = obj.optJSONArray("latestGroups")
        val labelsArr = obj.optJSONArray("labels")
        val filterArr = obj.optJSONArray("filterGroups")
        return CatalogPage(
            section = CatalogSection.fromWire(obj.optString("section", "Home")),
            items = if (itemsArr != null) List(itemsArr.length()) { i -> parseAlbumCard(itemsArr.getJSONObject(i)) } else emptyList(),
            latestGroups = if (latestArr != null) List(latestArr.length()) { i -> parseLatestDayGroup(latestArr.getJSONObject(i)) } else emptyList(),
            labels = if (labelsArr != null) List(labelsArr.length()) { i -> parseLabelCard(labelsArr.getJSONObject(i)) } else emptyList(),
            filterGroups = if (filterArr != null) List(filterArr.length()) { i -> parseFilterGroup(filterArr.getJSONObject(i)) } else emptyList(),
            artistSummary = obj.optJSONObject("artistSummary")?.let(::parseArtistSummary),
            nextCursorUrl = obj.optStringOrNull("nextCursorUrl"),
            fetchedAt = obj.optLong("fetchedAt", 0L),
            fromCache = obj.optBoolean("fromCache", false),
        )
    }

    fun parseAuditionTrack(obj: JSONObject): AuditionTrack = AuditionTrack(
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        url = obj.optString("url", ""),
        coverUrl = obj.optStringOrNull("coverUrl"),
        shareUrl = obj.optStringOrNull("shareUrl"),
        sharePwd = obj.optStringOrNull("sharePwd"),
        fsId = obj.optLongOrNull("fsId"),
        isCloudStream = obj.optBoolean("isCloudStream", false),
    )

    fun parseDownloadLink(obj: JSONObject): DownloadLink = DownloadLink(
        label = obj.optString("label", ""),
        url = obj.optString("url", ""),
        shareId = obj.optStringOrNull("shareId"),
        pwd = obj.optStringOrNull("pwd"),
    )

    fun parseAlbumDetail(raw: String): AlbumDetail = parseAlbumDetail(JSONObject(raw))

    fun parseAlbumDetail(obj: JSONObject): AlbumDetail {
        val specsArr = obj.optJSONArray("specs")
        val specs = buildList {
            if (specsArr != null) {
                for (i in 0 until specsArr.length()) {
                    val pair = specsArr.optJSONArray(i)
                    if (pair != null && pair.length() >= 2) {
                        add(pair.optString(0, "") to pair.optString(1, ""))
                    } else {
                        val pairObj = specsArr.optJSONObject(i)
                        if (pairObj != null) {
                            add(pairObj.optString("key", "") to pairObj.optString("value", ""))
                        }
                    }
                }
            }
        }
        val audArr = obj.optJSONArray("auditionTracks")
        val linksArr = obj.optJSONArray("downloadLinks")
        return AlbumDetail(
            id = obj.optString("id", ""),
            title = obj.optString("title", ""),
            artist = obj.optString("artist", ""),
            coverUrl = obj.optString("coverUrl", ""),
            formatSpec = obj.optString("formatSpec", ""),
            priceText = obj.optStringOrNull("priceText"),
            specs = specs,
            descriptionHtml = obj.optString("descriptionHtml", ""),
            descriptionText = obj.optString("descriptionText", ""),
            auditionTracks = if (audArr != null) List(audArr.length()) { i -> parseAuditionTrack(audArr.getJSONObject(i)) } else emptyList(),
            downloadLinks = if (linksArr != null) List(linksArr.length()) { i -> parseDownloadLink(linksArr.getJSONObject(i)) } else emptyList(),
            unzipPassword = obj.optStringOrNull("unzipPassword"),
            detailUrl = obj.optString("detailUrl", ""),
            tracklist = obj.optStringList("tracklist"),
            ownedInLocal = obj.optBoolean("ownedInLocal", false),
            upgradeAvailable = obj.optBoolean("upgradeAvailable", false),
            localFormatBadge = obj.optStringOrNull("localFormatBadge"),
        )
    }

    fun parseBaiduShareFileEntry(obj: JSONObject): BaiduShareFileEntry = BaiduShareFileEntry(
        fsId = obj.optLong("fsId", 0L),
        filename = obj.optString("filename", ""),
        path = obj.optString("path", ""),
        size = obj.optLong("size", 0L),
        isDir = obj.optBoolean("isDir", false),
        isAudio = obj.optBoolean("isAudio", false),
        isArchive = obj.optBoolean("isArchive", false),
        formatLabel = obj.optString("formatLabel", ""),
    )

    fun parseBaiduSharePreview(raw: String): BaiduSharePreview = parseBaiduSharePreview(JSONObject(raw))

    fun parseBaiduSharePreview(obj: JSONObject): BaiduSharePreview {
        val arr = obj.optJSONArray("files")
        return BaiduSharePreview(
            shareUrl = obj.optString("shareUrl", ""),
            shareId = obj.optString("shareId", ""),
            uk = obj.optString("uk", ""),
            files = if (arr != null) List(arr.length()) { i -> parseBaiduShareFileEntry(arr.getJSONObject(i)) } else emptyList(),
            audioCount = obj.optInt("audioCount", 0),
            archiveCount = obj.optInt("archiveCount", 0),
            totalBytes = obj.optLong("totalBytes", 0L),
            hasDirectAudio = obj.optBoolean("hasDirectAudio", false),
        )
    }

    fun parseDownloadTask(obj: JSONObject): DownloadTask = DownloadTask(
        id = obj.optString("id", ""),
        albumId = obj.optString("albumId", ""),
        albumTitle = obj.optString("albumTitle", ""),
        artist = obj.optString("artist", ""),
        coverUrl = obj.optString("coverUrl", ""),
        formatBadge = obj.optString("formatBadge", ""),
        shareUrl = obj.optString("shareUrl", ""),
        sharePwd = obj.optStringOrNull("sharePwd"),
        unzipPassword = obj.optStringOrNull("unzipPassword"),
        targetDir = obj.optString("targetDir", ""),
        outputDir = obj.optStringOrNull("outputDir"),
        stage = TaskStage.fromWire(obj.optString("stage", "Queued")),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        speedBytesPerSec = obj.optLong("speedBytesPerSec", 0L),
        downloadedBytes = obj.optLong("downloadedBytes", 0L),
        totalBytes = obj.optLong("totalBytes", 0L),
        etaSeconds = obj.optLongOrNull("etaSeconds"),
        message = obj.optString("message", ""),
        errorDetail = obj.optStringOrNull("errorDetail"),
        cloudTempPath = obj.optStringOrNull("cloudTempPath"),
        localArchivePaths = obj.optStringList("localArchivePaths"),
        selectedFsIds = obj.optLongListOrNull("selectedFsIds"),
        selectedTrackNames = if (obj.has("selectedTrackNames") && !obj.isNull("selectedTrackNames")) {
            obj.optStringList("selectedTrackNames")
        } else {
            null
        },
        importedAlbumIds = obj.optStringList("importedAlbumIds"),
        syncToDap = obj.optBoolean("syncToDap", false),
        dapSynced = obj.optBoolean("dapSynced", false),
        createdAt = obj.optLong("createdAt", 0L),
        updatedAt = obj.optLong("updatedAt", 0L),
    )

    fun parseDownloadTaskList(raw: String): List<DownloadTask> =
        parseDownloadTaskList(JSONArray(raw))

    fun parseDownloadTaskList(arr: JSONArray): List<DownloadTask> =
        List(arr.length()) { i -> parseDownloadTask(arr.getJSONObject(i)) }

    fun parseDownloadTaskListElement(elem: Any?): List<DownloadTask> =
        parseDownloadTaskList(asJsonArray(elem))

    fun parseLocalAlbum(obj: JSONObject): LocalAlbum {
        val title = obj.optString("title", "")
        val folderPath = obj.optString("folderPath", "")
        val formatBadge = obj.optString("formatBadge", "")
        val edition = obj.optString("edition", "")
        return LocalAlbum(
            id = obj.optString("id", ""),
            title = title,
            artist = obj.optString("artist", ""),
            formatBadge = formatBadge,
            sampleRate = obj.optInt("sampleRate", 0),
            bitDepth = obj.optInt("bitDepth", 0),
            coverPath = obj.optStringOrNull("coverPath"),
            coverUpdatedAt = obj.optLong("coverUpdatedAt", 0L),
            folderPath = folderPath,
            trackCount = obj.optInt("trackCount", 0),
            totalDurationSecs = obj.optDouble("totalDurationSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
            isFavorite = obj.optBoolean("isFavorite", false),
            addedAt = obj.optLong("addedAt", 0L),
            playCount = obj.optInt("playCount", 0),
            editionTag = obj.optStringOrNull("editionTag")
                ?: edition.takeIf { it.isNotBlank() }
                ?: extractEditionTag(title, folderPath, formatBadge),
            discCount = obj.optInt("discCount", 1).coerceAtLeast(1),
            releaseYear = obj.optIntOrNull("releaseYear") ?: obj.optIntOrNull("year"),
            edition = edition,
            workKey = obj.optString("workKey", ""),
            albumArtist = obj.optString("albumArtist", ""),
            sourceType = obj.optString("sourceType", "folder"),
            resTier = obj.optString("resTier", ""),
            container = obj.optString("container", ""),
            composer = obj.optString("composer", ""),
            label = obj.optString("label", ""),
            catalogNo = obj.optString("catalogNo", ""),
            officialDr = obj.optInt("officialDr", 0),
            lastPlayedAt = obj.optLong("lastPlayedAt", 0L),
        )
    }

    fun parsePagedAlbumsElement(elem: Any?): Triple<List<LocalAlbum>, Int, Map<String, Int>?> {
        return when (elem) {
            is JSONArray -> {
                val list = List(elem.length()) { i -> parseLocalAlbum(elem.getJSONObject(i)) }
                Triple(list, list.size, null)
            }
            is JSONObject -> {
                val arr = elem.optJSONArray("items") ?: elem.optJSONArray("albums") ?: JSONArray()
                val list = List(arr.length()) { i -> parseLocalAlbum(arr.getJSONObject(i)) }
                val total = elem.optInt("total", elem.optInt("totalCount", list.size))
                val buckets = if (elem.has("alphaBuckets") && !elem.isNull("alphaBuckets")) {
                    parseTrackAlphaBucketsElement(elem.opt("alphaBuckets"))
                } else {
                    null
                }
                Triple(list, total, buckets)
            }
            else -> Triple(emptyList(), 0, null)
        }
    }

    fun parseLibraryArtistSummary(obj: JSONObject): LibraryArtistSummary = LibraryArtistSummary(
        name = obj.optString("name", obj.optString("artist", "")),
        albumCount = obj.optInt("albumCount", 0),
        trackCount = obj.optInt("trackCount", 0),
        coverPath = obj.optStringOrNull("coverPath"),
    )

    fun parsePagedArtistsElement(elem: Any?): Triple<List<LibraryArtistSummary>, Int, Map<String, Int>?> {
        return when (elem) {
            is JSONArray -> {
                val list = List(elem.length()) { i -> parseLibraryArtistSummary(elem.getJSONObject(i)) }
                Triple(list, list.size, null)
            }
            is JSONObject -> {
                val arr = elem.optJSONArray("items") ?: elem.optJSONArray("artists") ?: JSONArray()
                val list = List(arr.length()) { i -> parseLibraryArtistSummary(arr.getJSONObject(i)) }
                val total = elem.optInt("total", elem.optInt("totalCount", list.size))
                val buckets = if (elem.has("alphaBuckets") && !elem.isNull("alphaBuckets")) {
                    parseTrackAlphaBucketsElement(elem.opt("alphaBuckets"))
                } else {
                    null
                }
                Triple(list, total, buckets)
            }
            else -> Triple(emptyList(), 0, null)
        }
    }

    fun parsePlayHistoryEntry(obj: JSONObject): PlayHistoryEntry = PlayHistoryEntry(
        id = obj.optLong("id", 0L),
        trackKey = obj.optString("trackKey", ""),
        filePath = obj.optString("filePath", ""),
        cuePath = obj.optStringOrNull("cuePath"),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        albumTitle = obj.optString("albumTitle", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        format = obj.optString("format", ""),
        playedAt = obj.optLong("playedAt", 0L),
        listenedSecs = obj.optDouble("listenedSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
    )

    fun parsePlayHistoryListElement(elem: Any?): List<PlayHistoryEntry> {
        val arr = when (elem) {
            is JSONArray -> elem
            is JSONObject -> elem.optJSONArray("items") ?: elem.optJSONArray("history") ?: JSONArray()
            else -> JSONArray()
        }
        return List(arr.length()) { i -> parsePlayHistoryEntry(arr.getJSONObject(i)) }
    }

    fun parseTrackPlayStat(obj: JSONObject): TrackPlayStat = TrackPlayStat(
        trackKey = obj.optString("trackKey", ""),
        filePath = obj.optString("filePath", ""),
        cuePath = obj.optStringOrNull("cuePath"),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        albumTitle = obj.optString("albumTitle", ""),
        playCount = obj.optInt("playCount", 0),
        skipCount = obj.optInt("skipCount", 0),
        lastPlayedAt = obj.optLong("lastPlayedAt", 0L),
        totalListenedSecs = obj.optDouble("totalListenedSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
    )

    fun parseTrackPlayStatListElement(elem: Any?): List<TrackPlayStat> {
        val arr = when (elem) {
            is JSONArray -> elem
            is JSONObject -> elem.optJSONArray("items") ?: elem.optJSONArray("tracks") ?: JSONArray()
            else -> JSONArray()
        }
        return List(arr.length()) { i -> parseTrackPlayStat(arr.getJSONObject(i)) }
    }

    fun parseLocalAlbumList(raw: String): List<LocalAlbum> {
        val trimmed = raw.trim()
        return if (trimmed.startsWith("[")) {
            parseLocalAlbumListElement(JSONArray(trimmed))
        } else {
            parseLocalAlbumListElement(JSONObject(trimmed))
        }
    }

    fun parseLocalAlbumListElement(elem: Any?): List<LocalAlbum> {
        val arr = when (elem) {
            is JSONArray -> elem
            is JSONObject -> elem.optJSONArray("albums") ?: elem.optJSONArray("items") ?: JSONArray()
            is String -> return parseLocalAlbumList(elem)
            else -> JSONArray()
        }
        return List(arr.length()) { i -> parseLocalAlbum(arr.getJSONObject(i)) }
    }

    fun parseLocalTrack(obj: JSONObject): LocalTrack = LocalTrack(
        id = obj.optString("id", ""),
        albumId = obj.optString("albumId", ""),
        discNo = obj.optInt("discNo", 1),
        trackNo = obj.optInt("trackNo", 1),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        filePath = obj.optString("filePath", ""),
        cuePath = obj.optStringOrNull("cuePath"),
        startSecs = obj.optDouble("startSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
        endSecs = obj.optDoubleOrNull("endSecs"),
        durationSecs = obj.optDouble("durationSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
        format = obj.optString("format", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        channels = obj.optInt("channels", 2),
        bitrateKbps = obj.optInt("bitrateKbps", 0),
        isFavorite = obj.optBoolean("isFavorite", false),
        coverPath = obj.optStringOrNull("coverPath"),
    )

    fun parseLocalTrackList(raw: String): List<LocalTrack> {
        val trimmed = raw.trim()
        return if (trimmed.startsWith("[")) {
            parseLocalTrackListElement(JSONArray(trimmed))
        } else {
            parseLocalTrackListElement(JSONObject(trimmed))
        }
    }

    fun parseLocalTrackListElement(elem: Any?): List<LocalTrack> {
        val arr = when (elem) {
            is JSONArray -> elem
            is JSONObject -> elem.optJSONArray("tracks") ?: elem.optJSONArray("items") ?: JSONArray()
            is String -> return parseLocalTrackList(elem)
            else -> JSONArray()
        }
        return List(arr.length()) { i -> parseLocalTrack(arr.getJSONObject(i)) }
    }

    fun parsePagedTracks(raw: String): Pair<List<LocalTrack>, Int> {
        val trimmed = raw.trim()
        return if (trimmed.startsWith("[")) {
            parsePagedTracksElement(JSONArray(trimmed))
        } else {
            parsePagedTracksElement(JSONObject(trimmed))
        }
    }

    fun parsePagedTracksElement(elem: Any?): Pair<List<LocalTrack>, Int> {
        return when (elem) {
            is JSONArray -> {
                val list = List(elem.length()) { i -> parseLocalTrack(elem.getJSONObject(i)) }
                list to list.size
            }
            is JSONObject -> {
                val arr = elem.optJSONArray("tracks") ?: elem.optJSONArray("items") ?: JSONArray()
                val list = List(arr.length()) { i -> parseLocalTrack(arr.getJSONObject(i)) }
                val total = elem.optInt("total", elem.optInt("totalCount", list.size))
                list to total
            }
            is String -> parsePagedTracks(elem)
            else -> emptyList<LocalTrack>() to 0
        }
    }

    fun parseTrackAlphaBucketsElement(elem: Any?): Map<String, Int> {
        val map = LinkedHashMap<String, Int>()
        when (elem) {
            is JSONArray -> {
                for (i in 0 until elem.length()) {
                    val o = elem.optJSONObject(i) ?: continue
                    val bucket = o.optString("bucket", "")
                    if (bucket.isNotEmpty()) {
                        map[bucket] = o.optInt("offsetIndex", o.optInt("offset", 0))
                    }
                }
            }
            is JSONObject -> {
                val keys = elem.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    map[k] = elem.optInt(k, 0)
                }
            }
            is String -> {
                val trimmed = elem.trim()
                if (trimmed.startsWith("[")) return parseTrackAlphaBucketsElement(JSONArray(trimmed))
                if (trimmed.startsWith("{")) return parseTrackAlphaBucketsElement(JSONObject(trimmed))
            }
        }
        return map
    }

    fun parseLibraryFolderEntry(obj: JSONObject): LibraryFolderEntry = LibraryFolderEntry(
        path = obj.optString("path", ""),
        name = obj.optString("name", ""),
        subFolderCount = obj.optInt("subFolderCount", 0),
        albumCount = obj.optInt("albumCount", 0),
        trackCount = obj.optInt("trackCount", 0),
        coverPath = obj.optStringOrNull("coverPath"),
    )

    fun parseLibraryFolderView(obj: JSONObject): LibraryFolderView {
        val subArr = obj.optJSONArray("subFolders")
        val albArr = obj.optJSONArray("albums")
        return LibraryFolderView(
            currentPath = obj.optString("currentPath", ""),
            parentPath = obj.optStringOrNull("parentPath"),
            subFolders = if (subArr != null) List(subArr.length()) { i -> parseLibraryFolderEntry(subArr.getJSONObject(i)) } else emptyList(),
            albums = if (albArr != null) List(albArr.length()) { i -> parseLocalAlbum(albArr.getJSONObject(i)) } else emptyList(),
        )
    }

    fun parseBatchDeleteSummary(obj: JSONObject): BatchDeleteSummary {
        val updArr = obj.optJSONArray("updatedAlbums")
        return BatchDeleteSummary(
            removedTrackIds = obj.optStringList("removedTrackIds"),
            removedAlbumIds = obj.optStringList("removedAlbumIds"),
            updatedAlbums = if (updArr != null) List(updArr.length()) { i -> parseLocalAlbum(updArr.getJSONObject(i)) } else emptyList(),
            filesDeleted = obj.optInt("filesDeleted", 0),
            sharedCuePreserved = obj.optBoolean("sharedCuePreserved", false),
            deletedPhysicalPaths = obj.optStringList("deletedPhysicalPaths"),
            invalidatedCoverUris = obj.optStringList("invalidatedCoverUris"),
        )
    }

    fun parseLibraryDeleteResult(obj: JSONObject): LibraryDeleteResult = LibraryDeleteResult(
        deletedAlbumId = obj.optStringOrNull("deletedAlbumId"),
        deletedTrackId = obj.optStringOrNull("deletedTrackId"),
        albumRemoved = obj.optBoolean("albumRemoved", false),
        filesDeleted = obj.optInt("filesDeleted", 0),
        folderRemoved = obj.optBoolean("folderRemoved", false),
        sharedCuePreserved = obj.optBoolean("sharedCuePreserved", false),
        updatedAlbum = obj.optJSONObject("updatedAlbum")?.let(::parseLocalAlbum),
        deletedPhysicalPaths = obj.optStringList("deletedPhysicalPaths"),
        invalidatedCoverUris = obj.optStringList("invalidatedCoverUris"),
    )

    fun parseOwnedAlbumDigest(obj: JSONObject): OwnedAlbumDigest = OwnedAlbumDigest(
        albumId = obj.optString("albumId", obj.optString("id", "")),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        workKey = obj.optString("workKey", ""),
        formatBadge = obj.optString("formatBadge", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        resTier = obj.optString("resTier", ""),
        specScore = obj.optLong("specScore", 0L),
        folderPath = obj.optString("folderPath", ""),
        coverPath = obj.optStringOrNull("coverPath"),
        trackCount = obj.optInt("trackCount", 0),
    )

    fun parseOwnedAlbumDigestListElement(elem: Any?): List<OwnedAlbumDigest> {
        val arr = when (elem) {
            is JSONArray -> elem
            is JSONObject -> elem.optJSONArray("items")
                ?: elem.optJSONArray("digests")
                ?: elem.optJSONArray("albums")
                ?: JSONArray()
            is String -> {
                val trimmed = elem.trim()
                when {
                    trimmed.startsWith("[") -> JSONArray(trimmed)
                    trimmed.startsWith("{") -> {
                        val obj = JSONObject(trimmed)
                        obj.optJSONArray("items")
                            ?: obj.optJSONArray("digests")
                            ?: obj.optJSONArray("albums")
                            ?: JSONArray()
                    }
                    else -> JSONArray()
                }
            }
            else -> JSONArray()
        }
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                arr.optJSONObject(i)?.let { add(parseOwnedAlbumDigest(it)) }
            }
        }
    }

    fun parseNowPlayingDeleteResult(obj: JSONObject): NowPlayingDeleteResult = NowPlayingDeleteResult(
        scope = obj.optString("scope", "singleTrack").ifBlank { "singleTrack" },
        removedTrackIds = obj.optStringList("removedTrackIds"),
        removedAlbumIds = obj.optStringList("removedAlbumIds"),
        updatedAlbum = obj.optJSONObject("updatedAlbum")?.let(::parseLocalAlbum),
        deletedPhysicalPaths = obj.optStringList("deletedPhysicalPaths"),
        invalidatedCoverUris = obj.optStringList("invalidatedCoverUris"),
        filesDeleted = obj.optInt("filesDeleted", 0),
        folderRemoved = obj.optBoolean("folderRemoved", false),
        sharedCuePreserved = obj.optBoolean("sharedCuePreserved", false),
        advancedToTrack = obj.optJSONObject("advancedToTrack")?.let(::parseLocalTrack),
    )

    fun parsePlaylist(obj: JSONObject): Playlist = Playlist(
        id = obj.optString("id", ""),
        name = obj.optString("name", ""),
        trackCount = obj.optInt("trackCount", 0),
        createdAt = obj.optLong("createdAt", 0L),
    )

    fun parsePlaylistList(raw: String): List<Playlist> =
        parsePlaylistListElement(JSONArray(raw))

    fun parsePlaylistListElement(elem: Any?): List<Playlist> {
        val arr = asJsonArray(elem)
        return List(arr.length()) { i -> parsePlaylist(arr.getJSONObject(i)) }
    }

    fun parseLibraryScanProgress(raw: String): LibraryScanProgressEvent =
        parseLibraryScanProgress(JSONObject(raw))

    fun parseLibraryScanProgress(obj: JSONObject): LibraryScanProgressEvent = LibraryScanProgressEvent(
        running = obj.optBoolean("running", false),
        stage = obj.optString("stage", ""),
        dirsDone = obj.optInt("dirsDone", 0),
        dirsTotal = obj.optInt("dirsTotal", 0),
        filesDone = obj.optInt("filesDone", 0),
        filesTotal = obj.optInt("filesTotal", 0),
        albumsIndexed = obj.optInt("albumsIndexed", 0),
        tracksIndexed = obj.optInt("tracksIndexed", 0),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        etaSeconds = obj.optLongOrNull("etaSeconds"),
        currentDir = obj.optString("currentDir", ""),
    )

    fun parseAlbumPlayStats(raw: String): Map<String, AlbumPlayStat> =
        parseAlbumPlayStatsElement(JSONArray(raw))

    fun parseAlbumPlayStatsElement(elem: Any?): Map<String, AlbumPlayStat> {
        val arr = asJsonArray(elem)
        val map = LinkedHashMap<String, AlbumPlayStat>(arr.length())
        for (i in 0 until arr.length()) {
            val o = arr.getJSONObject(i)
            val stat = AlbumPlayStat(
                albumId = o.optString("albumId", ""),
                playCount = o.optInt("playCount", 0),
                lastPlayedAt = o.optLong("lastPlayedAt", 0L),
            )
            if (stat.albumId.isNotEmpty()) map[stat.albumId] = stat
        }
        return map
    }

    fun parseUltrasonicSpectrum(obj: JSONObject): UltrasonicSpectrumReport {
        val cutoffHz = obj.optIntOrNull("cutoffFreqHz")
        val fCutKhz = obj.optDoubleOrNull("fCutKhz") ?: cutoffHz?.let { it / 1000.0 }
        val ultrasonicMean = obj.optDoubleOrNull("ultrasonicBandMeanDbfs")
            ?: obj.optDoubleOrNull("ultrasonicFloorDbfs")
        return UltrasonicSpectrumReport(
            binsDbfs = obj.optDoubleList("binsDbfs"),
            maxFreqHz = obj.optInt("maxFreqHz", 48_000),
            nyquistHz = obj.optInt("nyquistHz", 48_000),
            cutoffFreqHz = cutoffHz ?: fCutKhz?.let { (it * 1000.0).toInt() },
            fCutKhz = fCutKhz,
            audibleBandMeanDbfs = obj.optDouble("audibleBandMeanDbfs", -120.0).let { if (it.isFinite()) it else -120.0 },
            ultrasonicBandMeanDbfs = ultrasonicMean,
            ultrasonicFloorDbfs = obj.optDoubleOrNull("ultrasonicFloorDbfs") ?: ultrasonicMean,
            verdict = obj.optString("verdict", "redBook44k"),
            verdictLabel = obj.optString("verdictLabel", ""),
        )
    }

    fun parseMasterPurityReport(raw: String): MasterPurityReport =
        parseMasterPurityReport(JSONObject(raw))

    fun parseMasterPurityReport(obj: JSONObject): MasterPurityReport {
        val specObj = obj.optJSONObject("ultrasonicSpectrum") ?: obj.optJSONObject("spectrum")
        return MasterPurityReport(
            filePath = obj.optString("filePath", ""),
            format = obj.optString("format", ""),
            containerBitDepth = obj.optInt("containerBitDepth", 0),
            effectiveBitDepth = obj.optInt("effectiveBitDepth", 0),
            purityVerdict = obj.optString("purityVerdict", "standardLossless"),
            purityLabel = obj.optString("purityLabel", ""),
            sampleRate = obj.optInt("sampleRate", 0),
            channels = obj.optInt("channels", 2),
            totalFrames = obj.optLong("totalFrames", 0L),
            dynamicRangeDr = obj.optIntOrNull("dynamicRangeDr"),
            peakDbfs = obj.optDoubleOrNull("peakDbfs"),
            rmsDbfs = obj.optDoubleOrNull("rmsDbfs"),
            clippedSamples = obj.optLong("clippedSamples", 0L),
            integrityOk = obj.optBoolean("integrityOk", true),
            integrityDetail = obj.optString("integrityDetail", ""),
            ultrasonicSpectrum = specObj?.let(::parseUltrasonicSpectrum),
        )
    }

    fun parseWaveformEnvelope(raw: String): WaveformEnvelope =
        parseWaveformEnvelope(JSONObject(raw))

    fun parseWaveformEnvelope(obj: JSONObject): WaveformEnvelope = WaveformEnvelope(
        filePath = obj.optString("filePath", ""),
        peaks = obj.optFloatList("peaks"),
    )

    fun parseTrackMediaAssets(raw: String): TrackMediaAssets =
        parseTrackMediaAssets(JSONObject(raw))

    fun parseTrackMediaAssets(obj: JSONObject): TrackMediaAssets {
        val lyricsArr = obj.optJSONArray("syncedLyrics")
        val bookletArr = obj.optJSONArray("bookletImages")
        val pdfArr = obj.optJSONArray("bookletPdfs")
        return TrackMediaAssets(
            trackId = obj.optString("trackId", ""),
            syncedLyrics = if (lyricsArr != null) {
                List(lyricsArr.length()) { i ->
                    val o = lyricsArr.getJSONObject(i)
                    LyricLine(
                        timeSecs = o.optDouble("timeSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
                        text = o.optString("text", ""),
                    )
                }
            } else {
                emptyList()
            },
            plainLyrics = obj.optStringOrNull("plainLyrics"),
            lyricSource = obj.optStringOrNull("lyricSource"),
            bookletImages = if (bookletArr != null) {
                List(bookletArr.length()) { i ->
                    val o = bookletArr.getJSONObject(i)
                    BookletImageItem(
                        path = o.optString("path", ""),
                        fileName = o.optString("fileName", ""),
                        sizeBytes = o.optLong("sizeBytes", 0L),
                    )
                }
            } else {
                emptyList()
            },
            bookletPdfs = if (pdfArr != null) {
                List(pdfArr.length()) { i ->
                    val o = pdfArr.getJSONObject(i)
                    BookletPdfItem(
                        path = o.optString("path", ""),
                        fileName = o.optString("fileName", ""),
                        sizeBytes = o.optLong("sizeBytes", 0L),
                    )
                }
            } else {
                emptyList()
            },
            lyricOffsetMs = obj.optLong("lyricOffsetMs", 0L),
            canSaveLrcToAlbum = obj.optBoolean("canSaveLrcToAlbum", false),
        )
    }

    fun parseUsbHardwareVolumeState(obj: JSONObject): UsbHardwareVolumeState {
        val minDb = obj.optDouble("minDb", -64.0).let { if (it.isFinite()) it.toFloat() else -64f }
        val maxDb = obj.optDouble("maxDb", 0.0).let { if (it.isFinite()) it.toFloat() else 0f }
        val stepDb = obj.optDouble("stepDb", 0.5).let { if (it.isFinite() && it > 0.0) it.toFloat() else 0.5f }
        val curDb = obj.optDouble("currentDb", 0.0).let { if (it.isFinite()) it.toFloat() else 0f }
        return UsbHardwareVolumeState(
            supported = obj.optBoolean("supported", false),
            muteSupported = obj.optBoolean("muteSupported", false),
            muted = obj.optBoolean("muted", false),
            unitId = obj.optInt("unitId", 0),
            channels = obj.optIntList("channels"),
            minRaw = obj.optInt("minRaw", 0),
            maxRaw = obj.optInt("maxRaw", 0),
            resRaw = obj.optInt("resRaw", 256).coerceAtLeast(1),
            currentRaw = obj.optInt("currentRaw", 0),
            minDb = minDb,
            maxDb = maxDb,
            stepDb = stepDb,
            currentDb = curDb,
            safetyClampedOnAttach = obj.optBoolean("safetyClampedOnAttach", false),
        )
    }

    fun parseOmniSearchResult(obj: JSONObject): OmniSearchUiState {
        val artistsArr = obj.optJSONArray("artists")
        val albumsArr = obj.optJSONArray("albums")
        val tracksArr = obj.optJSONArray("tracks")
        val artists = if (artistsArr != null) {
            List(artistsArr.length()) { i -> parseLibraryArtistSummary(artistsArr.getJSONObject(i)) }
        } else {
            emptyList()
        }
        val albums = if (albumsArr != null) {
            List(albumsArr.length()) { i -> parseLocalAlbum(albumsArr.getJSONObject(i)) }
        } else {
            emptyList()
        }
        val tracks = if (tracksArr != null) {
            List(tracksArr.length()) { i -> parseLocalTrack(tracksArr.getJSONObject(i)) }
        } else {
            emptyList()
        }
        return OmniSearchUiState(
            query = obj.optString("query", ""),
            loading = false,
            artists = artists,
            artistsTotal = obj.optInt("artistsTotal", artists.size),
            albums = albums,
            albumsTotal = obj.optInt("albumsTotal", albums.size),
            tracks = tracks,
            tracksTotal = obj.optInt("tracksTotal", tracks.size),
        )
    }

    fun parseAudioSignalPath(obj: JSONObject): AudioSignalPath = AudioSignalPath(
        quality = obj.optString("quality", "idle"),
        summaryLabel = obj.optString("summaryLabel", "待机"),
        sourceCodec = obj.optString("sourceCodec", ""),
        sourceSampleRate = obj.optInt("sourceSampleRate", 0),
        sourceBitDepth = obj.optInt("sourceBitDepth", 0),
        sourceChannels = obj.optInt("sourceChannels", 2),
        sourceBitrateKbps = obj.optInt("sourceBitrateKbps", 0),
        decoderName = obj.optString("decoderName", "无损 PCM 解码"),
        dspState = obj.optString("dspState", "0.0 dB 直通"),
        bitPerfectActive = obj.optBoolean("bitPerfectActive", false),
        exclusiveActive = obj.optBoolean("exclusiveActive", false),
        outputDeviceId = obj.optString("outputDeviceId", "auto"),
        outputDeviceName = obj.optString("outputDeviceName", "机身内置音频通道"),
        outputSampleRate = obj.optInt("outputSampleRate", 0),
        outputFormat = obj.optString("outputFormat", ""),
        outputChannels = obj.optInt("outputChannels", 2),
    )

    fun parsePlaybackMeta(raw: String): PlaybackMeta = parsePlaybackMeta(JSONObject(raw))

    fun parsePlaybackMeta(obj: JSONObject): PlaybackMeta {
        val queueArr = obj.optJSONArray("queue")
        val signalObj = obj.optJSONObject("signalPath")
        val signalPath = signalObj?.let(::parseAudioSignalPath) ?: AudioSignalPath()
        val usbUac2 = obj.optBoolean("usbUac2Active", false)
        val hasDirectHwField = obj.has("directHardwareActive") && !obj.isNull("directHardwareActive")
        val rawDirectHw = obj.optBoolean("directHardwareActive", false)
        val exclusive = when {
            obj.has("exclusiveActive") && !obj.isNull("exclusiveActive") ->
                obj.optBoolean("exclusiveActive", false)
            signalObj != null && signalObj.has("exclusiveActive") && !signalObj.isNull("exclusiveActive") ->
                signalPath.exclusiveActive
            else -> usbUac2 || rawDirectHw
        }
        val directHw = if (hasDirectHwField) rawDirectHw else (exclusive || usbUac2)
        val activeOutputChannel = obj.optStringOrNull("activeOutputChannel") ?: when {
            usbUac2 -> "usbUac2"
            directHw -> "builtinDirect"
            else -> "androidTrackFallback"
        }
        return PlaybackMeta(
            isPlaying = obj.optBoolean("isPlaying", false),
            isAudition = obj.optBoolean("isAudition", false),
            currentTrack = obj.optJSONObject("currentTrack")?.let(::parseLocalTrack),
            auditionTrack = obj.optJSONObject("auditionTrack")?.let(::parseAuditionTrack),
            positionSecs = obj.optDouble("positionSecs", 0.0).let { if (it.isFinite() && it >= 0.0) it else 0.0 },
            durationSecs = obj.optDouble("durationSecs", 0.0).let { if (it.isFinite()) it else 0.0 },
            loopMode = obj.optString("loopMode", "list"),
            codecInfo = obj.optString("codecInfo", ""),
            sampleRate = obj.optInt("sampleRate", 0),
            bitDepth = obj.optInt("bitDepth", 0),
            channels = obj.optInt("channels", 2),
            bitPerfectMode = obj.optBoolean("bitPerfectMode", true),
            exclusiveActive = exclusive,
            dsdOutputMode = obj.optString("dsdOutputMode", "dop"),
            activeOutputChannel = activeOutputChannel,
            activeDeviceName = obj.optString("activeDeviceName", signalPath.outputDeviceName),
            deviceFallbackReason = obj.optStringOrNull("deviceFallbackReason"),
            playbackError = obj.optStringOrNull("playbackError"),
            buffering = obj.optBoolean("buffering", false),
            bufferingText = obj.optStringOrNull("bufferingText"),
            gracefulStopMode = obj.optString("gracefulStopMode", "off"),
            gracefulStopTargetAt = obj.optLongOrNull("gracefulStopTargetAt"),
            ramPreloadActive = obj.optBoolean("ramPreloadActive", false),
            ramPreloadBytes = obj.optLong("ramPreloadBytes", 0L),
            dopActive = obj.optBoolean("dopActive", false),
            directHardwareActive = directHw,
            usbUac2Active = usbUac2,
            cloudStagedFilePath = obj.optStringOrNull("cloudStagedFilePath"),
            channelGuardEnabled = obj.optBoolean("channelGuardEnabled", true),
            channelGuardActive = obj.optBoolean("channelGuardActive", false),
            channelGuardNote = obj.optStringOrNull("channelGuardNote"),
            signalPath = signalPath,
            queueIndex = obj.optInt("queueIndex", obj.optInt("currentIndex", 0)),
            queueRevision = obj.optLong("queueRevision", obj.optLong("version", 0L)),
            queueTotal = obj.optInt("queueTotal", obj.optInt("total", queueArr?.length() ?: 0)),
        )
    }

    fun parsePlaybackQueueSnapshot(obj: JSONObject): PlaybackQueueSnapshot {
        val queueArr = obj.optJSONArray("queue")
        val rev = obj.optLong("queueRevision", obj.optLong("version", 0L))
        val idx = obj.optInt("queueIndex", obj.optInt("currentIndex", 0))
        val total = obj.optInt("queueTotal", obj.optInt("total", queueArr?.length() ?: 0))
        return PlaybackQueueSnapshot(
            queueRevision = rev,
            queueIndex = idx,
            queueTotal = total,
        )
    }

    fun parseQueueWindowState(elem: Any?): QueueWindowState {
        val obj = asJsonObject(elem)
        val arr = obj.optJSONArray("items")
            ?: obj.optJSONArray("tracks")
            ?: obj.optJSONArray("queue")
            ?: JSONArray()
        val items = List(arr.length()) { i -> parseLocalTrack(arr.getJSONObject(i)) }
        val offset = obj.optInt("windowOffset", obj.optInt("offset", 0)).coerceAtLeast(0)
        val total = obj.optInt(
            "total",
            obj.optInt("queueTotal", obj.optInt("totalCount", offset + items.size)),
        ).coerceAtLeast(0)
        return QueueWindowState(
            total = total,
            windowOffset = offset,
            items = items,
            loading = false,
            error = null,
            upcomingClockSwitches = obj.optInt("upcomingClockSwitches", 0).coerceAtLeast(0),
            upcomingDomainSwitches = obj.optInt("upcomingDomainSwitches", 0).coerceAtLeast(0),
        )
    }

    fun parseAbCompareSlot(obj: JSONObject): AbCompareSlot = AbCompareSlot(
        track = parseLocalTrack(obj.getJSONObject("track")),
        editionLabel = obj.optString("editionLabel", ""),
        specBadge = obj.optString("specBadge", ""),
        ramReady = obj.optBoolean("ramReady", false),
    )

    fun parseAbCompareState(raw: String): AbCompareState = parseAbCompareState(JSONObject(raw))

    fun parseAbCompareState(obj: JSONObject): AbCompareState = AbCompareState(
        active = obj.optBoolean("active", false),
        slotA = obj.optJSONObject("slotA")?.let(::parseAbCompareSlot),
        slotB = obj.optJSONObject("slotB")?.let(::parseAbCompareSlot),
        currentSlot = obj.optString("currentSlot", "A"),
        displayChannel = obj.optString("displayChannel", "A"),
        blindMode = obj.optBoolean("blindMode", false),
        blindRevealed = obj.optBoolean("blindRevealed", false),
        blindSwapped = obj.optBoolean("blindSwapped", false),
        abxMode = obj.optBoolean("abxMode", false),
        abxActiveSource = obj.optString("abxActiveSource", obj.optString("currentSlot", "A")),
        abxTrials = obj.optInt("abxTrials", 0),
        abxHits = obj.optInt("abxHits", 0),
        abxRevealedX = obj.optStringOrNull("abxRevealedX"),
        abxLastGuessCorrect = if (obj.has("abxLastGuessCorrect") && !obj.isNull("abxLastGuessCorrect")) {
            obj.optBoolean("abxLastGuessCorrect")
        } else {
            null
        },
    )

    fun parseRipLogEntry(obj: JSONObject): RipLogEntry = RipLogEntry(
        fileName = obj.optString("fileName", ""),
        path = obj.optString("path", ""),
        sizeBytes = obj.optLong("sizeBytes", 0L),
        ripper = obj.optString("ripper", "").ifBlank { obj.optString("toolHint", "") }.ifBlank { "抓轨日志" },
        encoding = obj.optString("encoding", "UTF-8"),
        content = obj.optString("content", ""),
    )

    fun parseRipLogList(arr: JSONArray): List<RipLogEntry> =
        (0 until arr.length()).mapNotNull { idx ->
            arr.optJSONObject(idx)?.let(::parseRipLogEntry)
        }

    fun parsePcDiscoveredHost(obj: JSONObject): PcDiscoveredHost = PcDiscoveredHost(
        host = obj.optString("host", ""),
        httpPort = obj.optInt("httpPort", 28930),
        deviceName = obj.optString("deviceName", ""),
        deviceId = obj.optString("deviceId", ""),
        protocolVersion = obj.optInt("protocolVersion", 1),
    )

    fun parsePcRemoteAlbum(obj: JSONObject): PcRemoteAlbum = PcRemoteAlbum(
        id = obj.optString("id", ""),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        formatSpec = obj.optString("formatSpec", ""),
        formatBadge = obj.optString("formatBadge", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        trackCount = obj.optInt("trackCount", 0),
        totalDurationSecs = obj.optDouble("totalDurationSecs", 0.0),
        relativePath = obj.optString("relativePath", ""),
        folderName = obj.optString("folderName", ""),
        hasCover = obj.optBoolean("hasCover", false),
        isFavorite = obj.optBoolean("isFavorite", false),
        totalBytes = obj.optLong("totalBytes", 0L),
        coverUrl = obj.optStringOrNull("coverUrl"),
    )

    fun parsePcRemoteTrack(obj: JSONObject): PcRemoteTrack = PcRemoteTrack(
        id = obj.optString("id", ""),
        albumId = obj.optString("albumId", ""),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        album = obj.optString("album", ""),
        trackNo = obj.optInt("trackNo", 0),
        discNo = obj.optInt("discNo", 1).coerceAtLeast(1),
        fileName = obj.optString("fileName", ""),
        relativePath = obj.optString("relativePath", ""),
        format = obj.optString("format", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        bitrateKbps = obj.optInt("bitrateKbps", 0),
        durationSecs = obj.optDouble("durationSecs", 0.0),
        sizeBytes = obj.optLong("sizeBytes", 0L),
        isFavorite = obj.optBoolean("isFavorite", false),
        streamUrl = obj.optString("streamUrl", ""),
        coverUrl = obj.optStringOrNull("coverUrl"),
    )

    fun parsePcRemotePlaylist(obj: JSONObject): PcRemotePlaylist {
        val tracksArr = obj.optJSONArray("tracks")
        val tracks = if (tracksArr != null) {
            (0 until tracksArr.length()).mapNotNull { tracksArr.optJSONObject(it)?.let(::parsePcRemoteTrack) }
        } else {
            emptyList()
        }
        return PcRemotePlaylist(
            id = obj.optString("id", obj.optString("name", "")),
            name = obj.optString("name", "未命名歌单"),
            trackCount = obj.optInt("trackCount", tracks.size),
            tracks = tracks,
        )
    }

    fun parsePcRemoteNowPlaying(obj: JSONObject): PcRemoteNowPlaying {
        val currentTrack = obj.optJSONObject("currentTrack")?.let(::parsePcRemoteTrack)
        val queueArr = obj.optJSONArray("queue")
        val queue = if (queueArr != null) {
            (0 until queueArr.length()).mapNotNull { queueArr.optJSONObject(it)?.let(::parsePcRemoteTrack) }
        } else {
            emptyList()
        }
        val rawDur = obj.optDouble("durationSecs", 0.0)
        val dur = if (rawDur > 0.0) rawDur else (currentTrack?.durationSecs ?: 0.0)
        return PcRemoteNowPlaying(
            ok = obj.optBoolean("ok", true),
            isPlaying = obj.optBoolean("isPlaying", false),
            positionSecs = obj.optDouble("positionSecs", 0.0).coerceAtLeast(0.0),
            durationSecs = dur.coerceAtLeast(0.0),
            loopMode = obj.optString("loopMode", "list").ifBlank { "list" },
            queueIndex = obj.optInt("queueIndex", 0).coerceAtLeast(0),
            deviceName = obj.optString("deviceName", ""),
            outputDevice = obj.optString("outputDevice", ""),
            bitPerfect = obj.optBoolean("bitPerfect", true),
            signalSummary = obj.optString("signalSummary", ""),
            coverUrl = obj.optStringOrNull("coverUrl"),
            volumeScalar = if (obj.has("volumeScalar") && !obj.isNull("volumeScalar")) {
                obj.optDouble("volumeScalar", 1.0)
            } else {
                null
            },
            volumeLockedBitPerfect = obj.optBoolean("volumeLockedBitPerfect", true),
            currentTrack = currentTrack,
            queue = queue,
        )
    }

    fun parsePcLibrarySnapshot(obj: JSONObject, existing: PcLibraryUiState = PcLibraryUiState()): PcLibraryUiState {
        val albumsArr = obj.optJSONArray("albums")
        val albums = if (albumsArr != null) {
            (0 until albumsArr.length()).mapNotNull { albumsArr.optJSONObject(it)?.let(::parsePcRemoteAlbum) }
        } else {
            emptyList()
        }
        val plArr = obj.optJSONArray("playlists")
        val playlists = if (plArr != null) {
            (0 until plArr.length()).mapNotNull { plArr.optJSONObject(it)?.let(::parsePcRemotePlaylist) }
        } else {
            existing.playlists
        }
        return existing.copy(
            connected = obj.optBoolean("connected", false),
            host = obj.optStringOrNull("host"),
            httpPort = obj.optInt("httpPort", 28930),
            deviceName = obj.optStringOrNull("deviceName"),
            deviceId = obj.optStringOrNull("deviceId"),
            hasSavedPairing = obj.optBoolean("hasSavedPairing", existing.hasSavedPairing),
            albums = albums,
            playlists = playlists,
            trackCount = obj.optInt("trackCount", albums.sumOf { it.trackCount }),
            connecting = false,
            error = null,
        )
    }

    fun parseTagFilenameNormPreview(obj: JSONObject): TagFilenameNormPreview {
        val arr = obj.optJSONArray("items")
        val items = if (arr != null) {
            (0 until arr.length()).mapNotNull { idx ->
                val it = arr.optJSONObject(idx) ?: return@mapNotNull null
                TagFilenameNormItem(
                    trackId = it.optString("trackId", ""),
                    discNo = it.optInt("discNo", 1),
                    trackNo = it.optInt("trackNo", 1),
                    beforeLabel = it.optString("beforeLabel", ""),
                    afterLabel = it.optString("afterLabel", ""),
                    oldPath = it.optString("oldPath", ""),
                    newPath = it.optString("newPath", ""),
                    willChange = it.optBoolean("willChange", false),
                    skippedReason = it.optStringOrNull("skippedReason"),
                )
            }
        } else {
            emptyList()
        }
        return TagFilenameNormPreview(
            albumId = obj.optString("albumId", ""),
            direction = obj.optString("direction", "tags_to_filename"),
            template = obj.optString("template", "{track:02} {title}"),
            totalTracks = obj.optInt("totalTracks", items.size),
            changedCount = obj.optInt("changedCount", 0),
            skippedCount = obj.optInt("skippedCount", 0),
            conflictCount = obj.optInt("conflictCount", 0),
            items = items,
        )
    }

    fun parseAlbumDrProgress(obj: JSONObject): AlbumDrProgressEvent = AlbumDrProgressEvent(
        albumId = obj.optString("albumId", ""),
        done = obj.optInt("done", 0),
        total = obj.optInt("total", 0),
        currentTrack = obj.optString("currentTrack", ""),
        running = obj.optBoolean("running", false),
    )

    fun parseAlbumDrReport(obj: JSONObject): AlbumDrReport {
        val arr = obj.optJSONArray("tracks")
        val rows = if (arr != null) {
            (0 until arr.length()).mapNotNull { i ->
                arr.optJSONObject(i)?.let { t ->
                    AlbumDrTrackRow(
                        trackId = t.optString("trackId", ""),
                        discNo = t.optInt("discNo", 1),
                        trackNo = t.optInt("trackNo", i + 1),
                        title = t.optString("title", ""),
                        durationSecs = t.optDouble("durationSecs", 0.0),
                        format = t.optString("format", ""),
                        sampleRate = t.optInt("sampleRate", 0),
                        containerBitDepth = t.optInt("containerBitDepth", 0),
                        effectiveBitDepth = t.optInt("effectiveBitDepth", 0),
                        drValue = if (t.isNull("drValue")) null else t.optInt("drValue"),
                        peakDbfs = if (t.isNull("peakDbfs")) null else t.optDouble("peakDbfs"),
                        rmsDbfs = if (t.isNull("rmsDbfs")) null else t.optDouble("rmsDbfs"),
                        clippedSamples = t.optLong("clippedSamples", 0L),
                    )
                }
            }
        } else {
            emptyList()
        }
        return AlbumDrReport(
            albumId = obj.optString("albumId", ""),
            albumTitle = obj.optString("albumTitle", ""),
            artist = obj.optString("artist", ""),
            folderPath = obj.optString("folderPath", ""),
            formatSummary = obj.optString("formatSummary", ""),
            officialAlbumDr = obj.optInt("officialAlbumDr", 0),
            meanDr = obj.optDouble("meanDr", 0.0),
            minDr = obj.optInt("minDr", 0),
            maxDr = obj.optInt("maxDr", 0),
            scannedTracks = obj.optInt("scannedTracks", rows.size),
            totalTracks = obj.optInt("totalTracks", rows.size),
            cancelled = obj.optBoolean("cancelled", false),
            tracks = rows,
            reportText = obj.optString("reportText", ""),
        )
    }

    fun parseDffRemuxPreview(obj: JSONObject): DffRemuxPreview {
        val arr = obj.optJSONArray("tracks")
        val tracks = if (arr != null) {
            (0 until arr.length()).mapNotNull { i ->
                arr.optJSONObject(i)?.let { t ->
                    DffRemuxTrackItem(
                        trackNo = t.optInt("trackNo", i + 1),
                        sourcePath = t.optString("sourcePath", ""),
                        fileName = t.optString("fileName", ""),
                        title = t.optString("title", ""),
                        artist = t.optString("artist", ""),
                        dsdSampleRate = t.optInt("dsdSampleRate", 2_822_400),
                        dsdTier = t.optString("dsdTier", "DSD64"),
                        channels = t.optInt("channels", 2),
                        durationSecs = t.optDouble("durationSecs", 0.0),
                        sizeBytes = t.optLong("sizeBytes", 0L),
                    )
                }
            }
        } else {
            emptyList()
        }
        return DffRemuxPreview(
            inputPath = obj.optString("inputPath", ""),
            outputDir = obj.optString("outputDir", ""),
            albumTitle = obj.optString("albumTitle", ""),
            artist = obj.optString("artist", ""),
            hasCover = obj.optBoolean("hasCover", false),
            coverPath = obj.optStringOrNull("coverPath"),
            totalSourceBytes = obj.optLong("totalSourceBytes", 0L),
            tracks = tracks,
        )
    }

    fun parseDffRemuxProgress(obj: JSONObject): DffRemuxProgressEvent = DffRemuxProgressEvent(
        inputPath = obj.optString("inputPath", ""),
        tracksDone = obj.optInt("tracksDone", 0),
        tracksTotal = obj.optInt("tracksTotal", 0),
        currentTrack = obj.optString("currentTrack", ""),
        progress = obj.optDouble("progress", 0.0),
        running = obj.optBoolean("running", false),
        message = obj.optString("message", ""),
    )

    fun parseDffRemuxResult(obj: JSONObject): DffRemuxResult {
        val arr = obj.optJSONArray("tracks")
        val tracks = if (arr != null) {
            (0 until arr.length()).mapNotNull { i ->
                arr.optJSONObject(i)?.let { t ->
                    DffRemuxTrackResult(
                        sourcePath = t.optString("sourcePath", ""),
                        outputPath = t.optString("outputPath", ""),
                        title = t.optString("title", ""),
                        dsdTier = t.optString("dsdTier", "DSD64"),
                        sampleCount = t.optLong("sampleCount", 0L),
                        bitstreamHashHex = t.optString("bitstreamHashHex", ""),
                        verifiedBitExact = t.optBoolean("verifiedBitExact", false),
                        coverEmbedded = t.optBoolean("coverEmbedded", false),
                        bytesWritten = t.optLong("bytesWritten", 0L),
                    )
                }
            }
        } else {
            emptyList()
        }
        return DffRemuxResult(
            inputPath = obj.optString("inputPath", ""),
            outputDir = obj.optString("outputDir", ""),
            tracksConverted = obj.optInt("tracksConverted", tracks.size),
            tracksTotal = obj.optInt("tracksTotal", tracks.size),
            totalBytesWritten = obj.optLong("totalBytesWritten", 0L),
            coverEmbedded = obj.optBoolean("coverEmbedded", false),
            allVerifiedBitExact = obj.optBoolean("allVerifiedBitExact", false),
            cancelled = obj.optBoolean("cancelled", false),
            tracks = tracks,
        )
    }

    fun parseHardwareAudioCapabilities(raw: String): HardwareAudioCapabilities =
        parseHardwareAudioCapabilities(JSONObject(raw))

    fun parseHardwareAudioCapabilities(obj: JSONObject): HardwareAudioCapabilities {
        val rawRoute = obj.optStringOrNull("activeRouteType")
            ?: obj.optStringOrNull("activeOutputMode")
            ?: obj.optStringOrNull("activeOutputType")
            ?: "builtinDirect"
        val normalizedRoute = when (rawRoute) {
            "usbUac2Exclusive", "usb_dac" -> "usbUac2"
            "builtInDirectDac", "wired_direct", "builtin_dac" -> "builtinDirect"
            else -> rawRoute
        }
        val usbConnected = obj.optBoolean(
            "usbUac2Connected",
            obj.optBoolean("isUsbDacConnected", obj.optBoolean("usbDacConnected", false)),
        )
        return HardwareAudioCapabilities(
            deviceName = obj.optStringOrNull("deviceName")
                ?: obj.optStringOrNull("activeOutputName")
                ?: "机身内置音频通道",
            activeRouteType = normalizedRoute,
            directPcmSupported = obj.optBoolean(
                "directPcmSupported",
                obj.optBoolean("exclusiveSupported", false),
            ),
            usbUac2Connected = usbConnected,
            usbDacName = obj.optStringOrNull("usbDacName")
                ?: if (usbConnected) obj.optStringOrNull("deviceName") else null,
            usbDacVid = obj.optInt("usbDacVid", obj.optInt("usbVendorId", 0)),
            usbDacPid = obj.optInt("usbDacPid", obj.optInt("usbProductId", 0)),
            supportedSampleRates = obj.optIntList(
                "supportedSampleRates",
                listOf(44100, 48000, 88200, 96000, 176400, 192000),
            ),
            supportedBitDepths = obj.optIntList("supportedBitDepths", listOf(16, 24, 32)),
            maxChannels = obj.optInt("maxChannels", 2),
            dop64Supported = obj.optBoolean("dop64Supported", obj.optBoolean("supportsDop64", false)),
            dop128Supported = obj.optBoolean("dop128Supported", obj.optBoolean("supportsDop128", false)),
            dop256Supported = obj.optBoolean("dop256Supported", obj.optBoolean("supportsDop256", false)),
            nativeDsdSupported = obj.optBoolean("nativeDsdSupported", false),
            routedSampleRate = obj.optInt("routedSampleRate", 0),
            hwVolumeSupported = obj.optBoolean("hwVolumeSupported", false),
            hwVolumeMuted = obj.optBoolean("hwVolumeMuted", false),
            hwVolumeCurDb = obj.optDouble("hwVolumeCurDb", obj.optDouble("hwVolumeDb", 0.0))
                .let { if (it.isFinite()) it.toFloat() else 0f },
            hwVolumeMinDb = obj.optDouble("hwVolumeMinDb", -64.0)
                .let { if (it.isFinite()) it.toFloat() else -64f },
            hwVolumeMaxDb = obj.optDouble("hwVolumeMaxDb", 0.0)
                .let { if (it.isFinite()) it.toFloat() else 0f },
            hwVolumeStepDb = obj.optDouble("hwVolumeStepDb", 0.5)
                .let { if (it.isFinite() && it > 0.0) it.toFloat() else 0.5f },
            probedAt = obj.optLong("probedAt", 0L),
        )
    }

    fun parseDualStorageVolume(obj: JSONObject): DualStorageVolume = DualStorageVolume(
        id = obj.optString("id", obj.optString("rootPath", "")),
        name = obj.optString("name", "存储卷"),
        kind = obj.optString("kind", "internal"),
        rootPath = obj.optString("rootPath", ""),
        musicPath = obj.optString("musicPath", ""),
        totalBytes = obj.optLong("totalBytes", 0L),
        freeBytes = obj.optLong("freeBytes", 0L),
        usedBytes = obj.optLong("usedBytes", 0L),
        removable = obj.optBoolean("isRemovable", obj.optBoolean("removable", false)),
        writable = obj.optBoolean("isWritable", obj.optBoolean("writable", true)),
        isDefaultTarget = obj.optBoolean("isPrimaryTarget", obj.optBoolean("isDefaultTarget", false)),
    )

    fun parseDualStorageSnapshot(raw: String): DualStorageSnapshot =
        parseDualStorageSnapshot(JSONObject(raw))

    fun parseDualStorageSnapshot(obj: JSONObject): DualStorageSnapshot {
        val volArr = obj.optJSONArray("volumes")
        return DualStorageSnapshot(
            volumes = if (volArr != null) List(volArr.length()) { i -> parseDualStorageVolume(volArr.getJSONObject(i)) } else emptyList(),
            defaultMusicDir = obj.optStringOrNull("defaultDownloadDir")
                ?: obj.optString("defaultMusicDir", ""),
            extraLibraryDirs = obj.optStringList("libraryRoots")
                .ifEmpty { obj.optStringList("extraLibraryDirs") },
            hiddenJunkCount = obj.optInt("junkFileCount", obj.optInt("hiddenJunkCount", 0)),
            hiddenJunkBytes = obj.optLong("junkTotalBytes", obj.optLong("hiddenJunkBytes", 0L)),
            totalAlbums = obj.optInt("totalAlbums", 0),
            totalTracks = obj.optInt("totalTracks", 0),
            hasAllFilesAccess = obj.optBoolean("hasAllFilesPermission", obj.optBoolean("hasAllFilesAccess", false)),
            scannedAt = obj.optLong("scannedAt", 0L),
        )
    }

    fun parseFsEntryItem(obj: JSONObject): FsEntryItem = FsEntryItem(
        name = obj.optString("name", ""),
        path = obj.optString("path", ""),
        isDir = obj.optBoolean("isDir", false),
        sizeBytes = obj.optLong("sizeBytes", 0L),
        modifiedAt = obj.optLong("modifiedAt", 0L),
        extension = obj.optString("extension", ""),
        isAudio = obj.optBoolean("isAudio", false),
        isCue = obj.optBoolean("isCue", false),
        isSacdIso = obj.optBoolean("isSacdIso", false),
        isArchive = obj.optBoolean("isArchive", false),
        childCount = obj.optInt("childCount", 0),
        isSystemDir = obj.optBoolean("isSystemDir", false),
        hasPlayableMedia = obj.optBoolean("hasPlayableMedia", true),
    )

    fun parseFsDirListing(obj: JSONObject): FsDirListing {
        val arr = obj.optJSONArray("entries")
        return FsDirListing(
            currentPath = obj.optString("currentPath", ""),
            parentPath = obj.optStringOrNull("parentPath"),
            volumeRoot = obj.optString("volumeRoot", ""),
            volumeName = obj.optString("volumeName", ""),
            freeBytes = obj.optLong("freeBytes", 0L),
            totalBytes = obj.optLong("totalBytes", 0L),
            writable = obj.optBoolean("writable", true),
            entries = if (arr != null) List(arr.length()) { i -> parseFsEntryItem(arr.getJSONObject(i)) } else emptyList(),
        )
    }

    fun parseFsTransferProgress(raw: String): FsTransferProgress =
        parseFsTransferProgress(JSONObject(raw))

    fun parseFsTransferProgress(obj: JSONObject): FsTransferProgress = FsTransferProgress(
        running = obj.optBoolean("running", false),
        operation = obj.optString("operation", ""),
        currentFile = obj.optString("currentFile", ""),
        filesDone = obj.optInt("filesDone", 0),
        filesTotal = obj.optInt("filesTotal", 0),
        bytesDone = obj.optLong("bytesDone", 0L),
        bytesTotal = obj.optLong("bytesTotal", 0L),
        speedBytesPerSec = obj.optLong("speedBytesPerSec", 0L),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        cancelled = obj.optBoolean("cancelled", false),
        message = obj.optString("message", ""),
    )

    fun parseFsTransferResult(obj: JSONObject): FsTransferResult = FsTransferResult(
        operation = obj.optString("operation", ""),
        filesTransferred = obj.optInt("filesTransferred", 0),
        bytesTransferred = obj.optLong("bytesTransferred", 0L),
        destPaths = obj.optStringList("destPaths"),
        affectedDirs = obj.optStringList("affectedDirs"),
        cancelled = obj.optBoolean("cancelled", false),
    )

    fun parseFsDeleteResult(obj: JSONObject): FsDeleteResult = FsDeleteResult(
        deletedFiles = obj.optInt("deletedFiles", 0),
        deletedDirs = obj.optInt("deletedDirs", 0),
        freedBytes = obj.optLong("freedBytes", 0L),
        deletedPaths = obj.optStringList("deletedPaths"),
    )

    fun parseJunkCleanupProgress(raw: String): JunkCleanupProgress =
        parseJunkCleanupProgress(JSONObject(raw))

    fun parseJunkCleanupProgress(obj: JSONObject): JunkCleanupProgress = JunkCleanupProgress(
        running = obj.optBoolean("running", false),
        deleted = obj.optInt("deleted", 0),
        done = obj.optInt("done", 0),
        total = obj.optInt("total", 0),
        failed = obj.optInt("failed", 0),
        freedBytes = obj.optLong("freedBytes", 0L),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        cancelled = obj.optBoolean("cancelled", false),
        message = obj.optString("message", ""),
    )

    fun parseJunkCleanupResult(raw: String): JunkCleanupResult =
        parseJunkCleanupResult(JSONObject(raw))

    fun parseJunkCleanupResult(obj: JSONObject): JunkCleanupResult = JunkCleanupResult(
        deletedCount = obj.optInt("deletedCount", 0),
        failedCount = obj.optInt("failedCount", 0),
        freedBytes = obj.optLong("freedBytes", 0L),
        elapsedMs = obj.optLong("elapsedMs", 0L),
        cancelled = obj.optBoolean("cancelled", false),
        message = obj.optString("message", ""),
    )

    fun parseLanSyncStatus(raw: String): LanSyncStatus = parseLanSyncStatus(JSONObject(raw))

    fun parseLanSyncStatus(obj: JSONObject): LanSyncStatus = LanSyncStatus(
        running = obj.optBoolean("running", false),
        bindAddress = obj.optStringOrNull("bindAddr") ?: obj.optString("bindAddress", "0.0.0.0"),
        port = obj.optInt("listenPort", obj.optInt("port", 28920)),
        displayUrl = obj.optStringOrNull("advertisedUrl") ?: obj.optString("displayUrl", ""),
        targetDir = obj.optStringOrNull("targetMusicDir") ?: obj.optString("targetDir", ""),
        receivedAlbums = obj.optInt("receivedAlbums", 0),
        receivedFiles = obj.optInt("receivedFiles", 0),
        receivedBytes = obj.optLong("bytesReceived", obj.optLong("receivedBytes", 0L)),
        speedBytesPerSec = obj.optLong("speedBytesPerSec", 0L),
        lastClientIp = obj.optStringOrNull("lastClientIp"),
        currentFile = obj.optStringOrNull("currentFile"),
        message = obj.optStringOrNull("lastError") ?: obj.optString("message", ""),
        pairingPin = obj.optStringOrNull("pairingPin") ?: "",
    )

    fun parseAppSettings(raw: String): AppSettings = parseAppSettings(JSONObject(raw))

    fun parseAppSettings(obj: JSONObject): AppSettings = AppSettings(
        defaultDownloadDir = obj.optString("defaultDownloadDir", ""),
        folderTemplate = obj.optString("folderTemplate", "{artist} - {album} [{format}]"),
        maxConcurrentDownloads = obj.optInt("maxConcurrentDownloads", 1).coerceIn(1, 2),
        autoDeleteArchives = obj.optBoolean("autoDeleteArchives", true),
        autoCleanCloudTemp = obj.optBoolean("autoCleanCloudTemp", true),
        syncIntervalMinutes = obj.optInt("syncIntervalMinutes", 30),
        wasapiExclusive = obj.optBoolean("wasapiExclusive", true),
        bitPerfectMode = obj.optBoolean("bitPerfectMode", true),
        audioDeviceId = obj.optString("audioDeviceId", "auto"),
        audioDeviceName = obj.optStringOrNull("audioDeviceName"),
        dsdOutputMode = obj.optString("dsdOutputMode", "dop"),
        dsdTargetSampleRate = obj.optInt("dsdTargetSampleRate", 0),
        ramPreloadMaxMb = obj.optInt("ramPreloadMaxMb", 64).coerceIn(16, 128),
        antiPopDrainEnabled = obj.optBoolean("antiPopDrainEnabled", true),
        autoSwitchUsbDac = obj.optBoolean("autoSwitchUsbDac", true),
        dacLockDelayMs = obj.optInt("dacLockDelayMs", 150),
        channelGuardEnabled = obj.optBoolean("channelGuardEnabled", true),
        extraLibraryDirs = obj.optStringList("extraLibraryDirs"),
        baiduAppDirName = obj.optString("baiduAppDirName", "HiResDesk"),
        preferredDapDeviceId = obj.optStringOrNull("preferredDapDeviceId"),
        dapTargetStorageId = obj.optStringOrNull("dapTargetStorageId"),
        dapTargetRootDir = obj.optString("dapTargetRootDir", "Music"),
        dapCustomRoots = obj.optStringList("dapCustomRoots"),
        autoSyncDownloadsToDap = obj.optBoolean("autoSyncDownloadsToDap", false),
        autoFetchOnlineCovers = obj.optBoolean("autoFetchOnlineCovers", true),
        mediaKeysEnabled = obj.optBoolean("mediaKeysEnabled", true),
        closeToBackground = obj.optBoolean("closeToBackground", false),
        pureBlackTheme = obj.optBoolean("pureBlackTheme", false),
        bottomThumbMode = obj.optBoolean("bottomThumbMode", false),
        splitDeckMode = obj.optBoolean("splitDeckMode", false),
        zeroImageTrackMode = obj.optBoolean("zeroImageTrackMode", false),
        peakMeterEnabled = obj.optBoolean("peakMeterEnabled", true),
        quickNowPlayingDelete = obj.optBoolean("quickNowPlayingDelete", false),
        preferredStorageRoot = obj.optStringOrNull("preferredStorageRoot"),
        usbHwVolumeGuardEnabled = obj.optBoolean("usbHwVolumeGuardEnabled", true),
        usbHwVolumeSafeCeilingDb = obj.optDouble("usbHwVolumeSafeCeilingDb", -24.0)
            .let { if (it.isFinite()) it.toFloat().coerceIn(-60f, 0f) else -24f },
        rawJson = obj.toString(),
    )

    fun toJson(settings: AppSettings): JSONObject {
        val base = settings.rawJson?.let { runCatching { JSONObject(it) }.getOrNull() } ?: JSONObject()
        return base.apply {
            put("defaultDownloadDir", settings.defaultDownloadDir)
            put("folderTemplate", settings.folderTemplate)
            put("maxConcurrentDownloads", settings.maxConcurrentDownloads.coerceIn(1, 2))
            put("autoDeleteArchives", settings.autoDeleteArchives)
            put("autoCleanCloudTemp", settings.autoCleanCloudTemp)
            put("syncIntervalMinutes", settings.syncIntervalMinutes)
            put("wasapiExclusive", settings.wasapiExclusive)
            put("bitPerfectMode", settings.bitPerfectMode)
            put("audioDeviceId", settings.audioDeviceId)
            if (settings.audioDeviceName.isNullOrBlank()) remove("audioDeviceName") else put("audioDeviceName", settings.audioDeviceName)
            put("dsdOutputMode", settings.dsdOutputMode)
            put("dsdTargetSampleRate", settings.dsdTargetSampleRate)
            put("ramPreloadMaxMb", settings.ramPreloadMaxMb.coerceIn(16, 128))
            put("antiPopDrainEnabled", settings.antiPopDrainEnabled)
            put("autoSwitchUsbDac", settings.autoSwitchUsbDac)
            put("dacLockDelayMs", settings.dacLockDelayMs)
            put("channelGuardEnabled", settings.channelGuardEnabled)
            put("extraLibraryDirs", JSONArray(settings.extraLibraryDirs))
            put("baiduAppDirName", settings.baiduAppDirName)
            if (settings.preferredDapDeviceId.isNullOrBlank()) remove("preferredDapDeviceId") else put("preferredDapDeviceId", settings.preferredDapDeviceId)
            if (settings.dapTargetStorageId.isNullOrBlank()) remove("dapTargetStorageId") else put("dapTargetStorageId", settings.dapTargetStorageId)
            put("dapTargetRootDir", settings.dapTargetRootDir)
            put("dapCustomRoots", JSONArray(settings.dapCustomRoots))
            put("autoSyncDownloadsToDap", settings.autoSyncDownloadsToDap)
            put("autoFetchOnlineCovers", settings.autoFetchOnlineCovers)
            put("mediaKeysEnabled", settings.mediaKeysEnabled)
            put("closeToBackground", settings.closeToBackground)
            put("pureBlackTheme", settings.pureBlackTheme)
            put("bottomThumbMode", settings.bottomThumbMode)
            put("splitDeckMode", settings.splitDeckMode)
            put("zeroImageTrackMode", settings.zeroImageTrackMode)
            put("peakMeterEnabled", settings.peakMeterEnabled)
            put("quickNowPlayingDelete", settings.quickNowPlayingDelete)
            if (settings.preferredStorageRoot.isNullOrBlank()) {
                remove("preferredStorageRoot")
            } else {
                put("preferredStorageRoot", settings.preferredStorageRoot)
            }
            put("usbHwVolumeGuardEnabled", settings.usbHwVolumeGuardEnabled)
            put(
                "usbHwVolumeSafeCeilingDb",
                settings.usbHwVolumeSafeCeilingDb.coerceIn(-60f, 0f).toDouble(),
            )
        }
    }

    fun serializeAppSettings(settings: AppSettings): JSONObject = toJson(settings)

    fun parseAppUpdateCheckResult(raw: String): AppUpdateCheckResult =
        parseAppUpdateCheckResult(JSONObject(raw))

    fun parseAppUpdateCheckResult(obj: JSONObject): AppUpdateCheckResult = AppUpdateCheckResult(
        currentVersion = obj.optString("currentVersion", "1.0.0"),
        latestVersion = obj.optString("latestVersion", "1.0.0"),
        hasUpdate = obj.optBoolean("hasUpdate", false),
        assetName = obj.optStringOrNull("assetName"),
        assetSize = obj.optLong("assetSize", 0L),
        downloadUrl = obj.optStringOrNull("downloadUrl"),
        expectedSha256 = obj.optStringOrNull("expectedSha256"),
        releaseUrl = obj.optString("releaseUrl", ""),
        publishedAt = obj.optStringOrNull("publishedAt"),
    )

    fun parseAppUpdateProgress(raw: String): AppUpdateProgressEvent =
        parseAppUpdateProgress(JSONObject(raw))

    fun parseAppUpdateProgress(obj: JSONObject): AppUpdateProgressEvent = AppUpdateProgressEvent(
        stage = obj.optString("stage", "idle"),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        downloadedBytes = obj.optLong("downloadedBytes", 0L),
        totalBytes = obj.optLong("totalBytes", 0L),
        speedBytesPerSec = obj.optLong("speedBytesPerSec", 0L),
        currentVersion = obj.optString("currentVersion", "1.0.0"),
        latestVersion = obj.optStringOrNull("latestVersion"),
        message = obj.optString("message", ""),
        downloadedApkPath = obj.optStringOrNull("downloadedApkPath")
            ?: obj.optStringOrNull("apkPath"),
    )

    fun parseOnlineCoverCandidate(obj: JSONObject): OnlineCoverCandidate = OnlineCoverCandidate(
        id = obj.optString("id", ""),
        source = obj.optString("source", ""),
        title = obj.optString("title", ""),
        artist = obj.optString("artist", ""),
        imageUrl = obj.optString("imageUrl", ""),
        previewUrl = obj.optString("previewUrl", ""),
        width = obj.optInt("width", 0),
        height = obj.optInt("height", 0),
        score = obj.optDouble("score", 0.0).toFloat(),
    )

    fun parseOnlineCoverCandidates(raw: String): List<OnlineCoverCandidate> =
        parseOnlineCoverCandidatesElement(JSONArray(raw))

    fun parseOnlineCoverCandidatesElement(elem: Any?): List<OnlineCoverCandidate> {
        val arr = asJsonArray(elem)
        return List(arr.length()) { i -> parseOnlineCoverCandidate(arr.getJSONObject(i)) }
    }

    fun parseAlbumCoverUpdateResult(raw: String): AlbumCoverUpdateResult =
        parseAlbumCoverUpdateResult(JSONObject(raw))

    fun parseAlbumCoverUpdateResult(obj: JSONObject): AlbumCoverUpdateResult = AlbumCoverUpdateResult(
        albumId = obj.optString("albumId", ""),
        coverPath = obj.optStringOrNull("coverPath"),
        coverUpdatedAt = obj.optLong("coverUpdatedAt", 0L),
        writtenToFolder = obj.optBoolean("writtenToFolder", false),
        embeddedTracksUpdated = obj.optInt("embeddedTracksUpdated", 0),
    )

    fun parseCueSplitPreview(raw: String): CueSplitPreview = parseCueSplitPreview(JSONObject(raw))

    fun parseCueSplitPreview(obj: JSONObject): CueSplitPreview {
        val tracksArr = obj.optJSONArray("tracks")
        return CueSplitPreview(
            cuePath = obj.optString("cuePath", ""),
            audioPath = obj.optString("audioPath", ""),
            albumTitle = obj.optString("albumTitle", ""),
            artist = obj.optString("artist", ""),
            sourceFormat = obj.optString("sourceFormat", ""),
            sampleRate = obj.optInt("sampleRate", 44_100),
            bitDepth = obj.optInt("bitDepth", 16),
            channels = obj.optInt("channels", 2),
            defaultOutputDir = obj.optString("defaultOutputDir", ""),
            tracks = if (tracksArr != null) {
                List(tracksArr.length()) { i ->
                    val t = tracksArr.getJSONObject(i)
                    CueSplitTrackItem(
                        trackNo = t.optInt("trackNo", i + 1),
                        title = t.optString("title", ""),
                        artist = t.optString("artist", ""),
                        startSecs = t.optDouble("startSecs", 0.0),
                        endSecs = t.optDouble("endSecs", 0.0),
                        durationSecs = t.optDouble("durationSecs", 0.0),
                        sectorAligned = t.optBoolean("sectorAligned", true),
                        outputFilename = t.optString("outputFilename", ""),
                    )
                }
            } else {
                emptyList()
            },
        )
    }

    fun parseCueSplitProgress(raw: String): CueSplitProgressEvent =
        parseCueSplitProgress(JSONObject(raw))

    fun parseCueSplitProgress(obj: JSONObject): CueSplitProgressEvent = CueSplitProgressEvent(
        running = obj.optBoolean("running", false),
        cuePath = obj.optString("cuePath", ""),
        currentTrack = obj.optString("currentTrack", ""),
        tracksDone = obj.optInt("tracksDone", 0),
        tracksTotal = obj.optInt("tracksTotal", 0),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        cancelled = obj.optBoolean("cancelled", false),
        message = obj.optString("message", ""),
    )

    fun parseCueSplitResult(raw: String): CueSplitResult = parseCueSplitResult(JSONObject(raw))

    fun parseCueSplitResult(obj: JSONObject): CueSplitResult = CueSplitResult(
        cuePath = obj.optString("cuePath", ""),
        outputDir = obj.optString("outputDir", ""),
        filesWritten = obj.optStringList("filesWritten"),
        tracksSplit = obj.optInt("tracksSplit", 0),
        bytesWritten = obj.optLong("bytesWritten", 0L),
        importedAlbumCount = obj.optInt("importedAlbumCount", 0),
        cancelled = obj.optBoolean("cancelled", false),
    )

    fun parseSacdIsoInfo(raw: String): SacdIsoInfo = parseSacdIsoInfo(JSONObject(raw))

    fun parseSacdIsoInfo(obj: JSONObject): SacdIsoInfo {
        val tracksArr = obj.optJSONArray("tracks")
        return SacdIsoInfo(
            isoPath = obj.optString("isoPath", ""),
            albumTitle = obj.optString("albumTitle", ""),
            artist = obj.optString("artist", ""),
            catalogNumber = obj.optString("catalogNumber", ""),
            year = obj.optIntOrNull("year"),
            sampleRate = obj.optInt("sampleRate", 2_822_400),
            isDstCompressed = obj.optBoolean("isDst", obj.optBoolean("isDstCompressed", false)),
            hasMultichannelArea = obj.optBoolean("hasMultichannelArea", false),
            tracks = if (tracksArr != null) {
                List(tracksArr.length()) { i ->
                    val t = tracksArr.getJSONObject(i)
                    SacdIsoTrackInfo(
                        trackNo = t.optInt("trackNo", i + 1),
                        title = t.optString("title", ""),
                        artist = t.optString("artist", ""),
                        startLsn = t.optLong("startLsn", 0L),
                        lengthLsn = t.optLong("sectorCount", t.optLong("lengthLsn", 0L)),
                        durationSecs = t.optDouble("durationSecs", 0.0),
                        isrc = t.optStringOrNull("isrc"),
                    )
                }
            } else {
                emptyList()
            },
        )
    }

    fun parseSacdExportProgress(raw: String): SacdExportProgressEvent =
        parseSacdExportProgress(JSONObject(raw))

    fun parseSacdExportProgress(obj: JSONObject): SacdExportProgressEvent = SacdExportProgressEvent(
        running = obj.optBoolean("running", false),
        isoPath = obj.optString("isoPath", ""),
        currentTrack = obj.optString("currentTrack", ""),
        tracksDone = obj.optInt("tracksDone", 0),
        tracksTotal = obj.optInt("tracksTotal", 0),
        progress = obj.optDouble("progress", 0.0).let { if (it.isFinite()) it else 0.0 },
        cancelled = obj.optBoolean("cancelled", false),
        message = obj.optString("message", ""),
    )

    fun parseSacdExportResult(raw: String): SacdExportResult = parseSacdExportResult(JSONObject(raw))

    fun parseSacdExportResult(obj: JSONObject): SacdExportResult = SacdExportResult(
        isoPath = obj.optString("isoPath", ""),
        outputDir = obj.optString("outputDir", ""),
        filesWritten = obj.optStringList("filesWritten"),
        tracksExported = obj.optInt("tracksExtracted", obj.optInt("tracksExported", 0)),
        bytesWritten = obj.optLong("bytesWritten", 0L),
        cancelled = obj.optBoolean("cancelled", false),
    )

    fun parseBackupRestoreSummary(raw: String): BackupRestoreSummary =
        parseBackupRestoreSummary(JSONObject(raw))

    fun parseBackupRestoreSummary(obj: JSONObject): BackupRestoreSummary = BackupRestoreSummary(
        restoredFavorites = obj.optInt("restoredFavorites", 0),
        restoredPlaylists = obj.optInt("restoredPlaylists", 0),
        restoredTracksLinked = obj.optInt("restoredTracksLinked", 0),
        settingsRestored = obj.optBoolean("settingsRestored", false),
        restoredPlayStats = obj.optInt("restoredPlayStats", 0),
        restoredHistoryEntries = obj.optInt("restoredHistoryEntries", 0),
    )

    // ------------------------------------------------------------------------
    // Full-Library Dedup parsers (tolerant: every field optional)
    // ------------------------------------------------------------------------

    private fun JSONObject.optFiniteDouble(key: String, fallback: Double = 0.0): Double =
        optDouble(key, fallback).let { if (it.isFinite()) it else fallback }

    private inline fun <T> JSONObject.optObjectList(key: String, parse: (JSONObject) -> T): List<T> {
        val arr = optJSONArray(key) ?: return emptyList()
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val item = arr.optJSONObject(i) ?: continue
                add(parse(item))
            }
        }
    }

    fun parseDedupTrackMember(obj: JSONObject): DedupTrackMember {
        // serde may nest (`track: {...}`) or flatten the LocalTrack fields into the member.
        val track = parseLocalTrack(obj.optJSONObject("track") ?: obj)
        val rawSpec = obj.optString("specLabel", "").trim()
        return DedupTrackMember(
            track = track,
            sizeBytes = obj.optLong("sizeBytes", 0L),
            qualityScore = obj.optLong("qualityScore", 0L),
            recommendedKeep = obj.optBoolean("recommendedKeep", false),
            sharedBacking = obj.optBoolean("sharedBacking", false),
            isLive = obj.optBoolean("isLive", false),
            isNativeMaster = obj.optBoolean("isNativeMaster", false),
            specLabel = rawSpec.ifBlank {
                formatAudioSpecShort(track.sampleRate, track.bitDepth, track.format)
            },
        )
    }

    fun parseDedupTrackGroup(obj: JSONObject): DedupTrackGroup = DedupTrackGroup(
        groupKey = obj.optString("groupKey", ""),
        normalizedTitle = obj.optStringOrNull("normalizedTitle")
            ?: obj.optString("displayTitle", ""),
        normalizedArtist = obj.optStringOrNull("normalizedArtist")
            ?: obj.optString("displayArtist", ""),
        matchKind = obj.optString("matchKind", ""),
        similarity = obj.optFiniteDouble("similarity"),
        recoverableBytes = obj.optLong("recoverableBytes", 0L),
        members = obj.optObjectList("members") { parseDedupTrackMember(it) },
    )

    fun parseDedupAlbumMember(obj: JSONObject): DedupAlbumMember {
        val album = parseLocalAlbum(obj.optJSONObject("album") ?: obj)
        val rawSpec = obj.optString("specLabel", "").trim()
        return DedupAlbumMember(
            album = album,
            sizeBytes = obj.optLongOrNull("sizeBytes") ?: obj.optLong("totalBytes", 0L),
            qualityScore = obj.optLong("qualityScore", 0L),
            recommendedKeep = obj.optBoolean("recommendedKeep", false),
            trackCount = obj.optInt("trackCount", album.trackCount),
            isLive = obj.optBoolean("isLive", false),
            isNativeMaster = obj.optBoolean("isNativeMaster", false),
            specLabel = rawSpec.ifBlank {
                album.formatBadge.ifBlank {
                    formatAudioSpecShort(album.sampleRate, album.bitDepth, album.container)
                }
            },
        )
    }

    fun parseDedupAlbumGroup(obj: JSONObject): DedupAlbumGroup = DedupAlbumGroup(
        groupKey = obj.optString("groupKey", ""),
        normalizedTitle = obj.optStringOrNull("displayTitle")
            ?: obj.optString("normalizedTitle", ""),
        normalizedArtist = obj.optStringOrNull("normalizedArtist")
            ?: obj.optString("artist", ""),
        matchKind = obj.optString("matchKind", ""),
        similarity = obj.optFiniteDouble("similarity"),
        recoverableBytes = obj.optLong("recoverableBytes", 0L),
        editions = obj.optObjectList("editions") { parseDedupAlbumMember(it) },
    )

    fun parseFullLibraryDedupReport(raw: String): FullLibraryDedupReport =
        parseFullLibraryDedupReport(JSONObject(raw))

    fun parseFullLibraryDedupReport(obj: JSONObject): FullLibraryDedupReport = FullLibraryDedupReport(
        scannedTracks = obj.optInt("scannedTracks", 0),
        scannedAlbums = obj.optInt("scannedAlbums", 0),
        includeSimilar = obj.optBoolean("includeSimilar", true),
        preferOriginalDropLive = obj.optBoolean("preferOriginalDropLive", true),
        includeStandaloneLive = obj.optBoolean("includeStandaloneLive", false),
        trackGroups = obj.optObjectList("trackGroups") { parseDedupTrackGroup(it) },
        albumGroups = obj.optObjectList("albumGroups") { parseDedupAlbumGroup(it) },
        trackRecoverableBytes = obj.optLong("trackRecoverableBytes", 0L),
        albumRecoverableBytes = obj.optLong("albumRecoverableBytes", 0L),
        elapsedMs = obj.optLong("elapsedMs", 0L),
    )

    /** Accepts an already-unwrapped envelope element (JSONObject or raw JSON String). */
    fun parseFullLibraryDedupReportElement(elem: Any?): FullLibraryDedupReport? = when (elem) {
        is JSONObject -> parseFullLibraryDedupReport(elem)
        is String -> elem.trim().takeIf { it.startsWith("{") }?.let { parseFullLibraryDedupReport(JSONObject(it)) }
        else -> null
    }

    fun parseDedupScanProgress(raw: String): DedupScanProgressEvent =
        parseDedupScanProgress(JSONObject(raw))

    fun parseDedupScanProgress(obj: JSONObject): DedupScanProgressEvent = DedupScanProgressEvent(
        phase = obj.optStringOrNull("phase") ?: obj.optString("stage", ""),
        done = obj.optInt("done", 0),
        total = obj.optInt("total", 0),
        progress = obj.optFiniteDouble("progress"),
        running = obj.optBoolean("running", false),
        message = obj.optString("message", ""),
    )

    fun parseDedupCleanupResult(raw: String): DedupCleanupResult =
        parseDedupCleanupResult(JSONObject(raw))

    fun parseDedupCleanupResult(obj: JSONObject): DedupCleanupResult = DedupCleanupResult(
        deletedTracks = obj.optInt("deletedTracks", 0),
        deletedAlbums = obj.optInt("deletedAlbums", 0),
        filesDeleted = obj.optInt("filesDeleted", 0),
        freedBytes = obj.optLong("freedBytes", 0L),
        migratedFavorites = obj.optInt("migratedFavorites", 0),
        migratedPlaylistEntries = obj.optInt("migratedPlaylistEntries", 0),
        deletedTrackIds = obj.optStringList("deletedTrackIds"),
        deletedAlbumIds = obj.optStringList("deletedAlbumIds"),
    )

    /** Accepts an already-unwrapped envelope element (JSONObject or raw JSON String). */
    fun parseDedupCleanupResultElement(elem: Any?): DedupCleanupResult? = when (elem) {
        is JSONObject -> parseDedupCleanupResult(elem)
        is String -> elem.trim().takeIf { it.startsWith("{") }?.let { parseDedupCleanupResult(JSONObject(it)) }
        else -> null
    }

    fun toJson(request: DedupCleanupRequest): JSONObject = request.toJson()

    fun parseTrackIntegrityReport(obj: JSONObject): TrackIntegrityReport = TrackIntegrityReport(
        trackId = obj.optString("trackId", ""),
        trackNo = obj.optInt("trackNo", 0),
        title = obj.optString("title", ""),
        filePath = obj.optString("filePath", ""),
        container = obj.optString("container", ""),
        status = obj.optString("status", ""),
        verdict = obj.optString("verdict", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        bitDepth = obj.optInt("bitDepth", 0),
        channels = obj.optInt("channels", 2),
        declaredFrames = obj.optLong("declaredFrames", 0L),
        decodedFrames = obj.optLong("decodedFrames", 0L),
        corruptPackets = obj.optInt("corruptPackets", 0),
        embeddedMd5 = obj.optStringOrNull("embeddedMd5"),
        computedMd5 = obj.optStringOrNull("computedMd5"),
        computedCrc32 = obj.optString("computedCrc32", ""),
        computedCrc32NoNulls = obj.optString("computedCrc32NoNulls", ""),
        expectedRipCrc = obj.optStringOrNull("expectedRipCrc"),
        ripCrcStatus = obj.optString("ripCrcStatus", "none"),
        ripCrcLabel = obj.optString("ripCrcLabel", ""),
        detail = obj.optString("detail", ""),
    )

    fun parseIntegrityProgress(obj: JSONObject): IntegrityProgressEvent = IntegrityProgressEvent(
        albumId = obj.optString("albumId", ""),
        done = obj.optInt("done", 0),
        total = obj.optInt("total", 0),
        currentTrack = obj.optString("currentTrack", ""),
        running = obj.optBoolean("running", false),
    )

    fun parseAlbumIntegrityReport(obj: JSONObject): AlbumIntegrityReport = AlbumIntegrityReport(
        albumId = obj.optString("albumId", ""),
        albumTitle = obj.optString("albumTitle", ""),
        totalTracks = obj.optInt("totalTracks", 0),
        verifiedCount = obj.optInt("verifiedCount", 0),
        cleanDecodeCount = obj.optInt("cleanDecodeCount", 0),
        ripCrcMatchedCount = obj.optInt("ripCrcMatchedCount", 0),
        failedCount = obj.optInt("failedCount", 0),
        cancelled = obj.optBoolean("cancelled", false),
        tracks = obj.optObjectList("tracks") { parseTrackIntegrityReport(it) },
    )

    fun parseSmartCollectionRule(obj: JSONObject): SmartCollectionRule = SmartCollectionRule(
        presetKey = obj.optStringOrNull("presetKey"),
        containers = obj.optStringList("containers"),
        minSampleRate = obj.optInt("minSampleRate", 0),
        includeDsd = obj.optBoolean("includeDsd", false),
        minDr = obj.optInt("minDr", 0),
        composerKeyword = obj.optString("composerKeyword", ""),
        labelKeyword = obj.optString("labelKeyword", ""),
        yearMin = obj.optIntOrNull("yearMin"),
        yearMax = obj.optIntOrNull("yearMax"),
        favoritesOnly = obj.optBoolean("favoritesOnly", false),
        unplayedOnly = obj.optBoolean("unplayedOnly", false),
        sortBy = obj.optString("sortBy", "added_desc"),
        limitAlbums = obj.optInt("limitAlbums", 200),
    )

    fun parseSmartCollectionSummary(obj: JSONObject): SmartCollectionSummary = SmartCollectionSummary(
        id = obj.optString("id", ""),
        name = obj.optString("name", ""),
        subtitle = obj.optString("subtitle", ""),
        builtIn = obj.optBoolean("builtIn", false),
        rules = obj.optJSONObject("rules")?.let(::parseSmartCollectionRule) ?: SmartCollectionRule(),
        matchingAlbums = obj.optInt("matchingAlbums", 0),
        matchingTracks = obj.optInt("matchingTracks", 0),
        updatedAt = obj.optLong("updatedAt", 0L),
    )

    fun parseSmartCollectionList(arr: JSONArray): List<SmartCollectionSummary> =
        (0 until arr.length()).mapNotNull { i ->
            arr.optJSONObject(i)?.let(::parseSmartCollectionSummary)
        }

    fun parsePcRemoteLyrics(obj: JSONObject): PcRemoteLyrics {
        val syncedArr = obj.optJSONArray("syncedLyrics")
        val synced = if (syncedArr != null) {
            (0 until syncedArr.length()).mapNotNull { i ->
                syncedArr.optJSONObject(i)?.let { l ->
                    val tSecs = if (l.has("timeSecs") && !l.isNull("timeSecs")) {
                        l.optFiniteDouble("timeSecs")
                    } else {
                        l.optLong("timeMs", 0L).toDouble() / 1000.0
                    }
                    LyricLine(
                        timeSecs = tSecs,
                        text = l.optString("text", ""),
                    )
                }
            }
        } else {
            emptyList()
        }
        return PcRemoteLyrics(
            trackId = obj.optString("trackId", ""),
            hasLyrics = obj.optBoolean("hasLyrics", synced.isNotEmpty() || !obj.optStringOrNull("plainLyrics").isNullOrBlank()),
            lyricSource = obj.optStringOrNull("lyricSource"),
            lyricOffsetMs = obj.optLong("lyricOffsetMs", 0L),
            syncedLyrics = synced,
            plainLyrics = obj.optStringOrNull("plainLyrics"),
        )
    }

    fun parsePcRemoteBookletManifest(obj: JSONObject): PcRemoteBookletManifest {
        val bkArr = obj.optJSONArray("booklets")
            ?.takeIf { it.length() > 0 }
            ?: obj.optJSONArray("files")
            ?: obj.optJSONArray("booklets")
        val booklets = if (bkArr != null) {
            (0 until bkArr.length()).mapNotNull { i ->
                bkArr.optJSONObject(i)?.let { b ->
                    PcRemoteBookletItem(
                        index = b.optInt("index", i),
                        fileName = b.optString("fileName", "booklet_$i.pdf"),
                        kind = b.optString("kind", "pdf"),
                        mimeType = b.optString("mimeType", "application/pdf"),
                        sizeBytes = b.optLong("sizeBytes", 0L),
                    )
                }
            }
        } else {
            emptyList()
        }
        val logsArr = obj.optJSONArray("ripLogs")
        val logs = if (logsArr != null) parseRipLogList(logsArr) else emptyList()
        return PcRemoteBookletManifest(
            albumId = obj.optString("albumId", ""),
            booklets = booklets,
            ripLogs = logs,
        )
    }

    fun parseEditionDiffSlotReport(obj: JSONObject): EditionDiffSlotReport = EditionDiffSlotReport(
        label = obj.optString("label", ""),
        title = obj.optString("title", ""),
        filePath = obj.optString("filePath", ""),
        format = obj.optString("format", ""),
        sampleRate = obj.optInt("sampleRate", 0),
        channels = obj.optInt("channels", 2),
        containerBitDepth = obj.optInt("containerBitDepth", 0),
        effectiveBitDepth = obj.optInt("effectiveBitDepth", 0),
        isZeroPaddedFakeBitDepth = obj.optBoolean("isZeroPaddedFakeBitDepth", false),
        purityVerdict = obj.optString("purityVerdict", ""),
        purityLabel = obj.optString("purityLabel", ""),
        drValue = obj.optIntOrNull("drValue"),
        peakDbfs = obj.optDoubleOrNull("peakDbfs"),
        rmsDbfs = obj.optDoubleOrNull("rmsDbfs"),
        crestDb = obj.optDoubleOrNull("crestDb"),
        clippedSamples = obj.optLong("clippedSamples", 0L),
        cutoffFreqHz = obj.optIntOrNull("cutoffFreqHz"),
        maxFreqHz = obj.optInt("maxFreqHz", 22_050),
        binsDbfs = obj.optFloatList("binsDbfs"),
    )

    fun parseEditionDiffReport(obj: JSONObject): EditionDiffReport = EditionDiffReport(
        slotA = obj.optJSONObject("slotA")?.let(::parseEditionDiffSlotReport) ?: EditionDiffSlotReport(),
        slotB = obj.optJSONObject("slotB")?.let(::parseEditionDiffSlotReport) ?: EditionDiffSlotReport(),
        sharedMaxFreqHz = obj.optInt("sharedMaxFreqHz", 22_050),
        alignedBinsA = obj.optFloatList("alignedBinsA"),
        alignedBinsB = obj.optFloatList("alignedBinsB"),
        drDelta = obj.optInt("drDelta", 0),
        rmsDeltaDb = obj.optDoubleOrNull("rmsDeltaDb"),
        clipDelta = obj.optLong("clipDelta", 0L),
        summaryVerdict = obj.optString("summaryVerdict", ""),
    )

    fun parseTrackBookmark(obj: JSONObject): TrackBookmark = TrackBookmark(
        id = obj.optString("id", ""),
        trackId = obj.optString("trackId", ""),
        positionSecs = obj.optFiniteDouble("positionSecs"),
        label = obj.optString("label", ""),
        createdAt = obj.optLong("createdAt", 0L),
        updatedAt = obj.optLong("updatedAt", 0L),
    )

    fun parseTrackBookmarkList(arr: JSONArray): List<TrackBookmark> =
        (0 until arr.length()).mapNotNull { i ->
            arr.optJSONObject(i)?.let(::parseTrackBookmark)
        }

    fun parsePcAlbumUploadProgress(obj: JSONObject): PcAlbumUploadProgress = PcAlbumUploadProgress(
        albumId = obj.optString("albumId", ""),
        albumTitle = obj.optString("albumTitle", ""),
        currentFile = obj.optString("currentFile", ""),
        uploadedFiles = obj.optInt("uploadedFiles", 0),
        totalFiles = obj.optInt("totalFiles", 0),
        skippedFiles = obj.optInt("skippedFiles", 0),
        uploadedBytes = obj.optLong("uploadedBytes", 0L),
        totalBytes = obj.optLong("totalBytes", 0L),
        running = obj.optBoolean("running", false),
        cancelled = obj.optBoolean("cancelled", false),
    )

    /**
     * Unpack lock-free `live_stereo_telemetry_packed` (`Long`) into `(active, phaseCorr, crestDb)`.
     */
    fun unpackLiveStereoTelemetry(packed: Long): Triple<Boolean, Float, Float> {
        val active = (packed ushr 63) != 0L
        val phaseMilli = (packed and 0xFFFFL).coerceIn(0L, 2000L).toFloat()
        val crestCenti = ((packed ushr 16) and 0xFFFFL).coerceIn(0L, 4800L).toFloat()
        val phase = ((phaseMilli / 1000f) - 1f).coerceIn(-1f, 1f)
        val crest = (crestCenti / 100f).coerceIn(0f, 48f)
        return Triple(active, phase, crest)
    }
}
