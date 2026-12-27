package net.cnhifi.hiresdap.ui.nowplaying

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.MutableFloatState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.findRootCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import net.cnhifi.hiresdap.ui.components.formatDurationClock
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Resamples real Rust-extracted waveform peaks (canonical 128 bars) into [targetCount]
 * normalized amplitude bars (`0f..1f`) stored in a primitive [FloatArray] to avoid
 * GC churn on Adreno 610 / Snapdragon 680.
 *
 * When [rawPeaks] already matches [targetCount], values are copied 1:1 with zero blurring.
 * Never synthesizes fake sine/contour waves when [rawPeaks] is empty.
 */
fun interpolateWaveformPeaks(
    rawPeaks: List<Float>,
    targetCount: Int,
): FloatArray {
    val count = targetCount.coerceIn(32, 180)
    if (rawPeaks.isEmpty()) return FloatArray(0)
    if (rawPeaks.size == count) {
        return FloatArray(count) { i ->
            rawPeaks[i].takeIf { it.isFinite() }?.coerceIn(0f, 1f) ?: 0f
        }
    }
    if (rawPeaks.size == 1) {
        val v = rawPeaks[0].takeIf { it.isFinite() }?.coerceIn(0f, 1f) ?: 0f
        return FloatArray(count) { v }
    }
    val out = FloatArray(count)
    val maxIdx = rawPeaks.lastIndex
    val denom = (count - 1).coerceAtLeast(1).toFloat()
    for (i in 0 until count) {
        val pos = (i / denom) * maxIdx
        val lo = floor(pos).toInt().coerceIn(0, maxIdx)
        val hi = (lo + 1).coerceIn(0, maxIdx)
        val frac = pos - lo
        val vLo = rawPeaks[lo].takeIf { it.isFinite() }?.coerceIn(0f, 1f) ?: 0f
        val vHi = rawPeaks[hi].takeIf { it.isFinite() }?.coerceIn(0f, 1f) ?: 0f
        out[i] = (vLo * (1f - frac) + vHi * frac).coerceIn(0f, 1f)
    }
    return out
}

/**
 * Zero-Recomposition 128-bar Waveform Scrubber Canvas for 60 FPS on Adreno 610.
 *
 * CRITICAL PERFORMANCE CONTRACT:
 * - Reads [progressProvider] AND [scrubFractionState] (`Float.NaN` = idle, `0f..1f` = scrubbing)
 *   strictly inside Compose `Canvas` [androidx.compose.ui.graphics.drawscope.DrawScope] and a
 *   tiny isolated preview leaf composable.
 * - Both 4Hz/10Hz playback ticks AND 60-120Hz finger drag ticks cause 0% recomposition of this
 *   composable or any parent screen (`NowPlayingStage`).
 * - Strictly renders real decoded waveform amplitudes. When [peaks] is empty/unavailable or
 *   [isLoading] is true, shows an honest precision flat graphite seek rail + crisp status pill
 *   instead of fake sine bars.
 * - Touch target height is guaranteed `>= 44dp`. Zero GPU blur, zero shadows, zero emojis.
 */
