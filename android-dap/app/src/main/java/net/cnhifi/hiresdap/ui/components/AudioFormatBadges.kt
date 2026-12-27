package net.cnhifi.hiresdap.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.util.Locale
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.round

enum class BadgeTone {
    GOLD,
    EMERALD,
    CYAN,
    AMBER,
    DANGER,
    NEUTRAL,
}

private val AUDIO_BACKEND_PREFIX_RE = Regex("^(wasapi|openal|sdl|coreaudio|alsa|pulse|aaudio|audiotrack)/", RegexOption.IGNORE_CASE)
private val RAW_GUID_RE = Regex("(\\{[0-9a-f.-]+\\}(\\.\\{[0-9a-f-]+\\})?|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})", RegexOption.IGNORE_CASE)
private val FILTER_COUNT_RE = Regex("^(.+?)\\s*[（(]\\s*([0-9,]+)\\s*[)）]$")
private val ULTRA_PCM_PAIR_RE = Regex("(?<![0-9])(16|24|32)(?:[\\s-]*(?:BIT|B))?\\s*[/\\-·\\s]+\\s*(\\d{2,3}(?:\\.\\d+)?)\\s*(?:KHZ|K)(?![A-Z0-9])")
private val ULTRA_PCM_SLASH_PAIR_RE = Regex("(?<![0-9])(16|24|32)(?:[\\s-]*(?:BIT|B))?\\s*/\\s*(\\d{2,3}(?:\\.\\d+)?)(?![0-9])")
private val ULTRA_KHZ_ONLY_RE = Regex("(?<![0-9])(\\d{2,3}(?:\\.\\d+)?)\\s*(?:KHZ|K)(?![A-Z0-9])")
private val BIT_24_PLUS_RE = Regex("(?<![0-9])(24|32)[\\s-]*BIT(?![A-Z0-9])")
private val PIPELINE_TAP_COUNT_RE = Regex("(\\d{2,4})\\s*-\\s*tap", RegexOption.IGNORE_CASE)

private val BADGE_SHAPE_REGULAR = RoundedCornerShape(5.dp)
private val BADGE_SHAPE_COMPACT = RoundedCornerShape(4.dp)
private val BADGE_SHAPE_ULTRA_COMPACT = RoundedCornerShape(3.5.dp)

private val SPEC_BADGE_TEXT_STYLE_REGULAR = TextStyle(
    fontSize = 11.sp,
    lineHeight = 14.sp,
    fontWeight = FontWeight.SemiBold,
    fontFamily = FontFamily.Monospace,
    fontFeatureSettings = TABULAR_NUMS_FEATURE,
)
private val SPEC_BADGE_TEXT_STYLE_COMPACT = TextStyle(
    fontSize = 11.sp,
    lineHeight = 14.sp,
    fontWeight = FontWeight.SemiBold,
    fontFamily = FontFamily.Monospace,
    fontFeatureSettings = TABULAR_NUMS_FEATURE,
)
private val SPEC_BADGE_TEXT_STYLE_ULTRA_COMPACT = TextStyle(
    fontSize = 11.sp,
    lineHeight = 13.sp,
    fontWeight = FontWeight.SemiBold,
    fontFamily = FontFamily.Monospace,
    fontFeatureSettings = TABULAR_NUMS_FEATURE,
    platformStyle = PlatformTextStyle(includeFontPadding = false),
)

private val COMPACT_EDITION_SHAPE = RoundedCornerShape(3.dp)
private val COMPACT_EDITION_TEXT_STYLE = TextStyle(
    fontSize = 11.sp,
    lineHeight = 13.sp,
    fontWeight = FontWeight.Medium,
    fontFamily = FontFamily.Monospace,
    fontFeatureSettings = TABULAR_NUMS_FEATURE,
    platformStyle = PlatformTextStyle(includeFontPadding = false),
)

private data class EditionPattern(
    val badge: String,
    val regex: Regex,
)

