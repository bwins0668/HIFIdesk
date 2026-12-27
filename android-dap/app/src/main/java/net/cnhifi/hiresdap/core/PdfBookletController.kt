package net.cnhifi.hiresdap.core

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.pdf.PdfRenderer
import android.os.ParcelFileDescriptor
import android.util.LruCache
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.Closeable
import java.io.File
import kotlin.math.roundToInt

/**
 * Bounded off-main-thread Android native [PdfRenderer] controller for album `Booklet.pdf` files.
 *
 * Memory & stability guarantees (4GB RAM DAP discipline):
 * - Zero third-party PDF dependencies (100% Android SDK `android.graphics.pdf.PdfRenderer`).
 * - Strictly serializes native `PdfRenderer` open/page/close calls via [renderMutex] on [Dispatchers.IO].
 * - Maintains a bounded 3-page [LruCache] capped at [MAX_RENDER_EDGE_PX] so 40-page liner notes
 *   never OOM or drop frames.
 */
class PdfBookletController(
    private val pdfFile: File,
) : Closeable {
    private val renderMutex = Mutex()
    private var descriptor: ParcelFileDescriptor? = null
    private var renderer: PdfRenderer? = null
    private var closed: Boolean = false

    private val pageCache = object : LruCache<Int, Bitmap>(MAX_CACHED_PAGES) {}

    @Volatile
    var pageCount: Int = 0
        private set

    suspend fun open(): Int = withContext(Dispatchers.IO) {
        renderMutex.withLock {
            if (closed) return@withLock 0
            renderer?.let { return@withLock it.pageCount }
            if (!pdfFile.isFile || !pdfFile.canRead()) return@withLock 0
            val pfd = runCatching {
                ParcelFileDescriptor.open(pdfFile, ParcelFileDescriptor.MODE_READ_ONLY)
            }.getOrNull() ?: return@withLock 0
            val r = runCatching { PdfRenderer(pfd) }.getOrNull()
            if (r == null) {
                runCatching { pfd.close() }
                return@withLock 0
            }
            descriptor = pfd
            renderer = r
            pageCount = r.pageCount.coerceAtLeast(0)
            pageCount
        }
    }

    suspend fun renderPage(
        pageIndex: Int,
        targetWidthPx: Int,
    ): Bitmap? = withContext(Dispatchers.IO) {
        if (pageIndex < 0) return@withContext null
        pageCache.get(pageIndex)?.takeUnless { it.isRecycled }?.let { return@withContext it }

        renderMutex.withLock {
            if (closed) return@withLock null
            pageCache.get(pageIndex)?.takeUnless { it.isRecycled }?.let { return@withLock it }
            val r = renderer ?: run {
                if (!pdfFile.isFile || !pdfFile.canRead()) return@withLock null
                val pfd = runCatching {
                    ParcelFileDescriptor.open(pdfFile, ParcelFileDescriptor.MODE_READ_ONLY)
                }.getOrNull() ?: return@withLock null
                val opened = runCatching { PdfRenderer(pfd) }.getOrNull()
                if (opened == null) {
                    runCatching { pfd.close() }
                    return@withLock null
                }
                descriptor = pfd
                renderer = opened
                pageCount = opened.pageCount.coerceAtLeast(0)
                opened
            }

            if (pageIndex !in 0 until r.pageCount) return@withLock null

            runCatching {
                r.openPage(pageIndex).use { page ->
                    val srcW = page.width.coerceAtLeast(1)
                    val srcH = page.height.coerceAtLeast(1)
                    val desiredW = targetWidthPx.coerceIn(480, MAX_RENDER_EDGE_PX)
                    var scale = desiredW.toFloat() / srcW.toFloat()
                    var outW = (srcW * scale).roundToInt().coerceAtLeast(1)
                    var outH = (srcH * scale).roundToInt().coerceAtLeast(1)
                    if (outW > MAX_RENDER_EDGE_PX || outH > MAX_RENDER_EDGE_PX) {
                        val clampScale = MAX_RENDER_EDGE_PX.toFloat() / maxOf(outW, outH).toFloat()
                        outW = (outW * clampScale).roundToInt().coerceAtLeast(1)
                        outH = (outH * clampScale).roundToInt().coerceAtLeast(1)
                    }
                    val bitmap = Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888)
                    val canvas = Canvas(bitmap)
                    canvas.drawColor(OPAQUE_WHITE_PAPER)
                    page.render(bitmap, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                    pageCache.put(pageIndex, bitmap)
                    bitmap
                }
            }.getOrNull()
        }
    }

    suspend fun closeAsync() = withContext(Dispatchers.IO) {
        renderMutex.withLock {
            closeInternal()
        }
    }

    override fun close() {
        if (renderMutex.tryLock()) {
            try {
                closeInternal()
            } finally {
                renderMutex.unlock()
            }
        } else {
            closed = true
        }
    }

    private fun closeInternal() {
        closed = true
        pageCount = 0
        pageCache.evictAll()
        runCatching { renderer?.close() }
        renderer = null
        runCatching { descriptor?.close() }
        descriptor = null
    }

    companion object {
        private const val MAX_CACHED_PAGES = 3
        private const val MAX_RENDER_EDGE_PX = 1600
        private const val OPAQUE_WHITE_PAPER = 0xFFFFFFFF.toInt()
    }
}
