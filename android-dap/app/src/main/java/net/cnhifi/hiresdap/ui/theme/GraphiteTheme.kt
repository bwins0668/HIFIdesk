package net.cnhifi.hiresdap.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/**
 * Adreno 610 Zero-Blur 60 FPS color scheme for HiResDesk Android DAP.
 *
 * Strictly forbids `Modifier.blur()` and `RenderEffect`. Supports instant switching between:
 * - V01 Reference Graphite (`#0C0D10` / `#121419` / `#161920` / `#D4A853`)
 * - V02 Pure Black (`#000000` / `#090B0E`, 1.0x overdraw)
 */
@Immutable
data class DapColorScheme(
    val bg: Color,
    val surface: Color,
    val elevated: Color,
    val border: Color,
    val borderSubtle: Color,
    val gold: Color,
    val goldHighlight: Color = Color(0xFFE7C273),
    val goldMuted: Color,
    val onGold: Color = Color(0xFF0C0D10),
    val emerald: Color,
    val emeraldMuted: Color,
    val cyan: Color,
    val cyanMuted: Color,
    val amber: Color,
    val amberMuted: Color,
    val danger: Color,
    val dangerMuted: Color,
    val onDanger: Color = Color(0xFFF8FAFC),
    val textPrimary: Color,
    val textSecondary: Color,
    val textMuted: Color,
    val scrim: Color = Color(0xB8000000),
    val mediaOverlayScrim: Color = Color(0xCC0C0D10),
    val waveformUnplayed: Color = Color(0x33FFFFFF),
    val waveformRail: Color = Color(0x22FFFFFF),
    val waveformHairline: Color = Color(0x16FFFFFF),
    val isPureBlack: Boolean,
)

/** V01 Reference Graphite palette (WCAG AA/AAA calibrated contrast on dark graphite surfaces). */
val ReferenceGraphiteColors = DapColorScheme(
    bg = Color(0xFF0C0D10),
    surface = Color(0xFF121419),
    elevated = Color(0xFF161920),
    border = Color(0x18FFFFFF),
    borderSubtle = Color(0x10FFFFFF),
    gold = Color(0xFFD4A853),
    goldHighlight = Color(0xFFE7C273),
    goldMuted = Color(0x24D4A853),
    onGold = Color(0xFF0C0D10),
    emerald = Color(0xFF34D399),
    emeraldMuted = Color(0x2034D399),
    cyan = Color(0xFF38BDF8),
    cyanMuted = Color(0x2038BDF8),
    amber = Color(0xFFF59E0B),
    amberMuted = Color(0x22F59E0B),
    danger = Color(0xFFEF4444),
    dangerMuted = Color(0x22EF4444),
    onDanger = Color(0xFFF8FAFC),
    textPrimary = Color(0xFFECEEF2),
    textSecondary = Color(0xFFA7AEBC),
    textMuted = Color(0xFF7D8596),
    scrim = Color(0xB8000000),
    mediaOverlayScrim = Color(0xCC0C0D10),
    waveformUnplayed = Color(0x33FFFFFF),
    waveformRail = Color(0x22FFFFFF),
    waveformHairline = Color(0x16FFFFFF),
    isPureBlack = false,
)

/** V02 Pure Black palette (#000000 1.0x overdraw, crisp borders, WCAG AA/AAA text contrast). */
val PureBlackColors = DapColorScheme(
    bg = Color(0xFF000000),
    surface = Color(0xFF090B0E),
    elevated = Color(0xFF11141B),
    border = Color(0x24FFFFFF),
    borderSubtle = Color(0x16FFFFFF),
    gold = Color(0xFFD4A853),
    goldHighlight = Color(0xFFECC97C),
    goldMuted = Color(0x28D4A853),
    onGold = Color(0xFF000000),
    emerald = Color(0xFF34D399),
    emeraldMuted = Color(0x2434D399),
    cyan = Color(0xFF38BDF8),
    cyanMuted = Color(0x2438BDF8),
    amber = Color(0xFFF59E0B),
    amberMuted = Color(0x26F59E0B),
    danger = Color(0xFFEF4444),
    dangerMuted = Color(0x26EF4444),
    onDanger = Color(0xFFF8FAFC),
    textPrimary = Color(0xFFECEEF2),
    textSecondary = Color(0xFFA7AEBC),
    textMuted = Color(0xFF7D8596),
    scrim = Color(0xD6000000),
    mediaOverlayScrim = Color(0xD9000000),
    waveformUnplayed = Color(0x42FFFFFF),
    waveformRail = Color(0x30FFFFFF),
    waveformHairline = Color(0x22FFFFFF),
    isPureBlack = true,
)