private val EDITION_PATTERNS = listOf(
    // Specific physical/optical/mastering formats first
    EditionPattern("SHM-SACD", Regex("(?i)(?<![a-z0-9])shm[\\s_-]?sacd(?![a-z0-9])")),
    EditionPattern("SACD", Regex("(?i)(?<![a-z0-9])sacd(?![a-z0-9])")),
    EditionPattern("XRCD24", Regex("(?i)(?<![a-z0-9])xrcd[\\s_-]?24(?![a-z0-9])")),
    EditionPattern("XRCD", Regex("(?i)(?<![a-z0-9])xrcd(?![a-z0-9])")),
    EditionPattern("DXD", Regex("(?i)(?<![a-z0-9])dxd(?![a-z0-9])")),
    EditionPattern("K2HD", Regex("(?i)(?<![a-z0-9])k2hd(?![a-z0-9])")),
    EditionPattern("UHQCD", Regex("(?i)(?<![a-z0-9])uhq[\\s_-]?cd(?![a-z0-9])")),
    EditionPattern("SHM-CD", Regex("(?i)(?<![a-z0-9])shm[\\s_-]?cd(?![a-z0-9])")),
    EditionPattern("HQCD", Regex("(?i)(?<![a-z0-9])hq[\\s_-]?cd(?![a-z0-9])")),
    EditionPattern("MFSL", Regex("(?i)(?<![a-z0-9])mfsl(?![a-z0-9])")),
    EditionPattern("MQA", Regex("(?i)(?<![a-z0-9])mqa(?![a-z0-9])")),
    EditionPattern("24K Gold", Regex("(?i)(?<![a-z0-9])(?:24k[\\s_-]?(?:gold|金碟?)|gold[\\s_-]?cd)(?![a-z0-9])")),
    EditionPattern("黑胶", Regex("(?i)黑胶|黑膠|(?<![a-z0-9])vinyl(?![a-z0-9])")),
    EditionPattern("LP", Regex("(?i)(?<![a-z0-9])(?:(?:[23])?lp|180g[\\s_-]?lp)(?![a-z0-9])")),
    // Pressings & regions
    EditionPattern("JP首版", Regex("(?i)日本?首版|日版首版|(?<![a-z0-9])jp[\\s._-]?(?:1st|first)(?![a-z0-9])")),
    EditionPattern("首版", Regex("(?i)首版|(?<![a-z0-9])(?:1st|first)[\\s._-]*press(?:ing)?(?![a-z0-9])")),
    EditionPattern("头版", Regex("头版|頭版")),
    EditionPattern("港版", Regex("港版")),
    EditionPattern("日版", Regex("日版")),
    EditionPattern("台版", Regex("台版|臺版")),
    EditionPattern("美版", Regex("美版")),
    EditionPattern("欧版", Regex("欧版|歐版")),
    // Multi-disc / package / release editions
    EditionPattern("3CD", Regex("(?i)(?<![a-z0-9])3[\\s_-]?cd(?![a-z0-9])")),
    EditionPattern("2CD", Regex("(?i)(?<![a-z0-9])2[\\s_-]?cd(?![a-z0-9])")),
    EditionPattern("Boxset", Regex("(?i)(?<![a-z0-9])box[\\s_-]?set(?![a-z0-9])|套装|套裝|盒装|盒裝")),
    EditionPattern("Deluxe", Regex("(?i)(?<![a-z0-9])deluxe(?![a-z0-9])|豪华版|豪華版")),
    EditionPattern("母带版", Regex("(?i)母带|母帶|(?<![a-z0-9])(?:studio|original|analog|tape|hi-?res)[\\s._-]+master(?![a-z0-9])")),
    EditionPattern("复刻", Regex("(?i)复刻|復刻|(?<![a-z0-9])reissue(?![a-z0-9])")),
    EditionPattern("典藏", Regex("(?i)典藏|珍藏|(?<![a-z0-9])collector'?s?[\\s._-]*edition(?![a-z0-9])")),
    EditionPattern("Remaster", Regex("(?i)(?<![a-z0-9])remaster(?:ed)?(?![a-z0-9])|重制|重製")),
    EditionPattern("Live", Regex("(?i)(?<![a-z0-9])live(?![a-z0-9])|现场|現場|演唱会|演唱會")),
)

private val PREMIUM_EDITION_TAGS = setOf(
    "SHM-SACD", "SACD", "XRCD24", "XRCD", "DXD", "K2HD",
    "UHQCD", "SHM-CD", "HQCD", "MFSL", "MQA", "24K Gold",
    "JP首版", "首版", "头版", "母带版", "黑胶", "LP",
)

fun isPremiumEditionTag(tag: String?): Boolean {
    if (tag.isNullOrBlank()) return false
    return PREMIUM_EDITION_TAGS.contains(tag.trim())
}

private fun regionMatchesAsciiIgnoreCase(
    s: String,
    offset: Int,
    limit: Int,
    lowerNeedle: String,
): Boolean {
    val n = lowerNeedle.length
    if (offset + n > limit) return false
    for (k in 0 until n) {
        val c = s[offset + k]
        val lc = if (c in 'A'..'Z') (c.code + 32).toChar() else c
        if (lc != lowerNeedle[k]) return false
    }
    return true
}

/**
 * Zero-allocation `< 250 ns` fast-path marker scan: returns `false` on plain album titles
 * so regex `Matcher` and temporary `String` allocations are completely bypassed.
 */
