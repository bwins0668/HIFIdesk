package net.cnhifi.hiresdap.ui.components

import android.content.ComponentCallbacks2
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.os.Build
import android.os.Process
import android.util.LruCache
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.isSpecified
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.launch
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.state.removePrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.state.stripPrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.ui.theme.DapColors
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URL
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Unbounded LIFO blocking stack so `ThreadPoolExecutor` pops the newest visible
 * scroll items first, eliminating head-of-line blocking during fast library flings.
 */
private class LifoBlockingDeque : LinkedBlockingDeque<Runnable>() {
    override fun offer(e: Runnable): Boolean = super.offerFirst(e)

    override fun offer(e: Runnable, timeout: Long, unit: TimeUnit): Boolean =
        super.offerFirst(e, timeout, unit)

    override fun add(e: Runnable): Boolean {
        super.addFirst(e)
        return true
    }

    override fun put(e: Runnable) = super.putFirst(e)
}

/**
 * Memory-disciplined cover art cache tuned for Snapdragon 680 + 4GB RAM + Adreno 610:
 * - LIFO `ThreadPoolExecutor` (3 background threads) so newly visible scroll items decode first
 * - `SupervisorJob` + ref-counted in-flight map: one cancelled composable never poisons a shared
 *   `Deferred` with `null` while another composable still awaits it
 * - Single-pass `ImageDecoder` (API 28+) with `setTargetSize` and `BitmapFactory` fallback
 * - Triple persistent disk cache tiers: `thumbs_256` (`RGB_565`, JPEG q86), `thumbs_600` (`ARGB_8888`, JPEG q90),
 *   and `thumbs_1400` (`ARGB_8888`, JPEG q92 for zoomed digital booklets)
 * - Native `audio-cover://<encoded_audio_path>` embedded artwork handler via `MediaMetadataRetriever`
 *   plus pure-Rust fallback (`artwork_extract_embedded`) for `.dsf`/`.dff`/`.wav`/`.aiff`/`.aif`/`.ape`/`.wv`
 * - Bounded 1,024-entry negative cache skipping repeated Binder/JNI IPC for tracks without embedded art
 * - `18 MiB` in-memory `LruCache` with per-source + global generation counters for immediate invalidation
 */
object ThumbDiskCache {
    const val MAX_DISK_CACHE_BYTES: Long = 64L * 1024 * 1024
    const val AUDIO_COVER_SCHEME: String = "audio-cover://"

    private const val THUMB_TARGET_PX = 256
    private const val FULL_STAGE_TARGET_PX = 600
    private const val BOOKLET_TARGET_PX = 1400
    private const val MAX_SOURCE_IMAGE_DIM = 24_576
    private const val MEMORY_CACHE_BYTES = 18 * 1024 * 1024
    private const val MIN_MEMORY_CACHE_BYTES = 8 * 1024 * 1024
    private const val MAX_REMOTE_IMAGE_BYTES = 8 * 1024 * 1024
    private const val MAX_EMBEDDED_COVER_BYTES = 16 * 1024 * 1024
    private const val MAX_NEGATIVE_CACHE_ENTRIES = 1024
    private const val MAX_GENERATION_ENTRIES = 2048
    private const val DISK_TRIM_WRITE_INTERVAL = 64
    private const val THUMB_DIR_NAME = "thumbs_256"
    private const val FULL_STAGE_DIR_NAME = "thumbs_600"
    private const val BOOKLET_DIR_NAME = "thumbs_1400"
    private const val LEGACY_THUMB_DIR_NAME = "thumbs_240"
    private const val THUMB_JPEG_QUALITY = 86
    private const val FULL_STAGE_JPEG_QUALITY = 90
    private const val BOOKLET_JPEG_QUALITY = 92
    private const val STALE_TMP_MAX_AGE_MS = 5 * 60_000L
    private const val HTTP_CONNECT_TIMEOUT_MS = 8_000
    private const val HTTP_READ_TIMEOUT_MS = 12_000
    private const val MAX_HTTP_REDIRECTS = 4
    private const val DECODE_THREADS = 3
    private const val DEFAULT_HTTP_USER_AGENT =
        "Mozilla/5.0 (Linux; Android 13; DAP) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36"
    private const val CNHIFI_REFERER = "https://hr.cnhifi.net/"

    private val RUST_DIRECT_COVER_EXTENSIONS = setOf(
        "dsf", "dff", "wav", "aiff", "aif", "ape", "wv",
    )

    private data class DiskThumbEntry(
        val file: File,
        val bytes: Long,
        val lastModified: Long,
    )

    private class InFlightRequest(
        val key: String,
        val source: String,
        val generation: Long,
        val deferred: CompletableDeferred<Bitmap?> = CompletableDeferred(),
        val refCount: AtomicInteger = AtomicInteger(1),
        val cancelled: AtomicBoolean = AtomicBoolean(false),
        @Volatile var taskRunnable: Runnable? = null,
    )

    @Volatile
    private var knownCacheDir: File? = null

    @Volatile
    private var pinnedCoverSource: String? = null

