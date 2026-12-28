package net.cnhifi.hiresdap.ui.nowplaying

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.PlaybackMeta
import net.cnhifi.hiresdap.ui.components.AlbumThumbImage
import net.cnhifi.hiresdap.ui.components.formatAudioSpecShort
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE

@Immutable
internal data class MiniPlayerDockSlice(
    val hasTrack: Boolean = false,
    val isPlaying: Boolean = false,
    val isBuffering: Boolean = false,
    val bufferingText: String = "",
    val primaryTitle: String = "未播放音轨",
    val secondaryText: String = "点选曲目开始播放",
    val coverPathOrUrl: String? = null,
    val coverContentDescription: String = "",
    val bypassActive: Boolean = false,
    val useMonospaceSecondary: Boolean = false,
)

internal fun PlaybackMeta.toMiniPlayerDockSlice(): MiniPlayerDockSlice {
    val isBuffering = buffering
    val hasTrack = hasActiveTrack
    val isMixerFallback = signalPath.quality.equals("osMixerResampled", ignoreCase = true) ||
        activeOutputChannel.contains("fallback", ignoreCase = true) ||
        !deviceFallbackReason.isNullOrBlank()
    val isExclusive = !isMixerFallback && (
        usbUac2Active ||
            directHardwareActive ||
            exclusiveActive ||
            signalPath.exclusiveActive
        )
    val specShort = if (hasTrack) {
        formatAudioSpecShort(
            sampleRate = signalPath.sourceSampleRate.takeIf { it > 0 }
                ?: currentTrack?.sampleRate?.takeIf { it > 0 }
                ?: sampleRate,
            bitDepth = signalPath.sourceBitDepth.takeIf { it > 0 }
                ?: currentTrack?.bitDepth?.takeIf { it > 0 }
                ?: bitDepth,
            format = signalPath.sourceCodec.ifBlank {
                currentTrack?.format ?: codecInfo
            },
        )
    } else {
        ""
    }
    val primaryTitle = when {
        hasTrack -> activeTitle
        isBuffering -> "正在连接云端直链..."
        else -> "未播放音轨"
    }
    val artistFallback = if (hasTrack) {
        activeArtist.trim().ifBlank {
            activeFolderFallbackLabel.trim().ifBlank {
                if (isAudition) "在线试听" else "未知艺人"
            }
        }
    } else {
        ""
    }
    val resolvedBufferingText = bufferingText?.takeIf { it.isNotBlank() }
        ?: "正在缓冲云端音源 · 点右侧停止取消"
    val secondaryText = when {
        isBuffering -> resolvedBufferingText
        !hasTrack -> "点选曲目开始播放"
        specShort.isNotBlank() && artistFallback.isNotBlank() -> "$specShort · $artistFallback"
        specShort.isNotBlank() -> specShort
        else -> artistFallback
    }
    val bypassActive = isExclusive || dopActive || usbUac2Active
    return MiniPlayerDockSlice(
        hasTrack = hasTrack,
        isPlaying = isPlaying,
        isBuffering = isBuffering,
        bufferingText = resolvedBufferingText,
        primaryTitle = primaryTitle,
        secondaryText = secondaryText,
        coverPathOrUrl = activeCoverPathOrUrl,
        coverContentDescription = activeTitle,
        bypassActive = bypassActive,
        useMonospaceSecondary = specShort.isNotBlank() && !isBuffering,
    )
}

/**
 * Elevated `54dp` Mini Player capsule positioned above bottom navigation (`375x667dp` DAP layout).
 *
 * Performance & Redline guarantees:
 * - Visual separation above the `56dp` bottom navigation via `colors.elevated` rounded capsule
 *   (`horizontal = 8.dp, vertical = 4.dp` outer margin, `RoundedCornerShape(10.dp)`, `0.75.dp` border).
 * - Thin `2dp` bottom progress hairline inside the card reads `viewModel.playbackProgressRatio.floatValue`
 *   strictly inside Compose `Canvas` `DrawScope` -> 0% dock recomposition on 4Hz/10Hz ticks.
 * - Ergonomic gestures: horizontal swipe left/right (`48.dp`) -> `nextTrack()` / `prevTrack()`,
 *   vertical swipe-up (`-32.dp`) or tap while playing or buffering -> `onExpand()`.
 * - While `meta.buffering == true`, renders a 60 FPS champagne-gold indeterminate progress pulse
 *   strictly inside `DrawScope` and turns the primary action button into an immediate
 *   **Stop / Cancel (`×`)** calling `viewModel.cancelCloudStream()` so users are never trapped.
 * - `40dp` RGB_565 cached album cover, track title, emerald `源码直通 / DoP` pill,
 *   and `44dp` primary + Next touch targets.
 * - Zero GPU blur, zero EQ/DSP controls, zero emojis.
 */