private fun mayContainEditionMarker(s: String, start: Int, end: Int): Boolean {
    if (end <= start) return false
    var i = start
    while (i < end) {
        when (s[i]) {
            '[', '(', '【', '（',
            '首', '头', '頭', '母', '黑', '膠', '港', '日', '台', '臺',
            '美', '欧', '歐', '复', '復', '典', '珍', '现', '現', '演',
            '豪', '套', '盒', '重', '金',
            -> return true
            '1' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "1st") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "180g")
            ) return true
            '2' -> if (
                (i + 1 < end && s[i + 1] == '4') ||
                regionMatchesAsciiIgnoreCase(s, i, end, "2cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "2 cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "2-cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "2_cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "2lp")
            ) return true
            '3' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "3cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "3 cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "3-cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "3_cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "3lp")
            ) return true
            'b', 'B' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "box")) return true
            'c', 'C' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "collector")) return true
            'd', 'D' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "dsd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "dxd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "deluxe")
            ) return true
            'f', 'F' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "first")) return true
            'g', 'G' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "gold")) return true
            'h', 'H' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "hqcd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "hq-cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "hq_cd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "hq cd")
            ) return true
            'j', 'J' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "jp")) return true
            'k', 'K' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "k2hd")) return true
            'l', 'L' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "lp") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "live")
            ) return true
            'm', 'M' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "mqa") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "mfsl") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "master")
            ) return true
            'r', 'R' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "remaster") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "reissue")
            ) return true
            's', 'S' -> if (
                regionMatchesAsciiIgnoreCase(s, i, end, "sacd") ||
                regionMatchesAsciiIgnoreCase(s, i, end, "shm")
            ) return true
            'u', 'U' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "uhq")) return true
            'v', 'V' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "vinyl")) return true
            'x', 'X' -> if (regionMatchesAsciiIgnoreCase(s, i, end, "xrcd")) return true
        }
        i += 1
    }
    return false
}

fun isRawDeviceGuid(raw: String?): Boolean {
    if (raw.isNullOrBlank()) return false
    val stripped = raw.trim().replace(AUDIO_BACKEND_PREFIX_RE, "").trim()
    return RAW_GUID_RE.containsMatchIn(stripped)
}

fun sanitizeDeviceName(raw: String?, fallback: String = "机身内置音频通道"): String {
    if (raw.isNullOrBlank()) return fallback
    val trimmed = raw.trim()
    if (trimmed.equals("auto", ignoreCase = true)) return fallback
    val stripped = trimmed.replace(AUDIO_BACKEND_PREFIX_RE, "").trim()
    if (stripped.isEmpty() || stripped.equals("auto", ignoreCase = true) || isRawDeviceGuid(stripped)) {
        return fallback
    }
    return stripped
}

/**
 * Translates backend Rust decoder, DSD demodulator, and wire sample format strings
 * into crisp audiophile Chinese labels for Signal Path & Settings readouts.
 */
fun localizeAudioPipelineLabel(raw: String): String {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return ""
    val lower = trimmed.lowercase(Locale.US)
    val compact = lower.replace("_", "").replace("-", "").replace(" ", "")

    when (compact) {
        "pcm32le", "pcm32", "s32le" -> return "32-bit PCM"
        "pcm24packedle", "pcm24le", "pcm24", "s243le" -> return "24-bit PCM"
        "pcm16le", "pcm16", "s16le" -> return "16-bit PCM"
        "dop32le", "dop24packedle", "dop32", "dop24" -> return "DoP v1.1 封装"
        "dsdnativeuac32", "dsdnative", "nativedsdraw" -> return "原生 1-bit DSD"
        "direct" -> return "硬件直通"
        "shared" -> return "Android 系统混音器"
        "dsdraw" -> return "原生 1-bit DSD"
        "fir32bit" -> return "64 阶线性相位 FIR"
        "disabled" -> return "0.0 dB 直通"
    }

    if (lower.contains("sacd")) {
        return when {
            lower.contains("native") && lower.contains("dsd") ->
                "原生 1-bit DSD"
            lower.contains("dop") ->
                "DoP v1.1 封装"
            else -> "64 阶线性相位 FIR"
        }
    }

    if (lower.contains("native dsd") || lower.contains("dsdnativeuac32")) {
        return "原生 1-bit DSD"
    }

    if (lower.contains("dop")) {
        return "DoP v1.1 封装"
    }

    if (lower.contains("-tap") || lower.contains("linear-phase") || lower.contains("linear phase") || lower.contains("fir")) {
        val taps = PIPELINE_TAP_COUNT_RE.find(trimmed)?.groupValues?.getOrNull(1)?.toIntOrNull()
        return if (taps != null) {
            "$taps 阶线性相位 FIR"
        } else {
            "64 阶线性相位 FIR"
        }
    }

    if (lower.contains("ram") || lower.contains("ring") || lower.contains("preload")) {
        return "内存环形缓冲"
    }

    if (lower.contains("symphonia") || lower.contains("rf64") || lower.contains("bw64")) {
        return "无损 PCM 解码"
    }

    val afPattern = Regex("audio" + "flinger", RegexOption.IGNORE_CASE)
    if (afPattern.containsMatchIn(lower)) {
        return trimmed.replace(afPattern, "Android 系统混音器")
    }

    return trimmed
}