val LocalDapColors = staticCompositionLocalOf { ReferenceGraphiteColors }

/**
 * Ergonomic accessor for the active [DapColorScheme].
 *
 * UI screens may read `DapColors.bg`, `DapColors.gold`, or `DapColors.current.surface`.
 */
object DapColors {
    val current: DapColorScheme
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current

    val bg: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.bg

    val surface: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.surface

    val elevated: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.elevated

    val border: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.border

    val borderSubtle: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.borderSubtle

    val gold: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.gold

    val goldHighlight: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.goldHighlight

    val goldMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.goldMuted

    val onGold: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.onGold

    val emerald: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.emerald

    val emeraldMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.emeraldMuted

    val cyan: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.cyan

    val cyanMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.cyanMuted

    val amber: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.amber

    val amberMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.amberMuted

    val danger: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.danger

    val dangerMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.dangerMuted

    val onDanger: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.onDanger

    val textPrimary: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.textPrimary

    val textSecondary: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.textSecondary

    val textMuted: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.textMuted

    val scrim: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.scrim

    val mediaOverlayScrim: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.mediaOverlayScrim

    val waveformUnplayed: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.waveformUnplayed

    val waveformRail: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.waveformRail

    val waveformHairline: Color
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.waveformHairline

    val isPureBlack: Boolean
        @Composable
        @ReadOnlyComposable
        get() = LocalDapColors.current.isPureBlack
}

const val TABULAR_NUMS_FEATURE: String = "tnum"

/** Compact 375x667dp (4.7-inch DAP screen) 5-tier typography (11 / 12 / 13 / 15 / 18sp) with strict `tnum`. */
object DapTypography {
    val tabularClock = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 14.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    )

    val tabularSpec = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.SemiBold,
        fontSize = 11.sp,
        lineHeight = 14.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    )

    val tabularMetric = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Bold,
        fontSize = 15.sp,
        lineHeight = 20.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    )

    val tabularHero = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Bold,
        fontSize = 22.sp,
        lineHeight = 28.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    )
}

private val DapMaterialTypography = Typography(
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 18.sp,
        lineHeight = 24.sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 15.sp,
        lineHeight = 20.sp,
    ),
    titleSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 13.sp,
        lineHeight = 18.sp,
    ),
    bodyLarge = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 15.sp,
        lineHeight = 21.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 13.sp,
        lineHeight = 18.sp,
    ),
    bodySmall = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    labelLarge = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 14.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    ),
    labelSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 14.sp,
        fontFeatureSettings = TABULAR_NUMS_FEATURE,
    ),
)

@Composable
fun HiResDapTheme(
    pureBlackMode: Boolean = false,
    content: @Composable () -> Unit,
) {
    val dapColors = if (pureBlackMode) PureBlackColors else ReferenceGraphiteColors
    val materialScheme = darkColorScheme(
        primary = dapColors.gold,
        onPrimary = dapColors.onGold,
        primaryContainer = dapColors.goldMuted,
        onPrimaryContainer = dapColors.gold,
        secondary = dapColors.emerald,
        onSecondary = dapColors.onGold,
        secondaryContainer = dapColors.emeraldMuted,
        onSecondaryContainer = dapColors.emerald,
        tertiary = dapColors.cyan,
        onTertiary = dapColors.onGold,
        background = dapColors.bg,
        onBackground = dapColors.textPrimary,
        surface = dapColors.surface,
        onSurface = dapColors.textPrimary,
        surfaceVariant = dapColors.elevated,
        onSurfaceVariant = dapColors.textSecondary,
        outline = dapColors.border,
        outlineVariant = dapColors.borderSubtle,
        error = dapColors.danger,
        onError = dapColors.onDanger,
        errorContainer = dapColors.dangerMuted,
        onErrorContainer = dapColors.danger,
    )

    CompositionLocalProvider(LocalDapColors provides dapColors) {
        MaterialTheme(
            colorScheme = materialScheme,
            typography = DapMaterialTypography,
            content = content,
        )
    }
}