@Composable
fun WaveformScrubberCanvas(
    peaks: List<Float>,
    progressProvider: () -> Float,
    durationSecs: Double,
    enabled: Boolean,
    onSeekFraction: (Float) -> Unit,
    modifier: Modifier = Modifier,
    height: Dp = 48.dp,
    targetBarCount: Int = 128,
    isLoading: Boolean = false,
    emptyLabel: String? = null,
    scrubFractionState: MutableFloatState? = null,
    onScrubFractionChange: ((Float?) -> Unit)? = null,
    bookmarkFractions: FloatArray = FloatArray(0),
    abStartFraction: Float = Float.NaN,
    abEndFraction: Float = Float.NaN,
) {
    val colors = DapColors.current
    val density = LocalDensity.current
    val haptic = LocalHapticFeedback.current

    val currentEnabled by rememberUpdatedState(enabled)
    val currentOnSeek by rememberUpdatedState(onSeekFraction)
    val currentOnScrubChange by rememberUpdatedState(onScrubFractionChange)
    val currentHaptic by rememberUpdatedState(haptic)

    // Isolated primitive scrub state (`Float.NaN` = not scrubbing). Never read in this scope.
    val internalScrubState = remember { mutableFloatStateOf(Float.NaN) }
    val activeScrubState = scrubFractionState ?: internalScrubState

    // Root-window horizontal geometry for physical bezel edge-grip rejection (primitive floats, 0 recomposition).
    val canvasRootLeftState = remember { mutableFloatStateOf(0f) }
    val rootWindowWidthState = remember { mutableFloatStateOf(0f) }

    BoxWithConstraints(
        modifier = modifier
            .fillMaxWidth()
            .height(height)
            .heightIn(min = 44.dp),
        contentAlignment = Alignment.Center,
    ) {
        val widthPx = with(density) { maxWidth.toPx().coerceAtLeast(1f) }
        val barWidthPx = with(density) { 1.8.dp.toPx() }
        val minPitchPx = with(density) { 2.4.dp.toPx() }

        // Keep real 128 bars crisp across 375dp DAP screens; clamp cleanly only if unusually narrow.
        val adaptiveBarCount = remember(widthPx, targetBarCount) {
            val requested = targetBarCount.coerceIn(32, 180)
            val maxCleanBars = (widthPx / minPitchPx).toInt().coerceIn(32, 180)
            requested.coerceAtMost(maxCleanBars)
        }

        val resolvedBars = remember(peaks, adaptiveBarCount) {
            if (peaks.size >= 8) {
                val hasFinite = peaks.any { it.isFinite() && it > 0.001f }
                if (hasFinite) interpolateWaveformPeaks(peaks, adaptiveBarCount) else FloatArray(0)
            } else {
                FloatArray(0)
            }
        }

        val hasRealWaveform = resolvedBars.isNotEmpty()
        val playedColor = colors.gold
        val playedAccentColor = colors.goldHighlight
        val unplayedColor = colors.waveformUnplayed
        val railBgColor = colors.waveformRail
        val centerHairlineColor = colors.waveformHairline
        val bookmarkAmberColor = colors.amber
        val abSpanTintColor = colors.gold.copy(alpha = 0.14f)

        Canvas(
            modifier = Modifier
                .fillMaxSize()
                .onGloballyPositioned { coords ->
                    if (coords.isAttached) {
                        canvasRootLeftState.floatValue = coords.positionInRoot().x
                        rootWindowWidthState.floatValue = coords.findRootCoordinates().size.width.toFloat()
                    }
                }
                .pointerInput(activeScrubState) {
                    val localEdgeGuardPx = 14.dp.toPx()
                    val screenBezelGuardPx = 16.dp.toPx()

                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        val canvasWidth = size.width.toFloat()
                        if (!currentEnabled || canvasWidth <= 0f) return@awaitEachGesture

                        // Screen-edge & outer-canvas grip guard (>= 12.dp deadzone on left/right outer edges):
                        // prevents one-hand thumb/palm resting on the DAP bezel from accidentally jumping progress.
                        val downX = down.position.x
                        if (canvasWidth > localEdgeGuardPx * 2.5f &&
                            (downX < localEdgeGuardPx || downX > canvasWidth - localEdgeGuardPx)
                        ) {
                            return@awaitEachGesture
                        }
                        val rootW = rootWindowWidthState.floatValue
                        if (rootW > screenBezelGuardPx * 3f) {
                            val rootX = canvasRootLeftState.floatValue + downX
                            if (rootX < screenBezelGuardPx || rootX > rootW - screenBezelGuardPx) {
                                return@awaitEachGesture
                            }
                        }

                        // Phase 1: viewConfiguration.touchSlop horizontal-vs-vertical disambiguation.
                        // Do not consume or flash preview pill until horizontal intent or clean tap is confirmed.
                        val startPos = down.position
                        val slop = viewConfiguration.touchSlop
                        var scrubConfirmed = false
                        var initialScrubX = downX

                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Main)
                            val changes = event.changes
                            var pressedCount = 0
                            var tracked: PointerInputChange? = null
                            for (i in 0 until changes.size) {
                                val c = changes[i]
                                if (c.pressed) pressedCount++
                                if (c.id == down.id) tracked = c
                            }

                            // Abort cleanly on multi-touch grip or external gesture consumption
                            val change = tracked ?: return@awaitEachGesture
                            if (change.isConsumed || pressedCount > 1) {
                                return@awaitEachGesture
                            }

                            if (!change.pressed) {
                                // Clean single-finger tap inside safe interior zone
                                val upY = change.position.y
                                if (currentEnabled && upY >= -slop && upY <= size.height + slop) {
                                    val tapFrac = (change.position.x / canvasWidth).coerceIn(0f, 1f)
                                    change.consume()
                                    currentHaptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    currentOnSeek(tapFrac)
                                }
                                return@awaitEachGesture
                            }

                            val dx = change.position.x - startPos.x
                            val dy = change.position.y - startPos.y
                            val absDx = abs(dx)
                            val absDy = abs(dy)
                            if (absDy > slop && absDy > absDx) {
                                // Vertical swipe/scroll: yield without consuming
                                return@awaitEachGesture
                            }
                            if (absDx > slop && absDx >= absDy) {
                                scrubConfirmed = true
                                initialScrubX = change.position.x
                                change.consume()
                                break
                            }
                        }

                        if (!scrubConfirmed || !currentEnabled) return@awaitEachGesture

                        // Phase 2: Active 60-120Hz horizontal scrubbing (full 0f..1f reach once locked in)
                        var lastFrac = (initialScrubX / canvasWidth).coerceIn(0f, 1f)
                        activeScrubState.floatValue = lastFrac
                        currentOnScrubChange?.invoke(lastFrac)

                        var completed = false
                        try {
                            while (true) {
                                val event = awaitPointerEvent(PointerEventPass.Main)
                                val changes = event.changes
                                var tracked: PointerInputChange? = null
                                for (i in 0 until changes.size) {
                                    val c = changes[i]
                                    if (c.id == down.id) {
                                        tracked = c
                                        break
                                    }
                                }
                                val change = tracked ?: break
                                if (change.isConsumed) break

                                if (change.pressed) {
                                    val nextFrac = (change.position.x / canvasWidth).coerceIn(0f, 1f)
                                    lastFrac = nextFrac
                                    activeScrubState.floatValue = nextFrac
                                    currentOnScrubChange?.invoke(nextFrac)
                                    change.consume()
                                } else {
                                    lastFrac = (change.position.x / canvasWidth).coerceIn(0f, 1f)
                                    change.consume()
                                    completed = true
                                    break
                                }
                            }
                        } finally {
                            activeScrubState.floatValue = Float.NaN
                            currentOnScrubChange?.invoke(null)
                        }

                        if (completed && currentEnabled) {
                            currentHaptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            currentOnSeek(lastFrac)
                        }
                    }
                },
        ) {
            // Read live 4Hz/10Hz progress & 60-120Hz scrub ratio strictly inside DrawScope -> 0% recomposition,
            // 0 heap allocations (no Float.takeIf boxing, no Path, no Brush, no String, no List).
            val rawScrub = activeScrubState.floatValue
            val isScrubbing = !rawScrub.isNaN()
            val progress = if (isScrubbing) {
                rawScrub.coerceIn(0f, 1f)
            } else {
                val rawProg = progressProvider()
                if (rawProg.isFinite()) rawProg.coerceIn(0f, 1f) else 0f
            }

            val canvasW = size.width
            val canvasH = size.height
            val centerY = canvasH * 0.5f

            if (hasRealWaveform) {
                val barCount = resolvedBars.size
                val step = canvasW / barCount.toFloat()
                val drawBarW = min(barWidthPx, (step * 0.72f).coerceAtLeast(1.1f))
                val cornerPx = drawBarW * 0.5f
                val barCorner = CornerRadius(cornerPx, cornerPx)
                val maxBarH = (canvasH - 12.dp.toPx()).coerceAtLeast(14.dp.toPx())
                val minBarH = 2.dp.toPx()
                val barSpanH = maxBarH - minBarH
                val halfBarW = drawBarW * 0.5f
                val nearHeadSpan = step * 1.5f

                // Subtle zero-crossing axis hairline
                drawLine(
                    color = centerHairlineColor,
                    start = Offset(0f, centerY),
                    end = Offset(canvasW, centerY),
                    strokeWidth = 0.75.dp.toPx(),
                )

                val playheadX = canvasW * progress
                for (i in 0 until barCount) {
                    val barCenterX = (i + 0.5f) * step
                    val amp = resolvedBars[i]
                    // Slight dynamic floor so quiet passages stay legible while preserving true crest ratio.
                    val barH = minBarH + amp * barSpanH
                    val topY = centerY - barH * 0.5f
                    val isPlayed = progress > 0f && barCenterX <= playheadX
                    val isNearHead = isScrubbing && abs(barCenterX - playheadX) <= nearHeadSpan

                    drawRoundRect(
                        color = when {
                            isNearHead -> playedAccentColor
                            isPlayed -> playedColor
                            else -> unplayedColor
                        },
                        topLeft = Offset(barCenterX - halfBarW, topY),
                        size = Size(drawBarW, barH),
                        cornerRadius = barCorner,
                    )
                }

                // Crisp vertical playhead needle + top anchor dot
                if (currentEnabled || progress > 0f) {
                    val halfNeedleW = 1.dp.toPx()
                    val clampedHeadX = playheadX.coerceIn(halfNeedleW, (canvasW - halfNeedleW).coerceAtLeast(halfNeedleW))
                    val needleHalfH = (maxBarH * 0.5f + 3.dp.toPx()).coerceAtMost(canvasH * 0.45f)
                    drawLine(
                        color = playedAccentColor,
                        start = Offset(clampedHeadX, centerY - needleHalfH),
                        end = Offset(clampedHeadX, centerY + needleHalfH),
                        strokeWidth = if (isScrubbing) 2.dp.toPx() else 1.5.dp.toPx(),
                    )
                    drawCircle(
                        color = playedAccentColor,
                        radius = if (isScrubbing) 3.75.dp.toPx() else 2.5.dp.toPx(),
                        center = Offset(clampedHeadX, centerY - needleHalfH),
                    )
                }
            } else {
                // Honest precision flat rail when waveform is loading or unavailable (zero fake sine bars).
                val railY = centerY + 4.dp.toPx()
                val railH = if (isScrubbing) 4.dp.toPx() else 3.dp.toPx()
                val railCorner = CornerRadius(railH * 0.5f, railH * 0.5f)
                val railTop = railY - railH * 0.5f

                drawRoundRect(
                    color = railBgColor,
                    topLeft = Offset(0f, railTop),
                    size = Size(canvasW, railH),
                    cornerRadius = railCorner,
                )

                val fillW = (canvasW * progress).coerceIn(0f, canvasW)
                if (fillW > 0f) {
                    drawRoundRect(
                        color = playedColor,
                        topLeft = Offset(0f, railTop),
                        size = Size(fillW, railH),
                        cornerRadius = railCorner,
                    )
                }

                if (currentEnabled || progress > 0f) {
                    val thumbR = if (isScrubbing) 6.dp.toPx() else 4.5.dp.toPx()
                    val clampedX = fillW.coerceIn(thumbR, (canvasW - thumbR).coerceAtLeast(thumbR))
                    drawCircle(
                        color = playedAccentColor,
                        radius = thumbR,
                        center = Offset(clampedX, railY),
                    )
                }
            }

            // Bit-Perfect A-B Passage Loop markers (zero allocation)
            if (!abStartFraction.isNaN()) {
                val xA = (abStartFraction.coerceIn(0f, 1f) * canvasW).coerceIn(1f, (canvasW - 1f).coerceAtLeast(1f))
                val tickStroke = 1.25.dp.toPx()
                if (!abEndFraction.isNaN() && abEndFraction > abStartFraction) {
                    val xB = (abEndFraction.coerceIn(0f, 1f) * canvasW).coerceIn(xA, canvasW)
                    drawRect(
                        color = abSpanTintColor,
                        topLeft = Offset(xA, 2.dp.toPx()),
                        size = Size((xB - xA).coerceAtLeast(1f), (canvasH - 4.dp.toPx()).coerceAtLeast(1f)),
                    )
                    drawLine(
                        color = playedAccentColor,
                        start = Offset(xA, 2.dp.toPx()),
                        end = Offset(xA, canvasH - 2.dp.toPx()),
                        strokeWidth = tickStroke,
                    )
                    drawLine(
                        color = playedAccentColor,
                        start = Offset(xB, 2.dp.toPx()),
                        end = Offset(xB, canvasH - 2.dp.toPx()),
                        strokeWidth = tickStroke,
                    )
                } else {
                    drawLine(
                        color = bookmarkAmberColor,
                        start = Offset(xA, 2.dp.toPx()),
                        end = Offset(xA, canvasH - 2.dp.toPx()),
                        strokeWidth = tickStroke,
                    )
                }
            }

            // Millisecond Anchor Bookmark amber markers along waveform top rail (zero allocation)
            if (bookmarkFractions.isNotEmpty()) {
                val dotRadius = 2.4.dp.toPx()
                val tickY = 3.dp.toPx()
                val tickEndY = 9.dp.toPx()
                val tickStroke = 1.dp.toPx()
                for (bIdx in bookmarkFractions.indices) {
                    val f = bookmarkFractions[bIdx]
                    if (f.isFinite() && f in 0f..1f) {
                        val bx = (f * canvasW).coerceIn(dotRadius, (canvasW - dotRadius).coerceAtLeast(dotRadius))
                        drawLine(
                            color = bookmarkAmberColor.copy(alpha = 0.7f),
                            start = Offset(bx, tickY),
                            end = Offset(bx, tickEndY),
                            strokeWidth = tickStroke,
                        )
                        drawCircle(
                            color = bookmarkAmberColor,
                            radius = dotRadius,
                            center = Offset(bx, tickY),
                        )
                    }
                }
            }
        }

        // Honest loading / empty micro-caption placed cleanly above the precision rail
        if (!hasRealWaveform) {
            val statusText = when {
                isLoading -> "波形解码中..."
                !emptyLabel.isNullOrBlank() -> emptyLabel
                enabled -> "暂无预解码波形 · 支持拖动定位"
                else -> "待机 · 等待载入音轨"
            }
            Row(
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .padding(start = 2.dp, top = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                if (isLoading) {
                    CircularProgressIndicator(
                        color = colors.gold,
                        strokeWidth = 1.5.dp,
                        modifier = Modifier.size(10.dp),
                    )
                }
                Text(
                    text = statusText,
                    color = if (isLoading) colors.gold else colors.textMuted,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = if (isLoading) FontWeight.Medium else FontWeight.Normal,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                    style = TextStyle(
                        fontFeatureSettings = TABULAR_NUMS_FEATURE,
                        platformStyle = PlatformTextStyle(includeFontPadding = false),
                    ),
                )
            }
        }

        // Isolated leaf preview pill: outer WaveformScrubberCanvas never recomposes during drag.
        if (durationSecs > 0.0) {
            WaveformScrubPreviewPill(
                scrubFractionState = activeScrubState,
                durationSecs = durationSecs,
                widthPx = widthPx,
                modifier = Modifier.align(Alignment.TopCenter),
            )
        }
    }
}