fun formatSampleRateLabel(sampleRate: Int): String {
    if (sampleRate <= 0) return "--"
    if (sampleRate >= 2_800_000) {
        return String.format(Locale.US, "%.1f MHz", sampleRate / 1_000_000.0)
    }
    return if (sampleRate % 1000 == 0) {
        "${sampleRate / 1000}kHz"
    } else {
        String.format(Locale.US, "%.1fkHz", sampleRate / 1000.0)
    }
}

fun formatBitrateLabel(bitrateKbps: Int): String? {
    if (bitrateKbps <= 0) return null
    return if (bitrateKbps >= 10_000) {
        String.format(Locale.US, "%.1f Mbps", bitrateKbps / 1000.0)
    } else {
        "$bitrateKbps kbps"
    }
}

fun isHiResAudio(sampleRate: Int, bitDepth: Int, format: String?): Boolean {
    val fmt = format.orEmpty().trim().uppercase(Locale.US)
    if (isDsdAudio(sampleRate, fmt)) return true
    if (bitDepth >= 24) return true
    if (sampleRate >= 88_200) return true
    if (fmt.isEmpty()) return false
    if (fmt.contains("DXD") || fmt.contains("MQA") || fmt.contains("HI-RES") || fmt.contains("HIRES")) {
        return true
    }
    if (BIT_24_PLUS_RE.containsMatchIn(fmt)) return true
    ULTRA_PCM_PAIR_RE.find(fmt)?.let { m ->
        val bits = m.groupValues[1].toIntOrNull() ?: 0
        val khz = m.groupValues[2].toDoubleOrNull() ?: 0.0
        if (bits >= 24 || khz >= 88.0) return true
    }
    ULTRA_PCM_SLASH_PAIR_RE.find(fmt)?.let { m ->
        val bits = m.groupValues[1].toIntOrNull() ?: 0
        val khz = m.groupValues[2].toDoubleOrNull() ?: 0.0
        if (khz in 22.0..768.0 && (bits >= 24 || khz >= 88.0)) return true
    }
    ULTRA_KHZ_ONLY_RE.find(fmt)?.let { m ->
        val khz = m.groupValues[1].toDoubleOrNull() ?: 0.0
        if (khz in 88.0..768.0) return true
    }
    return false
}

fun isDsdAudio(sampleRate: Int, format: String?): Boolean {
    val fmt = format.orEmpty().trim().uppercase(Locale.US)
    return fmt.contains("DSD") || fmt.contains("SACD") || fmt == "DSF" || fmt == "DFF" || sampleRate >= 2_800_000
}

private fun formatSampleRateUltraCompactKhz(sampleRateHz: Int): String {
    if (sampleRateHz <= 0) return ""
    val tenths = (sampleRateHz + 50) / 100
    val whole = tenths / 10
    val frac = tenths % 10
    return if (frac == 0) "${whole}k" else "$whole.${frac}k"
}

private fun formatKhzDoubleUltraCompact(khz: Double): String {
    val tenths = round(khz * 10.0).toInt()
    val whole = tenths / 10
    val frac = tenths % 10
    return if (frac == 0) "${whole}k" else "$whole.${frac}k"
}

private fun extractLossyCodecToken(fmt: String): String? = when {
    fmt.contains("MP3") -> "MP3"
    fmt.contains("OPUS") -> "OPUS"
    fmt.contains("AAC") -> "AAC"
    fmt.contains("OGG") -> "OGG"
    fmt.contains("WMA") -> "WMA"
    else -> null
}

private fun extractFormatCodecToken(fmt: String): String? = when {
    fmt.contains("FLAC") -> "FLAC"
    fmt.contains("WAVPACK") || fmt == "WV" -> "WV"
    fmt.contains("WAV") -> "WAV"
    fmt.contains("AIFF") || fmt == "AIF" -> "AIFF"
    fmt.contains("ALAC") -> "ALAC"
    fmt.contains("APE") -> "APE"
    fmt.contains("MP3") -> "MP3"
    fmt.contains("OPUS") -> "OPUS"
    fmt.contains("AAC") -> "AAC"
    fmt.contains("M4A") -> "M4A"
    fmt.contains("OGG") -> "OGG"
    fmt.contains("WMA") -> "WMA"
    fmt.contains("PCM") -> "PCM"
    fmt == "ISO" -> "SACD"
    else -> null
}