    private val quotaTrimScheduled = AtomicBoolean(false)
    private val quotaTrimRunning = AtomicBoolean(false)
    private val diskWriteCounter = AtomicInteger(0)
    private val threadCounter = AtomicInteger(0)
    private val globalGeneration = AtomicLong(0L)
    private val sourceGenLock = Any()
    private val sourceGenerations = object : LinkedHashMap<String, Long>(64, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Long>?): Boolean =
            size > MAX_GENERATION_ENTRIES
    }
    private val negativeCacheLock = Any()
    private val negativeCache = object : LinkedHashMap<String, Long>(64, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Long>?): Boolean =
            size > MAX_NEGATIVE_CACHE_ENTRIES
    }

    private val _invalidationEvents = MutableSharedFlow<String>(
        extraBufferCapacity = 64,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    internal val invalidationEvents: SharedFlow<String>
        get() = _invalidationEvents

    private val decodeQueue = LifoBlockingDeque()

    private val decodeExecutor: ThreadPoolExecutor = ThreadPoolExecutor(
        DECODE_THREADS,
        DECODE_THREADS,
        30L,
        TimeUnit.SECONDS,
        decodeQueue,
    ) { runnable ->
        Thread({
            runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_BACKGROUND) }
            runnable.run()
        }, "hires-thumb-lifo-${threadCounter.incrementAndGet()}").apply {
            isDaemon = true
        }
    }.apply {
        allowCoreThreadTimeOut(true)
    }

    private val cacheSupervisorJob = SupervisorJob()
    private val cacheSupervisorScope = CoroutineScope(
        cacheSupervisorJob + decodeExecutor.asCoroutineDispatcher(),
    )

    private val memoryCacheMaxBytes: Int = run {
        val maxHeap = Runtime.getRuntime().maxMemory().coerceAtLeast(64L * 1024L * 1024L)
        (maxHeap / 10L).toInt().coerceIn(MIN_MEMORY_CACHE_BYTES, MEMORY_CACHE_BYTES)
    }

    private val memoryCache = object : LruCache<String, Bitmap>(memoryCacheMaxBytes) {
        override fun sizeOf(key: String, value: Bitmap): Int =
            if (value.isRecycled) 1 else value.allocationByteCount.coerceAtLeast(1)
    }

    private val inFlightLock = Any()
    private val inFlight = ConcurrentHashMap<String, InFlightRequest>()

    fun init(context: Context) {
        runCatching {
            val appCtx = context.applicationContext
            knownCacheDir = appCtx.cacheDir
            ensureTierDir(appCtx.cacheDir, THUMB_DIR_NAME)
            ensureTierDir(appCtx.cacheDir, FULL_STAGE_DIR_NAME)
            ensureTierDir(appCtx.cacheDir, BOOKLET_DIR_NAME)
            if (quotaTrimScheduled.compareAndSet(false, true)) {
                scheduleDiskQuotaTrim(appCtx.cacheDir)
            }
        }
    }

    fun currentGeneration(): Long = globalGeneration.get()

    fun setPinnedCoverSource(pathOrUrl: String?) {
        pinnedCoverSource = normalizeSource(pathOrUrl)
    }

    internal fun computeUiHiddenTargetBytes(maxBytes: Int): Int =
        (maxBytes / 4).coerceAtLeast(2 * 1024 * 1024)

    private fun getSourceGeneration(normalizedSource: String): Long =
        synchronized(sourceGenLock) { sourceGenerations[normalizedSource] ?: 0L }

    private fun incrementSourceGeneration(normalizedSource: String): Long =
        synchronized(sourceGenLock) {
            val next = (sourceGenerations[normalizedSource] ?: 0L) + 1L
            sourceGenerations[normalizedSource] = next
            next
        }

    private fun isNegativeCached(key: String): Boolean =
        synchronized(negativeCacheLock) { negativeCache.containsKey(key) }

    fun getGeneration(pathOrUrl: String?): Long {
        val normalized = normalizeSource(pathOrUrl) ?: return globalGeneration.get()
        return getSourceGeneration(normalized)
    }

    fun isAudioCoverUri(source: String?): Boolean {
        val trimmed = source?.trim().orEmpty()
        return trimmed.startsWith(AUDIO_COVER_SCHEME, ignoreCase = true)
    }

    /**
     * Parses `audio-cover://<encoded_audio_path>` without converting `+` to spaces.
     * Supports both percent-encoded paths (`audio-cover://%2Fstorage%2F...`) and raw
     * triple-slash paths (`audio-cover:///storage/...`).
     */
    fun parseAudioCoverPath(uri: String): String? {
        val trimmed = uri.trim()
        val payload = trimmed.stripPrefixIgnoreCaseSafe(AUDIO_COVER_SCHEME) ?: return null
        if (payload.isEmpty()) return null

        val queryIdx = payload.indexOf('?')
        val queryAfter = if (queryIdx >= 0) payload.substring(queryIdx + 1) else ""
        val rawBody = when {
            payload.stripPrefixIgnoreCaseSafe("path=") != null ->
                payload.stripPrefixIgnoreCaseSafe("path=")!!
            queryIdx >= 0 && queryAfter.stripPrefixIgnoreCaseSafe("path=") != null -> {
                val afterPath = queryAfter.stripPrefixIgnoreCaseSafe("path=")!!
                val ampIdx = afterPath.indexOf('&')
                if (ampIdx >= 0) afterPath.substring(0, ampIdx) else afterPath
            }
            else -> payload
        }

        val decoded = if (rawBody.indexOf('%') >= 0) {
            runCatching { Uri.decode(rawBody) }.getOrDefault(rawBody)
        } else {
            rawBody
        }.trim()

        if (decoded.isEmpty()) return null
        return if (decoded.startsWith('/')) decoded else "/$decoded"
    }

    fun getMemoryCached(
        pathOrUrl: String?,
        isFullStage: Boolean,
        cacheBust: Long = 0L,
        isBookletPage: Boolean = false,
    ): Bitmap? {
        val normalized = normalizeSource(pathOrUrl) ?: return null
        val sourceGen = getSourceGeneration(normalized)
        val memKey = buildMemoryKey(normalized, isFullStage, isBookletPage, cacheBust, sourceGen)
        val cached = memoryCache.get(memKey) ?: return null
        if (cached.isRecycled) {
            memoryCache.remove(memKey)
            return null
        }
        return cached
    }

    suspend fun loadBitmap(
        context: Context,
        pathOrUrl: String?,
        isFullStage: Boolean = false,
        cacheBust: Long = 0L,
        isBookletPage: Boolean = false,
    ): Bitmap? {
        val appCtx = context.applicationContext
        if (knownCacheDir == null) {
            knownCacheDir = appCtx.cacheDir
        }
        val normalized = normalizeSource(pathOrUrl) ?: return null
        val requestGen = getSourceGeneration(normalized)
        val memKey = buildMemoryKey(normalized, isFullStage, isBookletPage, cacheBust, requestGen)

        memoryCache.get(memKey)?.let { cached ->
            if (!cached.isRecycled) return cached
            memoryCache.remove(memKey)
        }

        val req = acquireInFlight(
            appContext = appCtx,
            memKey = memKey,
            normalizedSource = normalized,
            isFullStage = isFullStage,
            isBookletPage = isBookletPage,
            cacheBust = cacheBust,
            requestGen = requestGen,
        )

        return try {
            req.deferred.await()?.takeIf { !it.isRecycled }
        } catch (ce: CancellationException) {
            releaseInFlightOnCancel(req)
            throw ce
        }
    }

    private fun invalidateMemoryAndInFlight(normalized: String) {
        globalGeneration.incrementAndGet()
        incrementSourceGeneration(normalized)

        val negPrefix = "$normalized|"
        synchronized(negativeCacheLock) {
            val it = negativeCache.entries.iterator()
            while (it.hasNext()) {
                if (it.next().key.startsWith(negPrefix)) {
                    it.remove()
                }
            }
        }

        memoryCache.snapshot().keys
            .filter { matchesMemoryKeySource(it, normalized) }
            .forEach { memoryCache.remove(it) }

        synchronized(inFlightLock) {
            val staleKeys = inFlight.entries
                .filter { it.value.source == normalized || matchesMemoryKeySource(it.key, normalized) }
                .map { it.key }
            for (key in staleKeys) {
                val removed = inFlight.remove(key) ?: continue
                removed.cancelled.set(true)
                removed.taskRunnable?.let { decodeExecutor.remove(it) }
                // Complete with null instead of cancelling with CancellationException so
                // surviving AlbumThumbImage LaunchedEffects do not terminate before reloading.
                if (!removed.deferred.isCompleted) {
                    removed.deferred.complete(null)
                }
            }
        }
        _invalidationEvents.tryEmit(normalized)
    }

    fun invalidate(pathOrUrl: String?, context: Context? = null) {
        val normalized = normalizeSource(pathOrUrl) ?: return
        invalidateMemoryAndInFlight(normalized)

        val baseCacheDir = context?.applicationContext?.cacheDir ?: knownCacheDir
        if (baseCacheDir != null) {
            cacheSupervisorScope.launch {
                runCatching { deleteCachedThumbFiles(baseCacheDir, normalized) }
            }
        }
    }

    fun invalidateAll(sources: Iterable<String>, context: Context? = null) {
        val seen = LinkedHashSet<String>()
        for (raw in sources) {
            val normalized = normalizeSource(raw) ?: continue
            if (seen.add(normalized)) {
                invalidateMemoryAndInFlight(normalized)
            }
        }
        if (seen.isEmpty()) return
        val baseCacheDir = context?.applicationContext?.cacheDir ?: knownCacheDir
        if (baseCacheDir != null) {
            val targets = seen.toList()
            cacheSupervisorScope.launch {
                for (normalized in targets) {
                    runCatching { deleteCachedThumbFiles(baseCacheDir, normalized) }
                }
            }
        }
    }

    fun invalidateAll(context: Context? = null) {
        globalGeneration.incrementAndGet()
        synchronized(sourceGenLock) { sourceGenerations.clear() }
        synchronized(negativeCacheLock) { negativeCache.clear() }
        memoryCache.evictAll()

        synchronized(inFlightLock) {
            for (req in inFlight.values) {
                req.cancelled.set(true)
                req.taskRunnable?.let { decodeExecutor.remove(it) }
                if (!req.deferred.isCompleted) {
                    req.deferred.complete(null)
                }
            }
            inFlight.clear()
        }

        val baseCacheDir = context?.applicationContext?.cacheDir ?: knownCacheDir
        if (baseCacheDir != null) {
            cacheSupervisorScope.launch {
                val tiers = listOf(
                    THUMB_DIR_NAME,
                    FULL_STAGE_DIR_NAME,
                    BOOKLET_DIR_NAME,
                    LEGACY_THUMB_DIR_NAME,
                )
                for (name in tiers) {
                    val dir = File(baseCacheDir, name)
                    if (dir.exists() && dir.isDirectory) {
                        runCatching {
                            dir.listFiles()?.forEach { file ->
                                if (file.isFile) runCatching { file.delete() }
                            }
                        }
                    }
                }
            }
        }
    }

    private fun touchPinnedCoverEntries() {
        val pinned = pinnedCoverSource ?: return
        for (k in memoryCache.snapshot().keys) {
            if (matchesMemoryKeySource(k, pinned)) {
                memoryCache.get(k)
            }
        }
    }

    @Suppress("DEPRECATION")
    fun trimMemory(level: Int) {
        when {
            level >= ComponentCallbacks2.TRIM_MEMORY_MODERATE -> memoryCache.evictAll()
            level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL ||
                level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND -> {
                touchPinnedCoverEntries()
                memoryCache.trimToSize((memoryCacheMaxBytes / 5).coerceAtLeast(2 * 1024 * 1024))
            }
            level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW -> {
                touchPinnedCoverEntries()
                memoryCache.trimToSize((memoryCacheMaxBytes / 3).coerceAtLeast(4 * 1024 * 1024))
            }
            level == ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN -> {
                touchPinnedCoverEntries()
                memoryCache.trimToSize(computeUiHiddenTargetBytes(memoryCacheMaxBytes))
            }
            level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE ->
                memoryCache.trimToSize((memoryCacheMaxBytes * 2 / 3).coerceAtLeast(6 * 1024 * 1024))
        }
    }

    fun clearMemoryCache() {
        memoryCache.evictAll()
    }

    private fun acquireInFlight(
        appContext: Context,
        memKey: String,
        normalizedSource: String,
        isFullStage: Boolean,
        isBookletPage: Boolean,
        cacheBust: Long,
        requestGen: Long,
    ): InFlightRequest {
        synchronized(inFlightLock) {
            val existing = inFlight[memKey]
            if (existing != null && !existing.cancelled.get() && existing.generation == requestGen && !existing.deferred.isCompleted) {
                existing.refCount.incrementAndGet()
                return existing
            }

            val req = InFlightRequest(
                key = memKey,
                source = normalizedSource,
                generation = requestGen,
            )
            val runnable = Runnable {
                runDecodeTask(
                    appContext = appContext,
                    req = req,
                    isFullStage = isFullStage,
                    isBookletPage = isBookletPage,
                    cacheBust = cacheBust,
                )
            }
            req.taskRunnable = runnable
            inFlight[memKey] = req

            try {
                decodeExecutor.execute(runnable)
            } catch (_: RejectedExecutionException) {
                inFlight.remove(memKey, req)
                req.deferred.complete(null)
            }
            return req
        }
    }

    private fun releaseInFlightOnCancel(req: InFlightRequest) {
        synchronized(inFlightLock) {
            if (req.deferred.isCompleted) return
            val remaining = req.refCount.decrementAndGet()
            if (remaining <= 0) {
                req.cancelled.set(true)
                inFlight.remove(req.key, req)
                req.taskRunnable?.let { decodeExecutor.remove(it) }
                req.deferred.cancel(CancellationException("All waiters left composition for ${req.key}"))
            }
        }
    }

    private fun runDecodeTask(
        appContext: Context,
        req: InFlightRequest,
        isFullStage: Boolean,
        isBookletPage: Boolean,
        cacheBust: Long,
    ) {
        if (req.cancelled.get()) {
            synchronized(inFlightLock) { inFlight.remove(req.key, req) }
            if (!req.deferred.isCompleted) {
                req.deferred.cancel(CancellationException("Cancelled before decode started"))
            }
            return
        }

        try {
            val loaded = decodeAndCache(
                appContext = appContext,
                source = req.source,
                isFullStage = isFullStage,
                isBookletPage = isBookletPage,
                cacheBust = cacheBust,
                sourceGeneration = req.generation,
                cancelled = req.cancelled,
            )

            val latestGen = getSourceGeneration(req.source)
            val stillValid = !req.cancelled.get() && latestGen == req.generation

            if (stillValid && loaded != null && !loaded.isRecycled) {
                memoryCache.put(req.key, loaded)
            }

            if (!req.deferred.isCompleted) {
                if (req.cancelled.get()) {
                    req.deferred.cancel(CancellationException("Decode cancelled"))
                } else {
                    req.deferred.complete(if (stillValid) loaded else null)
                }
            }
        } catch (ce: CancellationException) {
            if (!req.deferred.isCompleted) {
                req.deferred.cancel(ce)
            }
        } catch (_: Throwable) {
            if (!req.deferred.isCompleted) {
                req.deferred.complete(null)
            }
        } finally {
            synchronized(inFlightLock) {
                inFlight.remove(req.key, req)
            }
        }
    }

    private fun normalizeSource(raw: String?): String? {
        val trimmed = raw?.trim().orEmpty()
        if (trimmed.isEmpty()) return null
        return trimmed.removePrefixIgnoreCaseSafe("file://")
    }

    private fun buildMemoryKey(
        source: String,
        isFullStage: Boolean,
        isBookletPage: Boolean,
        cacheBust: Long,
        sourceGeneration: Long,
    ): String {
        val tier = when {
            isBookletPage -> "book1400"
            isFullStage -> "full600"
            else -> "t256"
        }
        return "$tier|$sourceGeneration|$cacheBust|$source"
    }

    private fun buildNegativeKey(source: String, versionTag: Long): String =
        "$source|$versionTag"

    private fun recordNegativeCache(key: String) {
        val now = System.currentTimeMillis()
        synchronized(negativeCacheLock) {
            negativeCache[key] = now
        }
    }

    private fun matchesMemoryKeySource(key: String, normalizedSource: String): Boolean {
        val s1 = key.indexOf('|')
        if (s1 >= 0) {
            val s2 = key.indexOf('|', s1 + 1)
            if (s2 >= 0) {
                val s3 = key.indexOf('|', s2 + 1)
                if (s3 >= 0 && s3 + 1 <= key.length) {
                    if (key.substring(s3 + 1) == normalizedSource) return true
                }
                if (s2 + 1 <= key.length && key.substring(s2 + 1) == normalizedSource) return true
            }
        }
        return key.endsWith("|$normalizedSource")
    }

    private fun ensureTierDir(baseCacheDir: File, dirName: String): File {
        val dir = File(baseCacheDir, dirName)
        if (!dir.exists()) {
            dir.mkdirs()
        }
        return dir
    }

    private fun sourcePrefixHash(source: String): String =
        sha256Hex(source).substring(0, 24)

    private fun thumbFileFor(
        appContext: Context,
        source: String,
        isFullStage: Boolean,
        isBookletPage: Boolean,
        versionTag: Long,
    ): File {
        val dirName = when {
            isBookletPage -> BOOKLET_DIR_NAME
            isFullStage -> FULL_STAGE_DIR_NAME
            else -> THUMB_DIR_NAME
        }
        val prefix = sourcePrefixHash(source)
        val tagHex = java.lang.Long.toUnsignedString(versionTag, 16)
        return File(ensureTierDir(appContext.cacheDir, dirName), "${prefix}_${tagHex}.jpg")
    }

    private fun deleteCachedThumbFiles(baseCacheDir: File, normalizedSource: String) {
        val prefix = sourcePrefixHash(normalizedSource)
        val legacyZeroName = "${sha256Hex("0|$normalizedSource").substring(0, 32)}.jpg"
        val legacyMtimeName = if (!isAudioCoverUri(normalizedSource) &&
            !normalizedSource.startsWith("http://", ignoreCase = true) &&
            !normalizedSource.startsWith("https://", ignoreCase = true)
        ) {
            val localFile = File(normalizedSource)
            if (localFile.exists()) {
                "${sha256Hex("${localFile.lastModified()}|$normalizedSource").substring(0, 32)}.jpg"
            } else {
                null
            }
        } else {
            null
        }

        val candidateDirs = LinkedHashMap<String, File>(5)
        for (dirName in arrayOf(THUMB_DIR_NAME, FULL_STAGE_DIR_NAME, BOOKLET_DIR_NAME, LEGACY_THUMB_DIR_NAME)) {
            val dir = File(baseCacheDir, dirName)
            candidateDirs[dir.absolutePath] = dir
        }
        runCatching {
            baseCacheDir.listFiles()?.forEach { child ->
                if (child.isDirectory && child.name.startsWith("thumbs_")) {
                    candidateDirs[child.absolutePath] = child
                }
            }
        }

        for (dir in candidateDirs.values) {
            if (!dir.exists() || !dir.isDirectory) continue
            runCatching {
                dir.listFiles()?.forEach { entry ->
                    val name = entry.name
                    if (name.startsWith(prefix) ||
                        name == legacyZeroName ||
                        (legacyMtimeName != null && name == legacyMtimeName)
                    ) {
                        runCatching { entry.delete() }
                    }
                }
            }
        }
    }

    private fun scheduleDiskQuotaTrim(baseCacheDir: File) {
        if (!quotaTrimRunning.compareAndSet(false, true)) return
        cacheSupervisorScope.launch {
            try {
                runCatching { trimDiskCacheToQuota(baseCacheDir) }
            } finally {
                quotaTrimRunning.set(false)
            }
        }
    }

    private fun trimDiskCacheToQuota(baseCacheDir: File) {
        val now = System.currentTimeMillis()
        val tierDirs = listOf(
            File(baseCacheDir, THUMB_DIR_NAME),
            File(baseCacheDir, FULL_STAGE_DIR_NAME),
            File(baseCacheDir, BOOKLET_DIR_NAME),
            File(baseCacheDir, LEGACY_THUMB_DIR_NAME),
        )

        val entries = ArrayList<DiskThumbEntry>(256)
        var totalBytes = 0L

        for (dir in tierDirs) {
            if (!dir.exists() || !dir.isDirectory) continue
            val files = dir.listFiles() ?: continue
            for (file in files) {
                if (!file.isFile) continue
                val name = file.name
                if (name.endsWith(".tmp", ignoreCase = true)) {
                    if (now - file.lastModified() > STALE_TMP_MAX_AGE_MS) {
                        runCatching { file.delete() }
                    }
                    continue
                }
                if (name.endsWith(".jpg", ignoreCase = true)) {
                    val len = file.length().coerceAtLeast(0L)
                    totalBytes += len
                    entries.add(
                        DiskThumbEntry(
                            file = file,
                            bytes = len,
                            lastModified = file.lastModified(),
                        ),
                    )
                }
            }
        }

        if (totalBytes <= MAX_DISK_CACHE_BYTES) return

        entries.sortBy { it.lastModified }
        for (entry in entries) {
            if (totalBytes <= MAX_DISK_CACHE_BYTES) break
            val deleted = runCatching { entry.file.delete() }.getOrDefault(false)
            if (deleted || !entry.file.exists()) {
                totalBytes = (totalBytes - entry.bytes).coerceAtLeast(0L)
            }
        }
    }

    private fun decodeAndCache(
        appContext: Context,
        source: String,
        isFullStage: Boolean,
        isBookletPage: Boolean,
        cacheBust: Long,
        sourceGeneration: Long,
        cancelled: AtomicBoolean,
    ): Bitmap? {
        val targetPx = when {
            isBookletPage -> BOOKLET_TARGET_PX
            isFullStage -> FULL_STAGE_TARGET_PX
            else -> THUMB_TARGET_PX
        }
        val config = if (isFullStage || isBookletPage) Bitmap.Config.ARGB_8888 else Bitmap.Config.RGB_565
        val jpegQuality = when {
            isBookletPage -> BOOKLET_JPEG_QUALITY
            isFullStage -> FULL_STAGE_JPEG_QUALITY
            else -> THUMB_JPEG_QUALITY
        }
        val isHttp = source.startsWith("http://", ignoreCase = true) ||
            source.startsWith("https://", ignoreCase = true)
        val isAudioCover = isAudioCoverUri(source)

        val versionTag = when {
            isAudioCover -> {
                val audioPath = parseAudioCoverPath(source) ?: return null
                val audioFile = File(audioPath)
                if (!audioFile.exists() || !audioFile.isFile) return null
                cacheBust xor sourceGeneration xor audioFile.lastModified() xor audioFile.length()
            }
            isHttp -> cacheBust xor sourceGeneration
            else -> {
                val localFile = File(source)
                if (!localFile.exists() || !localFile.isFile) return null
                cacheBust xor sourceGeneration xor localFile.lastModified()
            }
        }

        val negKey = if (isAudioCover) buildNegativeKey(source, versionTag) else null
        if (negKey != null && isNegativeCached(negKey)) {
            return null
        }

        val diskFile = thumbFileFor(
            appContext = appContext,
            source = source,
            isFullStage = isFullStage,
            isBookletPage = isBookletPage,
            versionTag = versionTag,
        )

        if (diskFile.exists() && diskFile.length() > 64L) {
            decodeFileSinglePass(diskFile, targetPx, config)?.let { return it }
        }

        if (cancelled.get()) return null

        val decoded = when {
            isAudioCover -> {
                val audioPath = parseAudioCoverPath(source) ?: return null
                val embeddedBytes = extractEmbeddedAudioCoverBytes(audioPath)
                if (embeddedBytes == null) {
                    if (negKey != null &&
                        !cancelled.get() &&
                        (!NativeBridge.isNativeLoaded() || NativeBridge.isInitialized())
                    ) {
                        recordNegativeCache(negKey)
                    }
                    return null
                }
                if (cancelled.get()) return null
                val bmp = decodeBytesSinglePass(embeddedBytes, targetPx, config)
                if (bmp == null && negKey != null && !cancelled.get()) {
                    recordNegativeCache(negKey)
                }
                bmp
            }
            isHttp -> {
                val bytes = downloadBoundedBytes(source, cancelled) ?: return null
                if (cancelled.get()) return null
                decodeBytesSinglePass(bytes, targetPx, config)
            }
            else -> {
                decodeFileSinglePass(File(source), targetPx, config)
            }
        } ?: return null

        if (!cancelled.get() && !decoded.isRecycled && getSourceGeneration(source) == sourceGeneration) {
            persistThumbAtomic(decoded, diskFile, jpegQuality)
        }
        return decoded.takeIf { !it.isRecycled }
    }

    private fun extractEmbeddedAudioCoverBytes(audioPath: String): ByteArray? {
        val file = File(audioPath)
        if (!file.exists() || !file.isFile) return null
        val ext = file.extension.lowercase(Locale.US)
        if (ext !in RUST_DIRECT_COVER_EXTENSIONS) {
            var retriever: MediaMetadataRetriever? = null
            val mmrBytes = try {
                retriever = MediaMetadataRetriever()
                retriever.setDataSource(file.absolutePath)
                retriever.embeddedPicture?.takeIf {
                    it.isNotEmpty() && it.size <= MAX_EMBEDDED_COVER_BYTES
                }
            } catch (_: Throwable) {
                null
            } finally {
                runCatching {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        retriever?.close()
                    } else {
                        retriever?.release()
                    }
                }
            }
            if (mmrBytes != null) return mmrBytes
        }
        return extractEmbeddedCoverViaRust(file.absolutePath)
    }

    private fun extractEmbeddedCoverViaRust(audioPath: String): ByteArray? {
        if (!NativeBridge.isNativeLoaded() || !NativeBridge.isInitialized()) return null
        return runCatching {
            val payload = JSONObject().put("filePath", audioPath).toString()
            val raw = NativeBridge.invokeSafe("artwork_extract_embedded", payload)
            val root = JSONObject(raw)
            if (!root.optBoolean("ok", false)) return null
            val data = root.optJSONObject("data") ?: return null
            if (data.isNull("coverPath")) return null
            val coverPath = data.optString("coverPath", "").trim()
            if (coverPath.isEmpty()) return null
            val coverFile = File(coverPath)
            if (!coverFile.exists() || !coverFile.isFile) return null
            readBoundedFileBytes(coverFile, MAX_EMBEDDED_COVER_BYTES)
        }.getOrNull()
    }

    private fun readBoundedFileBytes(file: File, maxBytes: Int): ByteArray? {
        val len = file.length()
        if (len <= 0L || len > maxBytes.toLong()) return null
        return runCatching {
            file.inputStream().use { input ->
                val out = ByteArrayOutputStream(len.toInt().coerceAtMost(256 * 1024))
                val buf = ByteArray(16 * 1024)
                var total = 0
                while (true) {
                    val read = input.read(buf)
                    if (read <= 0) break
                    total += read
                    if (total > maxBytes) return null
                    out.write(buf, 0, read)
                }
                if (total == 0) null else out.toByteArray()
            }
        }.getOrNull()
    }

    private fun decodeFileSinglePass(
        file: File,
        targetPx: Int,
        config: Bitmap.Config,
    ): Bitmap? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            decodeWithImageDecoder(
                source = ImageDecoder.createSource(file),
                targetPx = targetPx,
                targetConfig = config,
            )?.let { return it }
        }
        return decodeFileTwoPass(file, targetPx, config)
    }

    private fun decodeBytesSinglePass(
        bytes: ByteArray,
        targetPx: Int,
        config: Bitmap.Config,
    ): Bitmap? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            decodeWithImageDecoder(
                source = ImageDecoder.createSource(ByteBuffer.wrap(bytes)),
                targetPx = targetPx,
                targetConfig = config,
            )?.let { return it }
        }
        return decodeBytesTwoPass(bytes, targetPx, config)
    }

    private fun decodeWithImageDecoder(
        source: ImageDecoder.Source,
        targetPx: Int,
        targetConfig: Bitmap.Config,
    ): Bitmap? {
        return runCatching {
            val decoded = ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                decoder.isMutableRequired = false
                val w = info.size.width
                val h = info.size.height
                val maxDim = max(w, h)
                if (w <= 0 || h <= 0 || maxDim > MAX_SOURCE_IMAGE_DIM) {
                    throw IllegalArgumentException("Invalid image dimensions: ${w}x$h")
                }
                if (maxDim > targetPx) {
                    val scale = targetPx.toFloat() / maxDim.toFloat()
                    val dstW = (w * scale).roundToInt().coerceAtLeast(1)
                    val dstH = (h * scale).roundToInt().coerceAtLeast(1)
                    decoder.setTargetSize(dstW, dstH)
                }
                decoder.memorySizePolicy = if (targetConfig == Bitmap.Config.RGB_565) {
                    ImageDecoder.MEMORY_POLICY_LOW_RAM
                } else {
                    ImageDecoder.MEMORY_POLICY_DEFAULT
                }
            }
            ensureBitmapConfig(decoded, targetConfig)
        }.getOrNull()
    }

    private fun decodeFileTwoPass(file: File, targetPx: Int, config: Bitmap.Config): Bitmap? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.absolutePath, bounds)
        if (bounds.outWidth <= 0 ||
            bounds.outHeight <= 0 ||
            max(bounds.outWidth, bounds.outHeight) > MAX_SOURCE_IMAGE_DIM
        ) {
            return null
        }

        val decodeOpts = BitmapFactory.Options().apply {
            inJustDecodeBounds = false
            inSampleSize = computeInSampleSize(bounds.outWidth, bounds.outHeight, targetPx)
            inPreferredConfig = config
        }
        val raw = BitmapFactory.decodeFile(file.absolutePath, decodeOpts) ?: return null
        return finalizeBitmap(raw, targetPx, config)
    }

    private fun decodeBytesTwoPass(bytes: ByteArray, targetPx: Int, config: Bitmap.Config): Bitmap? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        if (bounds.outWidth <= 0 ||
            bounds.outHeight <= 0 ||
            max(bounds.outWidth, bounds.outHeight) > MAX_SOURCE_IMAGE_DIM
        ) {
            return null
        }

        val decodeOpts = BitmapFactory.Options().apply {
            inJustDecodeBounds = false
            inSampleSize = computeInSampleSize(bounds.outWidth, bounds.outHeight, targetPx)
            inPreferredConfig = config
        }
        val raw = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, decodeOpts) ?: return null
        return finalizeBitmap(raw, targetPx, config)
    }

    private fun computeInSampleSize(width: Int, height: Int, targetPx: Int): Int {
        val safeTarget = targetPx.coerceAtLeast(1)
        val maxDim = max(width, height)
        var sampleSize = 1
        while (sampleSize <= Int.MAX_VALUE / 2 && (maxDim / (sampleSize * 2)) >= safeTarget) {
            sampleSize *= 2
        }
        return sampleSize.coerceAtLeast(1)
    }

    private fun finalizeBitmap(raw: Bitmap, targetPx: Int, targetConfig: Bitmap.Config): Bitmap? {
        if (raw.isRecycled) return null
        val maxDim = max(raw.width, raw.height)
        val scaled = if (maxDim > targetPx) {
            val scale = targetPx.toFloat() / maxDim.toFloat()
            val dstW = (raw.width * scale).roundToInt().coerceAtLeast(1)
            val dstH = (raw.height * scale).roundToInt().coerceAtLeast(1)
            val resized = Bitmap.createScaledBitmap(raw, dstW, dstH, true)
            if (resized !== raw) {
                raw.recycle()
            }
            resized
        } else {
            raw
        }
        return ensureBitmapConfig(scaled, targetConfig)
    }

    private fun ensureBitmapConfig(bitmap: Bitmap, targetConfig: Bitmap.Config): Bitmap? {
        if (bitmap.isRecycled) return null
        if (bitmap.config == targetConfig) return bitmap
        val converted = bitmap.copy(targetConfig, false)
        if (converted != null && converted !== bitmap) {
            bitmap.recycle()
            return converted.takeIf { !it.isRecycled }
        }
        return bitmap.takeIf { !it.isRecycled }
    }

    private fun persistThumbAtomic(bitmap: Bitmap, targetFile: File, quality: Int) {
        if (bitmap.isRecycled) return
        val tmp = File(targetFile.parentFile, "${targetFile.name}.tmp")
        runCatching {
            targetFile.parentFile?.let { parent ->
                if (!parent.exists()) parent.mkdirs()
            }
            FileOutputStream(tmp).use { out ->
                bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out)
                out.flush()
            }
            if (targetFile.exists()) {
                targetFile.delete()
            }
            if (tmp.renameTo(targetFile)) {
                if ((diskWriteCounter.incrementAndGet() and (DISK_TRIM_WRITE_INTERVAL - 1)) == 0) {
                    val baseCacheDir = knownCacheDir ?: targetFile.parentFile?.parentFile
                    if (baseCacheDir != null) {
                        scheduleDiskQuotaTrim(baseCacheDir)
                    }
                }
            } else {
                tmp.delete()
            }
        }.onFailure {
            runCatching { tmp.delete() }
        }
    }

    private fun downloadBoundedBytes(urlStr: String, cancelled: AtomicBoolean): ByteArray? {
        var currentUrl = runCatching { URL(urlStr) }.getOrNull() ?: return null
        for (hop in 0..MAX_HTTP_REDIRECTS) {
            if (cancelled.get()) return null
            var conn: HttpURLConnection? = null
            try {
                val hostLower = currentUrl.host.orEmpty().lowercase(Locale.US)
                val isLanHost = hostLower == "localhost" ||
                    hostLower.endsWith(".local") ||
                    hostLower.startsWith("127.") ||
                    hostLower.startsWith("10.") ||
                    hostLower.startsWith("192.168.") ||
                    (hostLower.startsWith("172.") && hostLower.split('.').getOrNull(1)?.toIntOrNull() in 16..31)
                conn = ((if (isLanHost) {
                    currentUrl.openConnection(Proxy.NO_PROXY)
                } else {
                    currentUrl.openConnection()
                }) as? HttpURLConnection) ?: return null
                conn.connectTimeout = HTTP_CONNECT_TIMEOUT_MS
                conn.readTimeout = HTTP_READ_TIMEOUT_MS
                conn.instanceFollowRedirects = false
                conn.setRequestProperty("User-Agent", DEFAULT_HTTP_USER_AGENT)
                val host = currentUrl.host.orEmpty().lowercase(Locale.US)
                if (host.contains("cnhifi.net") || host.contains("cndsd.com")) {
                    conn.setRequestProperty("Referer", CNHIFI_REFERER)
                }

                val code = conn.responseCode
                if (code == HttpURLConnection.HTTP_MOVED_PERM ||
                    code == HttpURLConnection.HTTP_MOVED_TEMP ||
                    code == HttpURLConnection.HTTP_SEE_OTHER ||
                    code == 307 ||
                    code == 308
                ) {
                    val location = conn.getHeaderField("Location")?.trim().orEmpty()
                    if (location.isEmpty() || hop == MAX_HTTP_REDIRECTS) return null
                    currentUrl = URL(currentUrl, location)
                    continue
                }
                if (code !in 200..299) return null

                val contentLength = conn.contentLengthLong
                if (contentLength > MAX_REMOTE_IMAGE_BYTES) return null

                return conn.inputStream.use { input ->
                    val out = ByteArrayOutputStream(
                        if (contentLength in 1..MAX_REMOTE_IMAGE_BYTES) contentLength.toInt() else 32 * 1024,
                    )
                    val buf = ByteArray(16 * 1024)
                    var total = 0
                    while (true) {
                        if (cancelled.get()) return null
                        val read = input.read(buf)
                        if (read <= 0) break
                        total += read
                        if (total > MAX_REMOTE_IMAGE_BYTES) return null
                        out.write(buf, 0, read)
                    }
                    out.toByteArray()
                }
            } catch (_: Throwable) {
                return null
            } finally {
                conn?.disconnect()
            }
        }
        return null
    }

    private fun sha256Hex(text: String): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(text.toByteArray(Charsets.UTF_8))
        val sb = StringBuilder(digest.size * 2)
        for (b in digest) {
            val v = b.toInt() and 0xFF
            sb.append("0123456789abcdef"[v ushr 4])
            sb.append("0123456789abcdef"[v and 0x0F])
        }
        return sb.toString()
    }
}