@Composable
fun MiniPlayerDock(
    viewModel: AppViewModel,
    onExpand: () -> Unit = { viewModel.setNowPlayingExpanded(true) },
    modifier: Modifier = Modifier,
) {
    val sliceFlow = remember(viewModel) {
        viewModel.playbackMeta
            .map { it.toMiniPlayerDockSlice() }
            .distinctUntilChanged()
    }
    val slice by sliceFlow.collectAsStateWithLifecycle(
        initialValue = remember(viewModel) { viewModel.playbackMeta.value.toMiniPlayerDockSlice() },
    )
    val colors = DapColors.current

    val isBuffering = slice.isBuffering
    val hasTrack = slice.hasTrack
    val canSwipeTracks = hasTrack && !isBuffering
    val canExpand = hasTrack || isBuffering
    val currentOnExpand by rememberUpdatedState(onExpand)
    val progressProvider = remember(viewModel) { { viewModel.playbackProgressRatio.floatValue } }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .background(colors.bg),
    ) {
        HorizontalDivider(thickness = 0.5.dp, color = colors.borderSubtle)
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 8.dp, vertical = 4.dp)
                .height(54.dp)
                .pointerInput(canSwipeTracks, viewModel) {
                if (!canSwipeTracks) return@pointerInput
                val swipeThresholdPx = 48.dp.toPx()
                var totalDragX = 0f
                detectHorizontalDragGestures(
                    onDragStart = { totalDragX = 0f },
                    onDragCancel = { totalDragX = 0f },
                    onDragEnd = {
                        when {
                            totalDragX <= -swipeThresholdPx -> viewModel.nextTrack()
                            totalDragX >= swipeThresholdPx -> viewModel.prevTrack()
                        }
                        totalDragX = 0f
                    },
                    onHorizontalDrag = { change, dragAmount ->
                        change.consume()
                        totalDragX += dragAmount
                    },
                )
            }
            .pointerInput(canExpand) {
                if (!canExpand) return@pointerInput
                val swipeUpThresholdPx = -(32.dp.toPx())
                var totalDragY = 0f
                var expandTriggered = false
                detectVerticalDragGestures(
                    onDragStart = {
                        totalDragY = 0f
                        expandTriggered = false
                    },
                    onDragCancel = {
                        totalDragY = 0f
                        expandTriggered = false
                    },
                    onDragEnd = {
                        if (!expandTriggered && totalDragY <= swipeUpThresholdPx) {
                            currentOnExpand()
                        }
                        totalDragY = 0f
                        expandTriggered = false
                    },
                    onVerticalDrag = { change, dragAmount ->
                        change.consume()
                        totalDragY += dragAmount
                        if (!expandTriggered && totalDragY <= swipeUpThresholdPx) {
                            expandTriggered = true
                            currentOnExpand()
                        }
                    },
                )
            },
        shape = RoundedCornerShape(10.dp),
        color = colors.elevated,
        border = BorderStroke(
            width = 0.75.dp,
            color = if (isBuffering) colors.gold.copy(alpha = 0.50f) else colors.border,
        ),
        shadowElevation = 0.dp,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .clickable(enabled = canExpand, onClick = onExpand)
                    .padding(start = 8.dp, end = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                AlbumThumbImage(
                    pathOrUrl = slice.coverPathOrUrl,
                    sizeDp = 40.dp,
                    isFullStage = false,
                    cornerRadius = 6.dp,
                    contentDescription = slice.coverContentDescription,
                )

                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = slice.primaryTitle,
                        color = if (hasTrack || isBuffering) colors.textPrimary else colors.textSecondary,
                        fontSize = 13.sp,
                        lineHeight = 16.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                        style = TextStyle(
                            platformStyle = PlatformTextStyle(includeFontPadding = false),
                        ),
                    )

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (hasTrack && !isBuffering) {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .background(
                                        color = if (slice.bypassActive) colors.emerald else colors.amber,
                                        shape = CircleShape,
                                    ),
                            )
                        }

                        Text(
                            text = slice.secondaryText,
                            color = if (isBuffering) colors.gold else colors.textSecondary,
                            fontSize = 11.sp,
                            lineHeight = 14.sp,
                            fontFamily = if (slice.useMonospaceSecondary) {
                                FontFamily.Monospace
                            } else {
                                FontFamily.Default
                            },
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                            style = TextStyle(
                                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                                platformStyle = PlatformTextStyle(includeFontPadding = false),
                            ),
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                // 44dp+ Transport cluster: Play/Pause (or Cancel buffering) + Next
                Row(verticalAlignment = Alignment.CenterVertically) {
                    // 44dp Primary Action Touch Target:
                    // - When buffering: crisp Stop / Cancel (×) calling viewModel.cancelCloudStream()
                    // - Otherwise: Play / Pause calling viewModel.togglePlay()
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(CircleShape)
                            .clickable(enabled = isBuffering || hasTrack) {
                                if (isBuffering) {
                                    viewModel.cancelCloudStream()
                                } else {
                                    viewModel.togglePlay()
                                }
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        if (isBuffering) {
                            Box(
                                modifier = Modifier
                                    .size(34.dp)
                                    .background(color = colors.goldMuted, shape = CircleShape)
                                    .border(width = 1.25.dp, color = colors.gold, shape = CircleShape),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = "取消缓冲",
                                    tint = colors.gold,
                                    modifier = Modifier.size(19.dp),
                                )
                            }
                        } else {
                            Box(
                                modifier = Modifier
                                    .size(34.dp)
                                    .background(
                                        color = if (hasTrack) colors.gold else colors.surface,
                                        shape = CircleShape,
                                    ),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = if (slice.isPlaying) {
                                        Icons.Rounded.Pause
                                    } else {
                                        Icons.Rounded.PlayArrow
                                    },
                                    contentDescription = if (slice.isPlaying) "暂停" else "播放",
                                    tint = if (hasTrack) colors.onGold else colors.textMuted,
                                    modifier = Modifier.size(20.dp),
                                )
                            }
                        }
                    }

                    // 44dp Next track touch target
                    IconButton(
                        onClick = { viewModel.nextTrack() },
                        enabled = hasTrack && !isBuffering,
                        modifier = Modifier.size(44.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.SkipNext,
                            contentDescription = "下一曲",
                            tint = if (hasTrack && !isBuffering) colors.textPrimary else colors.textMuted,
                            modifier = Modifier.size(22.dp),
                        )
                    }
                }
            }

            // Isolated 2dp bottom progress hairline inside the capsule card:
            // indeterminate gold accent pulse while buffering, zero-recomposition DrawScope line otherwise.
            if (isBuffering) {
                MiniBufferingPulseCanvas(
                    trackColor = colors.borderSubtle,
                    pulseColor = colors.gold,
                    highlightColor = colors.goldHighlight,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(2.dp),
                )
            } else {
                MiniProgressLineCanvas(
                    progressProvider = progressProvider,
                    trackColor = colors.borderSubtle,
                    fillColor = colors.gold,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(2.dp),
                )
            }
        }
    }
    }
}