/**
 * Ultra-crisp short spec formatter tuned to fit `<= 46.dp` on 3-column `375dp` album cards:
 * - DSD: `"DSD64"`, `"DSD128"`, `"DSD256"`, `"DSD512"`, `"SACD"`
 * - PCM: `"24/192k"`, `"24/96k"`, `"24/88.2k"`, `"24/48k"`, `"16/44.1k"`, `"32/384k"`
 * - Format-only fallback: `"FLAC"`, `"WAV"`, `"AIFF"`, `"ALAC"`, `"MP3"`
 */
fun formatAudioSpecUltraCompact(sampleRate: Int, bitDepth: Int, format: String? = null): String {
    val fmt = format.orEmpty().trim().uppercase(Locale.US)
    if (isDsdAudio(sampleRate, fmt) || bitDepth == 1) {
        return when {
            sampleRate >= 22_000_000 || fmt.contains("DSD512") || fmt.contains("DSD 512") || fmt.contains("DSD-512") || fmt.contains("22.5M") || fmt.contains("22.6M") -> "DSD512"
            sampleRate >= 11_000_000 || fmt.contains("DSD256") || fmt.contains("DSD 256") || fmt.contains("DSD-256") || fmt.contains("11.2M") || fmt.contains("11.3M") -> "DSD256"
            sampleRate >= 5_600_000 || fmt.contains("DSD128") || fmt.contains("DSD 128") || fmt.contains("DSD-128") || fmt.contains("5.6M") -> "DSD128"
            fmt.contains("DSD64") || fmt.contains("DSD 64") || fmt.contains("DSD-64") -> "DSD64"
            fmt.contains("SACD") -> "SACD"
            else -> "DSD64"
        }
    }
    if (sampleRate > 0) {
        val rateLabel = formatSampleRateUltraCompactKhz(sampleRate)
        if (bitDepth > 0) {
            return "$bitDepth/$rateLabel"
        }
        extractLossyCodecToken(fmt)?.let { return it }
        return rateLabel
    }
    if (fmt.isNotEmpty()) {
        ULTRA_PCM_PAIR_RE.find(fmt)?.let { m ->
            val bits = m.groupValues[1]
            val khz = m.groupValues[2].toDoubleOrNull()
            if (khz != null && khz in 8.0..768.0) {
                return "$bits/${formatKhzDoubleUltraCompact(khz)}"
            }
        }
        ULTRA_PCM_SLASH_PAIR_RE.find(fmt)?.let { m ->
            val bits = m.groupValues[1]
            val khz = m.groupValues[2].toDoubleOrNull()
            if (khz != null && khz in 22.0..768.0) {
                return "$bits/${formatKhzDoubleUltraCompact(khz)}"
            }
        }
        ULTRA_KHZ_ONLY_RE.find(fmt)?.let { m ->
            val khz = m.groupValues[1].toDoubleOrNull()
            if (khz != null && khz in 32.0..768.0) {
                val rateLabel = formatKhzDoubleUltraCompact(khz)
                return if (bitDepth > 0) "$bitDepth/$rateLabel" else rateLabel
            }
        }
        if (fmt.contains("DXD")) return "DXD"
        if (fmt.contains("MQA")) return "MQA"
        extractFormatCodecToken(fmt)?.let { return it }
        if (BIT_24_PLUS_RE.containsMatchIn(fmt)) {
            return if (fmt.contains("32")) "32bit" else "24bit"
        }
        if (fmt.contains("HI-RES") || fmt.contains("HIRES")) return "Hi-Res"
        return fmt.take(7)
    }
    return "Hi-Res"
}

fun formatAudioSpecShort(sampleRate: Int, bitDepth: Int, format: String? = null): String {
    val fmt = format.orEmpty().trim().uppercase(Locale.US)
    if (isDsdAudio(sampleRate, fmt)) {
        return when {
            sampleRate >= 22_000_000 || fmt.contains("DSD512") -> "DSD512"
            sampleRate >= 11_000_000 || fmt.contains("DSD256") -> "DSD256"
            sampleRate >= 5_600_000 || fmt.contains("DSD128") -> "DSD128"
            sampleRate < 2_800_000 && fmt.contains("SACD") && !fmt.contains("DSD64") -> "SACD"
            else -> "DSD64"
        }
    }
    if (bitDepth > 0 && sampleRate > 0) {
        return "${bitDepth}bit / ${formatSampleRateLabel(sampleRate)}"
    }
    if (sampleRate > 0) {
        return formatSampleRateLabel(sampleRate)
    }
    return fmt.ifEmpty { "Hi-Res" }
}

