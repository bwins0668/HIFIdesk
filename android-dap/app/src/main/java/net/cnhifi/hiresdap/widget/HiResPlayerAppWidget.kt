package net.cnhifi.hiresdap.widget

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.os.Build
import android.os.Bundle
import android.widget.RemoteViews
import net.cnhifi.hiresdap.MainActivity
import net.cnhifi.hiresdap.R
import net.cnhifi.hiresdap.audio.HiResPlaybackService
import net.cnhifi.hiresdap.audio.PlaybackNotificationMeta
import java.lang.ref.WeakReference

/**
 * Minimalist Graphite-Black-Gold `4x1` / `4x2` Android Home Screen Playback Widget.
 *
 * Battery & Memory discipline:
 * - `updatePeriodMillis="0"` -> zero periodic background wakeups or timers.
 * - Strictly event-driven: pushed only when [HiResPlaybackService] updates track/play state.
 * - Fingerprints display fields + source artwork identity so redundant `playback:state` events
 *   skip `Bitmap.createScaledBitmap` and `AppWidgetManager.updateAppWidget` Binder IPC completely.
 * - Single-slot scaled `<= 192x192` cover cache prevents repeated bitmap allocations across toggles.
 */
class HiResPlayerAppWidget : AppWidgetProvider() {

    override fun onUpdate(
        context: Context,
        appWidgetManager: AppWidgetManager,
        appWidgetIds: IntArray,
    ) {
        val meta = latestMeta
        synchronized(widgetCacheLock) {
            lastPushedFingerprint = computeFingerprint(appWidgetIds, meta)
        }
        for (widgetId in appWidgetIds) {
            val options = appWidgetManager.getAppWidgetOptions(widgetId)
            val views = buildRemoteViews(context, meta, options)
            appWidgetManager.updateAppWidget(widgetId, views)
        }
    }

    override fun onAppWidgetOptionsChanged(
        context: Context,
        appWidgetManager: AppWidgetManager,
        appWidgetId: Int,
        newOptions: Bundle,
    ) {
        val views = buildRemoteViews(context, latestMeta, newOptions)
        appWidgetManager.updateAppWidget(appWidgetId, views)
    }

    internal data class WidgetRenderFingerprint(
        val idsHash: Int,
        val title: String,
        val artist: String,
        val album: String,
        val formatBadge: String,
        val isPlaying: Boolean,
        val artworkIdentityHash: Int,
        val artworkGenId: Int,
    )