@Composable
private fun WaveformScrubPreviewPill(
    scrubFractionState: MutableFloatState,
    durationSecs: Double,
    widthPx: Float,
    modifier: Modifier = Modifier,
) {
    val isScrubbing by remember(scrubFractionState) {
        derivedStateOf { !scrubFractionState.floatValue.isNaN() }
    }
    if (!isScrubbing) return

    val colors = DapColors.current
    val density = LocalDensity.current
    val pillHalfW = with(density) { 30.dp.toPx() }
    val offsetY = -with(density) { 4.dp.roundToPx() }

    Box(
        modifier = modifier.offset {
            val rawScrub = scrubFractionState.floatValue
            val frac = if (!rawScrub.isNaN()) rawScrub.coerceIn(0f, 1f) else 0f
            val rawCenterX = (frac * widthPx)
                .coerceIn(pillHalfW, (widthPx - pillHalfW).coerceAtLeast(pillHalfW))
            IntOffset((rawCenterX - widthPx * 0.5f).roundToInt(), offsetY)
        },
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = colors.elevated,
            border = BorderStroke(1.dp, colors.gold.copy(alpha = 0.65f)),
            tonalElevation = 0.dp,
            shadowElevation = 0.dp,
        ) {
            WaveformScrubPreviewTimestampLeaf(
                scrubFractionState = scrubFractionState,
                durationSecs = durationSecs,
            )
        }
    }
}

@Composable
private fun WaveformScrubPreviewTimestampLeaf(
    scrubFractionState: MutableFloatState,
    durationSecs: Double,
) {
    val colors = DapColors.current
    val rawScrub = scrubFractionState.floatValue
    val frac = if (!rawScrub.isNaN()) rawScrub.coerceIn(0f, 1f) else 0f
    val previewTimeSecs = (frac.toDouble() * durationSecs).coerceIn(0.0, durationSecs)

    Text(
        text = formatDurationClock(previewTimeSecs),
        color = colors.gold,
        fontSize = 10.sp,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.SemiBold,
        maxLines = 1,
        softWrap = false,
        style = TextStyle(
            fontFeatureSettings = TABULAR_NUMS_FEATURE,
            platformStyle = PlatformTextStyle(includeFontPadding = false),
        ),
        modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
    )
}