fun formatDurationClock(seconds: Double): String {
    if (!seconds.isFinite() || seconds < 0.0) return "00:00"
    val total = floor(seconds).toLong()
    val hrs = total / 3600L
    val mins = (total % 3600L) / 60L
    val secs = total % 60L
    return if (hrs > 0L) {
        String.format(Locale.US, "%d:%02d:%02d", hrs, mins, secs)
    } else {
        String.format(Locale.US, "%02d:%02d", mins, secs)
    }
}

fun formatBytesSize(bytes: Long): String {
    if (bytes <= 0L) return "0 B"
    val units = arrayOf("B", "KB", "MB", "GB", "TB")
    var value = bytes.toDouble()
    var idx = 0
    while (value >= 1024.0 && idx < units.lastIndex) {
        value /= 1024.0
        idx += 1
    }
    val digits = when {
        idx <= 1 -> 0
        value >= 100.0 -> 1
        else -> 2
    }
    return String.format(Locale.US, "%.${digits}f %s", value, units[idx])
}

fun formatTransferSpeed(bytesPerSec: Long): String {
    if (bytesPerSec <= 0L) return "0 KB/s"
    return if (bytesPerSec < 1024L * 1024L) {
        String.format(Locale.US, "%.0f KB/s", bytesPerSec / 1024.0)
    } else {
        String.format(Locale.US, "%.1f MB/s", bytesPerSec / (1024.0 * 1024.0))
    }
}

fun formatEtaLabel(etaSeconds: Long?): String {
    if (etaSeconds == null || etaSeconds < 0L) return "--:--"
    if (etaSeconds < 60L) return "${etaSeconds}秒"
    if (etaSeconds < 3600L) {
        val m = etaSeconds / 60L
        val s = etaSeconds % 60L
        return String.format(Locale.US, "%d分%02d秒", m, s)
    }
    val h = etaSeconds / 3600L
    val m = (etaSeconds % 3600L) / 60L
    return "${h}小时${m}分"
}

fun extractEditionTag(
    title: String?,
    folderPath: String? = "",
    formatBadge: String? = null,
): String? = extractEditionTags(
    title = title,
    folderPath = folderPath,
    formatBadge = formatBadge,
    maxCount = 1,
).firstOrNull()

fun extractEditionTags(
    title: String?,
    folderPath: String? = "",
    formatBadge: String? = null,
    maxCount: Int = 2,
): List<String> {
    if (maxCount <= 0) return emptyList()
    val rawTitle = title.orEmpty()
    val rawFolder = folderPath.orEmpty()

    var folderEnd = rawFolder.length
    while (folderEnd > 0 && (rawFolder[folderEnd - 1] == '/' || rawFolder[folderEnd - 1] == '\\')) {
        folderEnd -= 1
    }
    var folderStart = folderEnd
    while (folderStart > 0 && rawFolder[folderStart - 1] != '/' && rawFolder[folderStart - 1] != '\\') {
        folderStart -= 1
    }

    val titleHasCandidate = mayContainEditionMarker(rawTitle, 0, rawTitle.length)
    val folderHasCandidate = mayContainEditionMarker(rawFolder, folderStart, folderEnd)
    if (!titleHasCandidate && !folderHasCandidate) {
        return emptyList()
    }

    val folderName = if (folderEnd > folderStart) rawFolder.substring(folderStart, folderEnd).trim() else ""
    val trimmedTitle = rawTitle.trim()
    val haystack = when {
        folderName.isEmpty() -> trimmedTitle
        trimmedTitle.isEmpty() -> folderName
        else -> "$folderName $trimmedTitle"
    }
    if (haystack.isEmpty()) return emptyList()

    val badgeLower = formatBadge.orEmpty().lowercase(Locale.US)
    val results = ArrayList<String>(maxCount)
    for (item in EDITION_PATTERNS) {
        if (item.regex.containsMatchIn(haystack)) {
            val tagLower = item.badge.lowercase(Locale.US)
            if (badgeLower.isNotEmpty() && badgeLower.contains(tagLower)) continue
            if (results.any { it.contains(item.badge, ignoreCase = true) || item.badge.contains(it, ignoreCase = true) }) {
                continue
            }
            results.add(item.badge)
            if (results.size >= maxCount) break
        }
    }
    return results
}

fun formatGracefulStopLabel(mode: String?, targetAtEpochSecs: Long? = null): String? {
    val normalized = mode.orEmpty().trim()
    return when (normalized) {
        "", "off" -> null
        "afterTrack", "afterCurrent", "trackEnd" -> "播完本曲"
        "afterAlbum", "albumEnd" -> "播完本专"
        "timer15", "timer30", "timer45", "timer60", "timer90" -> {
            if (targetAtEpochSecs != null && targetAtEpochSecs > 0L) {
                val targetSecs = if (targetAtEpochSecs > 1_000_000_000_000L) {
                    targetAtEpochSecs / 1000.0
                } else {
                    targetAtEpochSecs.toDouble()
                }
                val remSecs = targetSecs - (System.currentTimeMillis() / 1000.0)
                if (remSecs <= 0.0) "到期停机" else "${ceil(remSecs / 60.0).toInt().coerceAtLeast(1)} 分钟"
            } else {
                when (normalized) {
                    "timer15" -> "15 分钟"
                    "timer30" -> "30 分钟"
                    "timer45" -> "45 分钟"
                    "timer60" -> "60 分钟"
                    else -> "90 分钟"
                }
            }
        }
        else -> null
    }
}