    companion object {
        private const val MAX_WIDGET_COVER_PX = 192
        private const val TALL_LAYOUT_MIN_HEIGHT_DP = 110
        private const val REQ_WIDGET_OPEN = 8101
        private const val REQ_WIDGET_PREV = 8102
        private const val REQ_WIDGET_TOGGLE = 8103
        private const val REQ_WIDGET_NEXT = 8104

        private val widgetCacheLock = Any()

        @Volatile
        private var latestMeta: PlaybackNotificationMeta = PlaybackNotificationMeta()

        private var lastPushedFingerprint: WidgetRenderFingerprint? = null
        private var cachedSrcArtworkRef: WeakReference<Bitmap>? = null
        private var cachedSrcGenerationId: Int = -1
        private var cachedDownsampledArtwork: Bitmap? = null

        internal fun computeFingerprint(
            ids: IntArray,
            meta: PlaybackNotificationMeta,
        ): WidgetRenderFingerprint {
            val art = meta.artwork?.takeUnless { runCatching { it.isRecycled }.getOrDefault(false) }
            val artId = if (art != null) System.identityHashCode(art) else 0
            val artGen = if (art != null) runCatching { art.generationId }.getOrDefault(0) else 0
            return WidgetRenderFingerprint(
                idsHash = ids.contentHashCode(),
                title = meta.title,
                artist = meta.artist,
                album = meta.album,
                formatBadge = meta.formatBadge,
                isPlaying = meta.isPlaying,
                artworkIdentityHash = artId,
                artworkGenId = artGen,
            )
        }

        internal fun shouldPushAndRecordFingerprint(
            ids: IntArray,
            meta: PlaybackNotificationMeta,
        ): Boolean {
            val fp = computeFingerprint(ids, meta)
            synchronized(widgetCacheLock) {
                if (fp == lastPushedFingerprint) {
                    return false
                }
                lastPushedFingerprint = fp
                return true
            }
        }

        internal fun resetDedupCacheForTest() {
            synchronized(widgetCacheLock) {
                lastPushedFingerprint = null
                cachedSrcArtworkRef = null
                cachedSrcGenerationId = -1
                cachedDownsampledArtwork = null
            }
        }

        fun pushUpdate(context: Context, meta: PlaybackNotificationMeta) {
            latestMeta = meta
            val appCtx = context.applicationContext
            val mgr = runCatching { AppWidgetManager.getInstance(appCtx) }.getOrNull() ?: return
            val component = ComponentName(appCtx, HiResPlayerAppWidget::class.java)
            val ids = runCatching { mgr.getAppWidgetIds(component) }.getOrNull() ?: return
            if (ids.isEmpty()) return

            if (!shouldPushAndRecordFingerprint(ids, meta)) {
                return
            }

            for (widgetId in ids) {
                runCatching {
                    val opts = mgr.getAppWidgetOptions(widgetId)
                    val views = buildRemoteViews(appCtx, meta, opts)
                    mgr.updateAppWidget(widgetId, views)
                }
            }
        }

        private fun buildRemoteViews(
            context: Context,
            meta: PlaybackNotificationMeta,
            options: Bundle?,
        ): RemoteViews {
            val minHeightDp = options?.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT, 64) ?: 64
            val layoutId = if (minHeightDp >= TALL_LAYOUT_MIN_HEIGHT_DP) {
                R.layout.widget_hires_player_4x2
            } else {
                R.layout.widget_hires_player_4x1
            }

            val views = RemoteViews(context.packageName, layoutId)
            val hasTrack = meta.title.isNotBlank()
            val title = meta.title.ifBlank { context.getString(R.string.playback_idle_title) }
            val subtitle = when {
                !hasTrack -> context.getString(R.string.playback_idle_subtitle)
                meta.artist.isNotBlank() && meta.album.isNotBlank() && meta.album != meta.formatBadge ->
                    "${meta.artist} · ${meta.album}"
                meta.artist.isNotBlank() -> meta.artist
                meta.album.isNotBlank() -> meta.album
                else -> "HiResDesk"
            }
            val specLine = meta.formatBadge
                .ifBlank { context.getString(R.string.playback_idle_subtitle) }
                .replace("Bit-Perfect · ", "")

            views.setTextViewText(R.id.widget_title, title)
            views.setTextViewText(R.id.widget_subtitle, subtitle)
            views.setTextViewText(R.id.widget_spec, specLine)

            val coverBitmap = meta.artwork?.takeUnless { it.isRecycled }?.let(::downsampleForWidget)
            if (coverBitmap != null) {
                views.setImageViewBitmap(R.id.widget_cover, coverBitmap)
            } else {
                views.setImageViewResource(R.id.widget_cover, R.drawable.ic_notification_audio)
            }

            views.setImageViewResource(
                R.id.widget_btn_play_pause,
                if (meta.isPlaying) R.drawable.ic_media_pause else R.drawable.ic_media_play,
            )

            // Root tap launches MainActivity directly into NowPlayingStage when a track is loaded
            val openIntent = Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                putExtra(MainActivity.EXTRA_OPEN_NOW_PLAYING, hasTrack)
            }
            val openPending = PendingIntent.getActivity(
                context,
                REQ_WIDGET_OPEN,
                openIntent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            views.setOnClickPendingIntent(R.id.widget_root, openPending)

            views.setOnClickPendingIntent(
                R.id.widget_btn_prev,
                buildServicePendingIntent(context, HiResPlaybackService.ACTION_PREV, REQ_WIDGET_PREV),
            )
            views.setOnClickPendingIntent(
                R.id.widget_btn_play_pause,
                buildServicePendingIntent(context, HiResPlaybackService.ACTION_TOGGLE_PLAY, REQ_WIDGET_TOGGLE),
            )
            views.setOnClickPendingIntent(
                R.id.widget_btn_next,
                buildServicePendingIntent(context, HiResPlaybackService.ACTION_NEXT, REQ_WIDGET_NEXT),
            )

            return views
        }

        private fun buildServicePendingIntent(
            context: Context,
            action: String,
            requestCode: Int,
        ): PendingIntent {
            val intent = Intent(context, HiResPlaybackService::class.java).setAction(action)
            val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                PendingIntent.getForegroundService(context, requestCode, intent, flags)
            } else {
                PendingIntent.getService(context, requestCode, intent, flags)
            }
        }

        private fun downsampleForWidget(src: Bitmap): Bitmap {
            val w = src.width
            val h = src.height
            if (w <= MAX_WIDGET_COVER_PX && h <= MAX_WIDGET_COVER_PX) {
                return src
            }
            val genId = runCatching { src.generationId }.getOrDefault(0)
            synchronized(widgetCacheLock) {
                val cachedSrc = cachedSrcArtworkRef?.get()
                val cachedOut = cachedDownsampledArtwork
                if (cachedSrc === src &&
                    cachedSrcGenerationId == genId &&
                    cachedOut != null &&
                    !cachedOut.isRecycled
                ) {
                    return cachedOut
                }
            }
            val scale = MAX_WIDGET_COVER_PX.toFloat() / maxOf(w, h).toFloat()
            val outW = (w * scale).toInt().coerceAtLeast(1)
            val outH = (h * scale).toInt().coerceAtLeast(1)
            val scaled = runCatching {
                Bitmap.createScaledBitmap(src, outW, outH, true)
            }.getOrDefault(src)
            synchronized(widgetCacheLock) {
                cachedSrcArtworkRef = WeakReference(src)
                cachedSrcGenerationId = genId
                cachedDownsampledArtwork = scaled
            }
            return scaled
        }
    }
}