/**
 * Zero-blur, memory-bounded album artwork composable.
 *
 * - Default (`isFullStage = false`, `isBookletPage = false`): `256x256 RGB_565` cached in `thumbs_256` + `18 MiB` LRU.
 * - Full Now Playing stage (`isFullStage = true`): `600px ARGB_8888` cached in `thumbs_600`.
 * - Digital Booklet page (`isBookletPage = true`): `1400px` software `ARGB_8888` cached in `thumbs_1400`.
 * - Supports local paths, `file://`, `http(s)://`, and `audio-cover://<encoded_audio_path>`.
 * - Pass `sizeDp = Dp.Unspecified` when sizing via `modifier` (e.g. `fillMaxWidth().aspectRatio(1f)`).
 */
@Composable
fun AlbumThumbImage(
    pathOrUrl: String?,
    sizeDp: Dp = 56.dp,
    isFullStage: Boolean = false,
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 8.dp,
    contentDescription: String? = null,
    cacheBust: Long = 0L,
    contentScale: ContentScale = ContentScale.Crop,
    isBookletPage: Boolean = false,
) {
    val context = LocalContext.current
    var bitmap by remember(pathOrUrl, isFullStage, isBookletPage, cacheBust) {
        mutableStateOf(
            ThumbDiskCache.getMemoryCached(
                pathOrUrl = pathOrUrl,
                isFullStage = isFullStage,
                cacheBust = cacheBust,
                isBookletPage = isBookletPage,
            ),
        )
    }

    LaunchedEffect(pathOrUrl, isFullStage, isBookletPage, cacheBust) {
        val trimmed = pathOrUrl?.trim().orEmpty()
        if (trimmed.isEmpty()) {
            bitmap = null
            return@LaunchedEffect
        }
        val normalized = trimmed.removePrefixIgnoreCaseSafe("file://")
        val cached = ThumbDiskCache.getMemoryCached(
            pathOrUrl = pathOrUrl,
            isFullStage = isFullStage,
            cacheBust = cacheBust,
            isBookletPage = isBookletPage,
        )
        bitmap = if (cached != null && !cached.isRecycled) {
            cached
        } else {
            val startGen = ThumbDiskCache.getGeneration(pathOrUrl)
            val loaded = ThumbDiskCache.loadBitmap(
                context = context,
                pathOrUrl = pathOrUrl,
                isFullStage = isFullStage,
                cacheBust = cacheBust,
                isBookletPage = isBookletPage,
            )?.takeIf { !it.isRecycled }
            if (ThumbDiskCache.getGeneration(pathOrUrl) != startGen) {
                ThumbDiskCache.loadBitmap(
                    context = context,
                    pathOrUrl = pathOrUrl,
                    isFullStage = isFullStage,
                    cacheBust = cacheBust,
                    isBookletPage = isBookletPage,
                )?.takeIf { !it.isRecycled }
            } else {
                loaded
            }
        }
        ThumbDiskCache.invalidationEvents.collect { invalidatedSource ->
            if (invalidatedSource == normalized) {
                bitmap = ThumbDiskCache.loadBitmap(
                    context = context,
                    pathOrUrl = pathOrUrl,
                    isFullStage = isFullStage,
                    cacheBust = cacheBust,
                    isBookletPage = isBookletPage,
                )?.takeIf { !it.isRecycled }
            }
        }
    }

    val shape = RoundedCornerShape(cornerRadius)
    val sizedModifier = if (sizeDp.isSpecified) {
        modifier.size(sizeDp)
    } else {
        modifier
    }

    val surfaceColor = DapColors.elevated
    val grooveColor = DapColors.border
    val accentColor = DapColors.gold

    Box(
        modifier = sizedModifier
            .clip(shape)
            .background(surfaceColor),
    ) {
        val bmp = bitmap
        if (bmp != null && !bmp.isRecycled) {
            val imageBitmap = remember(bmp) { bmp.asImageBitmap() }
            Image(
                bitmap = imageBitmap,
                contentDescription = contentDescription,
                contentScale = contentScale,
                filterQuality = when {
                    isBookletPage -> FilterQuality.High
                    isFullStage -> FilterQuality.Medium
                    else -> FilterQuality.Low
                },
                modifier = Modifier.fillMaxSize(),
            )
        } else {
            VinylPlaceholderCanvas(
                grooveColor = grooveColor,
                accentColor = accentColor,
                modifier = Modifier.fillMaxSize(),
            )
        }
    }
}

@Composable
private fun VinylPlaceholderCanvas(
    grooveColor: Color,
    accentColor: Color,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier) {
        val center = Offset(size.width / 2f, size.height / 2f)
        val radius = min(size.width, size.height) * 0.36f
        drawCircle(
            color = grooveColor,
            radius = radius,
            center = center,
            style = Stroke(width = 1.5f),
        )
        drawCircle(
            color = grooveColor.copy(alpha = grooveColor.alpha * 0.65f),
            radius = radius * 0.64f,
            center = center,
            style = Stroke(width = 1f),
        )
        drawCircle(
            color = accentColor.copy(alpha = 0.45f),
            radius = (radius * 0.22f).coerceAtLeast(2.5f),
            center = center,
        )
    }
}