@Composable
private fun MiniProgressLineCanvas(
    progressProvider: () -> Float,
    trackColor: Color,
    fillColor: Color,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier) {
        val raw = progressProvider()
        val ratio = if (raw.isFinite()) raw.coerceIn(0f, 1f) else 0f
        drawRect(
            color = trackColor,
            topLeft = Offset.Zero,
            size = size,
        )
        if (ratio > 0f) {
            drawRect(
                color = fillColor,
                topLeft = Offset.Zero,
                size = Size(width = size.width * ratio, height = size.height),
            )
        }
    }
}

/**
 * 60 FPS zero-recomposition champagne-gold buffering pulse rendered strictly inside [DrawScope].
 */
@Composable
private fun MiniBufferingPulseCanvas(
    trackColor: Color,
    pulseColor: Color,
    highlightColor: Color,
    modifier: Modifier = Modifier,
) {
    val transition = rememberInfiniteTransition(label = "mini_dock_buffer_pulse")
    val phaseState = transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1050, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "buffer_pulse_phase",
    )

    Canvas(modifier = modifier) {
        drawRect(
            color = trackColor,
            topLeft = Offset.Zero,
            size = size,
        )
        val w = size.width
        val h = size.height
        if (w <= 0f || h <= 0f) return@Canvas

        val phase = phaseState.value
        val segW = w * 0.38f
        val rawStart = -segW + (w + segW) * phase
        val left = rawStart.coerceIn(0f, w)
        val right = (rawStart + segW).coerceIn(0f, w)
        val span = right - left
        if (span > 0f) {
            drawRect(
                color = pulseColor.copy(alpha = 0.52f),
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