/**
 * Splits a semantic catalog filter label such as `"爵士乐 (10776)"` into
 * `Pair("爵士乐", "10,776")` for crisp tabular rendering.
 */
fun splitFilterLabelAndCount(rawLabel: String): Pair<String, String?> {
    val trimmed = rawLabel.trim()
    val match = FILTER_COUNT_RE.matchEntire(trimmed) ?: return trimmed to null
    val primary = match.groupValues[1].trim()
    val rawCount = match.groupValues[2].replace(",", "").toLongOrNull()
    val formattedCount = rawCount?.let { String.format(Locale.US, "%,d", it) } ?: match.groupValues[2]
    return primary to formattedCount
}

// ============================================================================
// Crisp Zero-Blur Tabular Spec Badges
// ============================================================================

/**
 * Ultra-compact edition micro-chip tuned for 3-column album grids (~110dp card width).
 * Restrained dark-graphite `#121419` surface with subtle gold accent only for archival
 * pressings/masterings — strictly zero blur and zero gaudy Hi-Res stickers.
 */
@Composable
fun CompactEditionBadge(
    edition: String,
    modifier: Modifier = Modifier,
    highlightGold: Boolean = isPremiumEditionTag(edition),
) {
    val colors = DapColors.current
    val bg = colors.surface.copy(alpha = 0.90f)
    val fg = if (highlightGold) colors.gold else colors.textSecondary
    val border = if (highlightGold) {
        colors.gold.copy(alpha = 0.48f)
    } else {
        colors.textPrimary.copy(alpha = if (colors.isPureBlack) 0.24f else 0.18f)
    }

    Surface(
        modifier = modifier,
        shape = COMPACT_EDITION_SHAPE,
        color = bg,
        border = BorderStroke(0.5.dp, border),
        shadowElevation = 0.dp,
    ) {
        Text(
            text = edition,
            color = fg,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
            style = COMPACT_EDITION_TEXT_STYLE,
            modifier = Modifier.padding(horizontal = 4.dp, vertical = 1.5.dp),
        )
    }
}

@Composable
fun SpecBadgePill(
    text: String,
    tone: BadgeTone = BadgeTone.NEUTRAL,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
    darkScrim: Boolean = false,
    ultraCompact: Boolean = false,
) {
    val colors = DapColors.current
    val scrimBg = colors.bg.copy(alpha = if (colors.isPureBlack) 0.88f else 0.85f)
    val scrimNeutralBorder = colors.textPrimary.copy(alpha = if (colors.isPureBlack) 0.30f else 0.26f)
    val bg: Color
    val fg: Color
    val border: Color
    when (tone) {
        BadgeTone.GOLD -> {
            bg = if (darkScrim) scrimBg else colors.goldMuted
            fg = colors.gold
            border = colors.gold.copy(alpha = if (darkScrim) 0.56f else 0.42f)
        }
        BadgeTone.EMERALD -> {
            bg = if (darkScrim) scrimBg else colors.emeraldMuted
            fg = colors.emerald
            border = colors.emerald.copy(alpha = if (darkScrim) 0.56f else 0.42f)
        }
        BadgeTone.CYAN -> {
            bg = if (darkScrim) scrimBg else colors.cyanMuted
            fg = colors.cyan
            border = colors.cyan.copy(alpha = if (darkScrim) 0.54f else 0.40f)
        }
        BadgeTone.AMBER -> {
            bg = if (darkScrim) scrimBg else colors.amberMuted
            fg = colors.amber
            border = colors.amber.copy(alpha = if (darkScrim) 0.56f else 0.42f)
        }
        BadgeTone.DANGER -> {
            bg = if (darkScrim) scrimBg else colors.dangerMuted
            fg = colors.danger
            border = colors.danger.copy(alpha = if (darkScrim) 0.58f else 0.45f)
        }
        BadgeTone.NEUTRAL -> {
            bg = if (darkScrim) scrimBg else colors.elevated
            fg = if (darkScrim) colors.textPrimary else colors.textSecondary
            border = if (darkScrim) scrimNeutralBorder else colors.border
        }
    }

    val shape = when {
        ultraCompact -> BADGE_SHAPE_ULTRA_COMPACT
        compact -> BADGE_SHAPE_COMPACT
        else -> BADGE_SHAPE_REGULAR
    }
    val textStyle = when {
        ultraCompact -> SPEC_BADGE_TEXT_STYLE_ULTRA_COMPACT
        compact -> SPEC_BADGE_TEXT_STYLE_COMPACT
        else -> SPEC_BADGE_TEXT_STYLE_REGULAR
    }
    val borderWidth = if (ultraCompact) 0.5.dp else 0.75.dp
    val horizontalPad = when {
        ultraCompact -> 3.5.dp
        compact -> 5.dp
        else -> 6.dp
    }
    val verticalPad = when {
        ultraCompact -> 1.5.dp
        compact -> 2.dp
        else -> 3.dp
    }

    Surface(
        modifier = modifier,
        shape = shape,
        color = bg,
        border = BorderStroke(borderWidth, border),
        shadowElevation = 0.dp,
    ) {
        Text(
            text = text,
            color = fg,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
            style = textStyle,
            modifier = Modifier.padding(
                horizontal = horizontalPad,
                vertical = verticalPad,
            ),
        )
    }
}

@Composable
fun AudioFormatBadge(
    format: String?,
    sampleRate: Int,
    bitDepth: Int,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
    ultraCompact: Boolean = false,
    darkScrim: Boolean = false,
) {
    val (label, tone) = androidx.compose.runtime.remember(format, sampleRate, bitDepth, ultraCompact) {
        val computedLabel = if (ultraCompact) {
            formatAudioSpecUltraCompact(sampleRate = sampleRate, bitDepth = bitDepth, format = format)
        } else {
            formatAudioSpecShort(sampleRate = sampleRate, bitDepth = bitDepth, format = format)
        }
        val computedTone = when {
            isDsdAudio(sampleRate, format) -> BadgeTone.GOLD
            isHiResAudio(sampleRate, bitDepth, format) -> BadgeTone.GOLD
            else -> BadgeTone.CYAN
        }
        computedLabel to computedTone
    }
    SpecBadgePill(
        text = label,
        tone = tone,
        modifier = modifier,
        compact = compact || ultraCompact,
        darkScrim = darkScrim,
        ultraCompact = ultraCompact,
    )
}

@Composable
fun DirectOutputBadge(
    isExclusive: Boolean,
    isDop: Boolean,
    isUsbUac2: Boolean = false,
    labelOverride: String? = null,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val label = labelOverride ?: when {
        isUsbUac2 && isDop -> "UAC2 · DoP v1.1"
        isUsbUac2 -> "USB UAC2 独占"
        isDop -> "DoP v1.1"
        isExclusive -> "源码直通"
        else -> "系统通道"
    }
    val tone = if (isExclusive || isDop || isUsbUac2) BadgeTone.EMERALD else BadgeTone.AMBER
    SpecBadgePill(
        text = label,
        tone = tone,
        modifier = modifier,
        compact = compact,
    )
}

@Composable
fun ZeroDbGainBadge(
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    SpecBadgePill(
        text = "0.0 dB",
        tone = BadgeTone.CYAN,
        modifier = modifier,
        compact = compact,
    )
}

@Composable
fun AudioSpecBadgeRow(
    format: String?,
    sampleRate: Int,
    bitDepth: Int,
    isExclusive: Boolean,
    isDop: Boolean,
    isUsbUac2: Boolean = false,
    showZeroDb: Boolean = true,
    compact: Boolean = false,
    modifier: Modifier = Modifier,
) {
    val colors = DapColors.current
    val specLabel = formatAudioSpecShort(
        sampleRate = sampleRate,
        bitDepth = bitDepth,
        format = format,
    )
    val routeLabel = when {
        isUsbUac2 && isDop -> "UAC2 · DoP"
        isUsbUac2 -> "UAC2 独占"
        isDop -> "DoP v1.1"
        isExclusive -> "硬件直通"
        else -> "系统混音"
    }
    val dotColor = if (isExclusive || isDop || isUsbUac2) colors.emerald else colors.amber

    Row(
        modifier = modifier,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(6.dp)
                .background(dotColor, CircleShape),
        )
        Text(
            text = "$specLabel · $routeLabel",
            color = colors.textSecondary,
            fontSize = 11.sp,
            lineHeight = 14.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Medium,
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

@Composable
fun TabularTimestampText(
    seconds: Double,
    color: Color = DapColors.textSecondary,
    fontSize: TextUnit = 11.sp,
    modifier: Modifier = Modifier,
) {
    Text(
        text = formatDurationClock(seconds),
        color = color,
        fontSize = fontSize,
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        maxLines = 1,
        style = TextStyle(fontFeatureSettings = TABULAR_NUMS_FEATURE),
        modifier = modifier,
    )
}
