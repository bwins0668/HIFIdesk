package net.cnhifi.hiresdap.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.PlatformTextStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import net.cnhifi.hiresdap.ui.theme.DapColors
import net.cnhifi.hiresdap.ui.theme.TABULAR_NUMS_FEATURE
import java.text.Collator
import java.text.Normalizer
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.abs
import kotlin.math.roundToInt

val ALPHA_BUCKETS: List<String> = listOf(
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M",
    "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z", "#",
)

private val COMPACT_ALPHA_BUCKETS: List<String> = listOf(
    "A", "C", "E", "G", "I", "K", "M", "O", "Q", "S", "U", "W", "Y", "#",
)

private val RAIL_TOUCH_WIDTH = 44.dp
private val RAIL_VISUAL_WIDTH = 20.dp
private val PILL_SIZE = 48.dp
private val PILL_TOUCH_CLEARANCE = 60.dp

private val RAIL_SHAPE = RoundedCornerShape(topStart = 8.dp, bottomStart = 8.dp)
private val PILL_SHAPE = RoundedCornerShape(12.dp)
private val PILL_TEXT_STYLE = TextStyle(
    fontSize = 22.sp,
    fontWeight = FontWeight.Bold,
    fontFamily = FontFamily.Monospace,
    fontFeatureSettings = TABULAR_NUMS_FEATURE,
    platformStyle = PlatformTextStyle(includeFontPadding = false),
)

private fun compactBucketCovers(compactLabel: String, targetBucket: String?): Boolean {
    if (targetBucket == null) return false
    if (compactLabel == "#") return targetBucket == "#"
    val base = compactLabel[0]
    val paired = (base.code + 1).toChar().toString()
    return targetBucket == compactLabel || targetBucket == paired
}

private fun compactBucketAvailable(compactLabel: String, availableBuckets: Set<String>): Boolean {
    if (availableBuckets.isEmpty()) return true
    if (compactLabel == "#") return availableBuckets.contains("#")
    val base = compactLabel[0]
    val paired = (base.code + 1).toChar().toString()
    return availableBuckets.contains(compactLabel) || availableBuckets.contains(paired)
}

/**
 * Zero-dependency Mandarin Pinyin / Traditional HK-TW / Japanese Kana -> A–Z / # indexer
 * aligned with Rust `pinyin_sort.rs`, with polyphone phrase overrides and per-char memoization.
 */
object PinyinAlphaIndexer {
    private val standardAnchors: List<Pair<String, String>> = listOf(
        "A" to "阿",
        "B" to "芭",
        "C" to "擦",
        "D" to "搭",
        "E" to "蛾",
        "F" to "发",
        "G" to "噶",
        "H" to "哈",
        "J" to "击",
        "K" to "喀",
        "L" to "垃",
        "M" to "妈",
        "N" to "拿",
        "O" to "哦",
        "P" to "啪",
        "Q" to "期",
        "R" to "然",
        "S" to "撒",
        "T" to "塌",
        "W" to "挖",
        "X" to "昔",
        "Y" to "压",
        "Z" to "匝",
    )

    private val specialLatinMap: HashMap<Char, String> = hashMapOf(
        'Æ' to "A", 'æ' to "A",
        'Đ' to "D", 'đ' to "D",
        'Ð' to "D", 'ð' to "D",
        'Ł' to "L", 'ł' to "L",
        'Ø' to "O", 'ø' to "O",
        'Œ' to "O", 'œ' to "O",
        'ß' to "S", 'ẞ' to "S",
        'Þ' to "T", 'þ' to "T",
    )

    /**
     * Longest-first polyphone phrase rules matching Mandarin music terms and surnames.
     * Checked with zero-allocation `regionMatches` prior to single-char lookup.
     */
    private val polyphonePrefixRules: Array<Pair<String, String>> = arrayOf(
        // Music & multi-character phrases (yuè / chóng / zhòng / dàn / tán / diào / tiáo)
        "音乐" to "Y", "音樂" to "Y",
        "乐队" to "Y", "樂隊" to "Y",
        "乐团" to "Y", "樂團" to "Y",
        "乐曲" to "Y", "樂曲" to "Y",
        "乐章" to "Y", "樂章" to "Y",
        "乐府" to "Y", "樂府" to "Y",
        "乐谱" to "Y", "樂譜" to "Y",
        "乐器" to "Y", "樂器" to "Y",
        "乐理" to "Y", "樂理" to "Y",
        "乐坛" to "Y", "樂壇" to "Y",
        "乐迷" to "Y", "樂迷" to "Y",
        "乐园" to "L", "樂園" to "L",
        "乐山" to "L", "樂山" to "L",
        "乐高" to "L", "樂高" to "L",
        "重庆" to "C", "重慶" to "C",
        "重奏" to "C", "重唱" to "C",
        "重逢" to "C", "重温" to "C", "重溫" to "C",
        "重新" to "C", "重复" to "C", "重複" to "C",
        "重阳" to "C", "重陽" to "C",
        "重点" to "Z", "重點" to "Z",
        "重要" to "Z", "重力" to "Z", "重量" to "Z",
        // 朴 (piáo / pǔ)
        "朴树" to "P", "朴樹" to "P",
        "朴孝信" to "P", "朴正炫" to "P", "朴信惠" to "P",
        "朴智妍" to "P", "朴彩英" to "P", "朴宰范" to "P", "朴宰範" to "P",
        "朴志胤" to "P", "朴轸永" to "P", "朴軫永" to "P",
        // 单 / 單 (shàn surname vs dān)
        "单依纯" to "S", "單依純" to "S",
        "单田芳" to "S", "單田芳" to "S",
        "单小源" to "S", "單小源" to "S",
        "单色凌" to "S", "單色凌" to "S",
        "单于" to "S", "單于" to "S",
        "单曲" to "D", "單曲" to "D",
        "单车" to "D", "單車" to "D",
        "单身" to "D", "單身" to "D",
        "单恋" to "D", "單戀" to "D",
        "单独" to "D", "單獨" to "D",
        "单人" to "D", "單人" to "D",
        // 区 / 區 (ōu surname vs qū)
        "区瑞强" to "O", "區瑞強" to "O",
        "区文诗" to "O", "區文詩" to "O",
        "区别" to "Q", "區別" to "Q",
        "区域" to "Q", "區域" to "Q",
        "区间" to "Q", "區間" to "Q",
        // 查 (zhā surname vs chá)
        "查良镛" to "Z", "查良鏞" to "Z",
        "查可欣" to "Z", "查干" to "Z",
        "查尔斯" to "C", "查爾斯" to "C",
        "查理" to "C", "查询" to "C", "查詢" to "C",
        // 曾 (zēng surname vs céng)
        "曾经" to "C", "曾經" to "C",
        "曾几何时" to "C", "曾幾何時" to "C",
        // 解 (xiè surname vs jiě)
        "解晓东" to "X", "解曉東" to "X",
        "解小东" to "X", "解小東" to "X",
        "解学东" to "X", "解學東" to "X",
        "解脱" to "J", "解脫" to "J",
        "解忧" to "J", "解憂" to "J",
        "解放" to "J", "解决" to "J", "解決" to "J",
        "解读" to "J", "解讀" to "J",
        "解释" to "J", "解釋" to "J",
        // 陶喆 / 仇 / 调 / 弹 / 长 / 传
        "陶喆" to "T",
        "仇云峰" to "Q", "仇雲峰" to "Q", "仇英" to "Q",
        "仇恨" to "C", "仇人" to "C",
        "调音" to "T", "調音" to "T",
        "调皮" to "T", "調皮" to "T",
        "调子" to "D", "調子" to "D",
        "弹琴" to "T", "彈琴" to "T",
        "弹唱" to "T", "彈唱" to "T",
        "弹吉他" to "T", "彈吉他" to "T",
        "弹幕" to "D", "彈幕" to "D",
        "长大" to "Z", "長大" to "Z",
        "成长" to "C", "成長" to "C",
        "长亭" to "C", "長亭" to "C",
        "长城" to "C", "長城" to "C",
        "长江" to "C", "長江" to "C",
        "长夜" to "C", "長夜" to "C",
        "长安" to "C", "長安" to "C",
        "长歌" to "C", "長歌" to "C",
        "传记" to "Z", "傳記" to "Z",
        "传奇" to "C", "傳奇" to "C",
        "传说" to "C", "傳說" to "C",
        "传统" to "C", "傳統" to "C",
        "朝代" to "C", "朝向" to "C",
        "朝阳" to "Z", "朝陽" to "Z",
        "朝霞" to "Z", "朝夕" to "Z", "朝暮" to "Z",
    )

    /**
     * Explicit Traditional HK/TW + polyphone single-character initial buckets so
     * stripped Android/DAP ICU collators never dump common Chinese artists/titles into `Z`/`#`.
     */
    private val explicitCjkBuckets: HashMap<Char, String> = HashMap<Char, String>(512).apply {
        fun add(bucket: String, chars: String) {
            for (ch in chars) {
                put(ch, bucket)
            }
        }
        // Surnames & HK/TW/Mandopop + Classical Traditional characters
        add("A", "愛哀安暗岸")
        add("B", "白百柏寶邊變標別濱冰波博薄伯貝鮑畢")
        add("C", "陳蔡曹曾岑程池崔叢蒼長場塵春潮晨詞傳純錯蔥車產")
        add("D", "鄧戴丁董段竇黨達點電東動獨讀斷對多")
        add("E", "兒二爾恩")
        add("F", "馮范方費樊風飛鳳復繁發訪負粉")
        add("G", "郭顧高龔葛關觀鋼歌國過廣歸桂光")
        add("H", "黃韓何胡侯賀洪華懷歡輝紅黑畫環匯後")
        add("J", "蔣賈姜金江紀靳焦季簡見覺經節進靜舊舉爵傑")
        add("K", "孔康柯開虧寬快")
        add("L", "劉羅盧呂陸廖賴梁黎藍蘭林柳路龍靈麗練離裡裏輪錄綠亂連戀")
        add("M", "馬孟毛梅苗閔莫麥買賣門夢鳴民")
        add("N", "倪聶牛寧農難鳥內")
        add("O", "歐鷗")
        add("P", "潘龐裴朴彭飄篇頻")
        add("Q", "錢秦邱喬齊祁屈區曲親請輕慶秋晴")
        add("R", "任阮繞認榮讓熱")
        add("S", "孫蘇沈宋石史邵施舒申盛司時書詩聲說識試雙歲誰聖水")
        add("T", "譚湯陶田童塗鐵聽頭談調體圖")
        add("W", "吳王魏韋溫萬伍汪文無為網維衛問")
        add("X", "謝徐許蕭薛熊項邢向辛肖夏星雪響學選續戲尋")
        add("Y", "楊葉嚴顏姚殷俞尤岳遊陽易尹袁閻雲雨語藝樂音韻影銀遙驗隱")
        add("Z", "張鄭周朱趙鍾鐘鄒莊詹甄章祝左喆這總組製眾轉陣鎮著")
        // Ensure commonly mis-bucketed surname defaults match Rust pinyin_sort.rs
        put('曾', "Z")
        put('單', "S")
        put('单', "D")
        put('朴', "P")
        put('區', "Q")
        put('区', "Q")
        put('查', "C")
        put('解', "J")
        put('喆', "Z")
        put('樂', "Y")
        put('乐', "Y")
        put('長', "C")
        put('长', "C")
        put('重', "C")
        put('韓', "H")
        put('關', "G")
        // Japanese Kanji frequently appearing in artist/album names
        put('竹', "Z") // Pinyin fallback matching CJK sort (竹内まりや -> Z unless kana-first)
    }

    private val bucketRank: Map<String, Int> = ALPHA_BUCKETS.withIndex().associate { (idx, b) -> b to idx }

    private val cjkCache = ConcurrentHashMap<Char, String>(1024)

    private val chinaCollatorLocal: ThreadLocal<Collator> = ThreadLocal.withInitial {
        Collator.getInstance(Locale.CHINA)
    }

    private val activeAnchors: List<Pair<String, String>> by lazy {
        val collator = Collator.getInstance(Locale.CHINA)
        val cldrAnchors = standardAnchors.map { (letter, _) -> letter to "\uFDD0$letter" }
        var supported = collator.compare("八", "\uFDD0B") >= 0 &&
            collator.compare("阿", "\uFDD0B") < 0
        if (supported) {
            for (i in cldrAnchors.indices) {
                if (collator.compare(cldrAnchors[i].second, standardAnchors[i].second) > 0) {
                    supported = false
                    break
                }
                if (i > 0 && collator.compare(cldrAnchors[i - 1].second, cldrAnchors[i].second) >= 0) {
                    supported = false
                    break
                }
            }
        }
        if (supported) cldrAnchors else standardAnchors
    }

    private fun isLeadingTrimChar(ch: Char): Boolean =
        ch.isWhitespace() ||
            ch == '[' || ch == '(' || ch == '"' || ch == '\'' || ch == '_' || ch == '-' ||
            ch == '【' || ch == '「' || ch == '『' || ch == '《' || ch == '（' || ch == '［' ||
            ch == '“' || ch == '‘' || ch == '\u3000' || ch == '\u00A0' || ch == '\uFEFF' ||
            ch == 'ー' || ch == 'っ' || ch == 'ッ' || ch == '・'

    private fun resolveAsciiLatin(ch: Char): String? = when (ch) {
        in 'A'..'Z' -> ALPHA_BUCKETS[ch.code - 'A'.code]
        in 'a'..'z' -> ALPHA_BUCKETS[ch.code - 'a'.code]
        else -> null
    }

    /**
     * Maps Japanese Hiragana, Katakana, and half-width Katakana directly to Hepburn Romaji
     * initial buckets with zero heap allocations.
     */
    private fun resolveKanaInitial(ch: Char): String? = when (ch) {
        // Hiragana
        'あ', 'ぁ', 'ア', 'ァ', 'ｱ', 'ｧ' -> "A"
        'い', 'ぃ', 'イ', 'ィ', 'ｲ', 'ｨ' -> "I"
        'う', 'ぅ', 'ウ', 'ゥ', 'ｳ', 'ｩ' -> "U"
        'え', 'ぇ', 'エ', 'ェ', 'ｴ', 'ｪ' -> "E"
        'お', 'ぉ', 'オ', 'ォ', 'ｵ', 'ｫ' -> "O"
        'か', 'き', 'く', 'け', 'こ', 'ゕ', 'ゖ',
        'カ', 'キ', 'ク', 'ケ', 'コ', 'ヵ', 'ヶ',
        'ｶ', 'ｷ', 'ｸ', 'ｹ', 'ｺ' -> "K"
        'が', 'ぎ', 'ぐ', 'げ', 'ご',
        'ガ', 'ギ', 'グ', 'ゲ', 'ゴ' -> "G"
        'さ', 'し', 'す', 'せ', 'そ',
        'サ', 'シ', 'ス', 'セ', 'ソ',
        'ｻ', 'ｼ', 'ｽ', 'ｾ', 'ｿ' -> "S"
        'ざ', 'ず', 'ぜ', 'ぞ',
        'ザ', 'ズ', 'ゼ', 'ゾ' -> "Z"
        'じ', 'ぢ', 'ジ', 'ヂ' -> "J"
        'た', 'つ', 'て', 'と',
        'タ', 'ツ', 'テ', 'ト',
        'ﾀ', 'ﾂ', 'ﾃ', 'ﾄ' -> "T"
        'ち', 'チ', 'ﾁ' -> "C"
        'だ', 'づ', 'で', 'ど',
        'ダ', 'ヅ', 'デ', 'ド' -> "D"
        'な', 'に', 'ぬ', 'ね', 'の', 'ん',
        'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ン',
        'ﾅ', 'ﾆ', 'ﾇ', 'ﾈ', 'ﾉ', 'ﾝ' -> "N"
        'は', 'ひ', 'へ', 'ほ',
        'ハ', 'ヒ', 'ヘ', 'ホ',
        'ﾊ', 'ﾋ', 'ﾍ', 'ﾎ' -> "H"
        'ふ', 'フ', 'ﾌ' -> "F"
        'ば', 'び', 'ぶ', 'べ', 'ぼ',
        'バ', 'ビ', 'ブ', 'ベ', 'ボ' -> "B"
        'ぱ', 'ぴ', 'ぷ', 'ぺ', 'ぽ',
        'パ', 'ピ', 'プ', 'ペ', 'ポ' -> "P"
        'ま', 'み', 'む', 'め', 'も',
        'マ', 'ミ', 'ム', 'メ', 'モ',
        'ﾏ', 'ﾐ', 'ﾑ', 'ﾒ', 'ﾓ' -> "M"
        'や', 'ゆ', 'よ', 'ゃ', 'ゅ', 'ょ',
        'ヤ', 'ユ', 'ヨ', 'ャ', 'ュ', 'ョ',
        'ﾔ', 'ﾕ', 'ﾖ', 'ｬ', 'ｭ', 'ｮ' -> "Y"
        'ら', 'り', 'る', 'れ', 'ろ',
        'ラ', 'リ', 'ル', 'レ', 'ロ',
        'ﾗ', 'ﾘ', 'ﾙ', 'ﾚ', 'ﾛ' -> "R"
        'わ', 'ゐ', 'ゑ', 'を', 'ゎ',
        'ワ', 'ヰ', 'ヱ', 'ヲ', 'ヮ', 'ﾜ', 'ｦ' -> "W"
        'ゔ', 'ヴ', 'ヷ', 'ヸ', 'ヹ', 'ヺ' -> "V"
        else -> null
    }

    private fun matchPolyphonePrefix(raw: String, startIdx: Int): String? {
        for (rule in polyphonePrefixRules) {
            val prefix = rule.first
            if (startIdx + prefix.length <= raw.length &&
                raw.regionMatches(startIdx, prefix, 0, prefix.length, ignoreCase = false)
            ) {
                return rule.second
            }
        }
        return null
    }

    private fun resolveCjkChar(ch: Char): String {
        cjkCache[ch]?.let { return it }
        explicitCjkBuckets[ch]?.let { explicit ->
            cjkCache[ch] = explicit
            return explicit
        }

        val collator = chinaCollatorLocal.get() ?: Collator.getInstance(Locale.CHINA)
        val anchors = activeAnchors
        val target = ch.toString()

        var matchedIdx = 0
        if (collator.compare(target, anchors[0].second) >= 0) {
            var low = 0
            var high = anchors.lastIndex
            while (low <= high) {
                val mid = (low + high) ushr 1
                if (collator.compare(target, anchors[mid].second) >= 0) {
                    matchedIdx = mid
                    low = mid + 1
                } else {
                    high = mid - 1
                }
            }
        }

        val bucket = anchors[matchedIdx].first
        cjkCache[ch] = bucket
        return bucket
    }

    fun getInitialBucket(raw: String?): String {
        if (raw.isNullOrEmpty()) return "#"
        var idx = 0
        val len = raw.length
        while (idx < len && isLeadingTrimChar(raw[idx])) {
            idx += 1
        }
        if (idx >= len) return "#"

        val ch = raw[idx]
        if (ch.code < 0x80) {
            return resolveAsciiLatin(ch) ?: "#"
        }

        // Japanese Hiragana / Katakana / half-width Katakana -> Romaji initial
        resolveKanaInitial(ch)?.let { return it }

        // CJK Unified Ideographs: polyphone phrase check -> explicit HK/TW map -> Collator fallback
        if (ch in '\u4E00'..'\u9FFF') {
            matchPolyphonePrefix(raw, idx)?.let { return it }
            return resolveCjkChar(ch)
        }

        specialLatinMap[ch]?.let { return it }

        // Fullwidth Latin A-Z / a-z
        if (ch in '\uFF21'..'\uFF3A') {
            return ALPHA_BUCKETS[ch.code - 0xFF21]
        }
        if (ch in '\uFF41'..'\uFF5A') {
            return ALPHA_BUCKETS[ch.code - 0xFF41]
        }

        // Accented Latin or CJK Compatibility Ideographs via NFKD decomposition
        val decomposed = Normalizer.normalize(ch.toString(), Normalizer.Form.NFKD)
        if (decomposed.isNotEmpty()) {
            val base = decomposed[0]
            resolveAsciiLatin(base)?.let { return it }
            resolveKanaInitial(base)?.let { return it }
            if (base in '\u4E00'..'\u9FFF') {
                return resolveCjkChar(base)
            }
        }

        return "#"
    }

    fun <T> buildBucketFirstIndexMap(
        items: List<T>,
        keySelector: (T) -> String?,
    ): Map<String, Int> {
        val map = LinkedHashMap<String, Int>(ALPHA_BUCKETS.size)
        for (index in items.indices) {
            val bucket = getInitialBucket(keySelector(items[index]))
            if (!map.containsKey(bucket)) {
                map[bucket] = index
            }
        }
        return map
    }

    fun compareForAlphaSort(a: String?, b: String?): Int {
        val bucketA = getInitialBucket(a)
        val bucketB = getInitialBucket(b)
        val rankA = bucketRank[bucketA] ?: 26
        val rankB = bucketRank[bucketB] ?: 26
        if (rankA != rankB) return rankA.compareTo(rankB)
        val collator = chinaCollatorLocal.get() ?: Collator.getInstance(Locale.CHINA)
        return collator.compare(a.orEmpty(), b.orEmpty())
    }
}

private fun findNearestAvailableBucket(
    targetIdx: Int,
    availableBuckets: Set<String>,
): String? {
    var bestBucket: String? = null
    var bestDist = Int.MAX_VALUE
    for (i in ALPHA_BUCKETS.indices) {
        val candidate = ALPHA_BUCKETS[i]
        if (availableBuckets.contains(candidate)) {
            val dist = abs(i - targetIdx)
            if (dist < bestDist) {
                bestDist = dist
                bestBucket = candidate
                if (dist == 0) return candidate
            }
        }
    }
    return bestBucket
}

/**
 * Right-edge Pinyin A–Z / # one-hand blind-scrub rail:
 * - Interactive touch target width is `44.dp` (`>= 44.dp`) for effortless blind thumb acquisition,
 *   while the visual strip stays slim at `20.dp` wide (aligned `CenterEnd`) so list/grid content is uncrowded.
 * - Solid-graphite floating magnified letter bubble (`48.dp`) is offset `60.dp` (`>= 56.dp`) clear to the
 *   left of the `44.dp` touch column via layout-phase `Modifier.offset { ... }`, ensuring the user's right
 *   thumb never obscures the active letter.
 * - Flat opaque `DapColors` tokens across Reference Graphite and Pure Black.
 */
@Composable
fun AlphaIndexRail(
    availableBuckets: Set<String>,
    activeBucket: String?,
    onSelectBucket: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val currentAvailableBuckets by rememberUpdatedState(availableBuckets)
    val currentOnSelectBucket by rememberUpdatedState(onSelectBucket)

    // Read strictly inside pointer callbacks and Modifier.offset { ... } layout phase lambda
    // so 1px vertical touch drags NEVER invalidate the 27-letter Composition scope.
    val railHeightPxState = remember { mutableIntStateOf(1) }
    val pointerYPxState = remember { mutableFloatStateOf(0f) }

    var isDraggingGesture by remember { mutableStateOf(false) }
    var isPressingRail by remember { mutableStateOf(false) }
    val dragging = isDraggingGesture || isPressingRail
    var scrubbingBucket by remember { mutableStateOf<String?>(null) }
    var lastEmittedBucket by remember { mutableStateOf<String?>(null) }

    val verticalPadDp = 4.dp
    val touchWidthPx = with(density) { RAIL_TOUCH_WIDTH.toPx() }
    val verticalPadPx = with(density) { verticalPadDp.toPx() }
    val pillSizePx = with(density) { PILL_SIZE.toPx() }
    val pillClearancePx = with(density) { PILL_TOUCH_CLEARANCE.toPx() }
    val pillOffsetX = -(touchWidthPx + pillClearancePx).roundToInt()

    fun emitBucketForY(yPx: Float) {
        val height = railHeightPxState.intValue.coerceAtLeast(1)
        val innerHeight = (height - verticalPadPx * 2f).coerceAtLeast(1f)
        val ratio = ((yPx - verticalPadPx) / innerHeight).coerceIn(0f, 0.9999f)
        val idx = (ratio * ALPHA_BUCKETS.size).toInt().coerceIn(0, ALPHA_BUCKETS.lastIndex)
        val chosen = ALPHA_BUCKETS[idx]
        pointerYPxState.floatValue = yPx.coerceIn(0f, height.toFloat())

        if (chosen != scrubbingBucket) {
            scrubbingBucket = chosen
            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            val buckets = currentAvailableBuckets
            val target = if (buckets.isEmpty() || buckets.contains(chosen)) {
                chosen
            } else {
                findNearestAvailableBucket(idx, buckets)
            }
            if (target != null && target != lastEmittedBucket) {
                lastEmittedBucket = target
                currentOnSelectBucket(target)
            }
        }
    }

    val idleRailBg = DapColors.bg
    val activeRailBg = DapColors.surface
    val selectedColor = DapColors.gold
    val availableColor = DapColors.textSecondary
    val mutedColor = DapColors.textMuted
    val railBgColor = remember(dragging, idleRailBg, activeRailBg) {
        if (dragging) activeRailBg else idleRailBg.copy(alpha = 0.86f)
    }
    val dimColor = remember(mutedColor) { mutedColor.copy(alpha = 0.35f) }
    val pillBorder = remember(selectedColor) { BorderStroke(1.25.dp, selectedColor) }

    BoxWithConstraints(
        modifier = modifier
            .fillMaxHeight()
            .width(RAIL_TOUCH_WIDTH)
            .onSizeChanged { size -> railHeightPxState.intValue = size.height.coerceAtLeast(1) }
            .pointerInput(Unit) {
                detectVerticalDragGestures(
                    onDragStart = { offset ->
                        isDraggingGesture = true
                        emitBucketForY(offset.y)
                    },
                    onDragEnd = {
                        isDraggingGesture = false
                        if (!isPressingRail) {
                            scrubbingBucket = null
                            lastEmittedBucket = null
                        }
                    },
                    onDragCancel = {
                        isDraggingGesture = false
                        if (!isPressingRail) {
                            scrubbingBucket = null
                            lastEmittedBucket = null
                        }
                    },
                    onVerticalDrag = { change, _ ->
                        change.consume()
                        emitBucketForY(change.position.y)
                    },
                )
            }
            .pointerInput(Unit) {
                detectTapGestures(
                    onPress = { offset ->
                        isPressingRail = true
                        emitBucketForY(offset.y)
                        tryAwaitRelease()
                        isPressingRail = false
                        if (!isDraggingGesture) {
                            scrubbingBucket = null
                            lastEmittedBucket = null
                        }
                    },
                )
            },
        contentAlignment = Alignment.CenterEnd,
    ) {
        val isCompactRail = maxHeight < 300.dp
        val visibleBuckets = if (isCompactRail) COMPACT_ALPHA_BUCKETS else ALPHA_BUCKETS
        val labelFontSize = 11.sp
        val labelLineHeight = when {
            maxHeight >= 360.dp -> 10.sp
            maxHeight >= 150.dp -> 9.sp
            else -> 8.sp
        }

        val normalTextStyle = remember(labelFontSize, labelLineHeight) {
            TextStyle(
                fontSize = labelFontSize,
                lineHeight = labelLineHeight,
                fontWeight = FontWeight.Medium,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                platformStyle = PlatformTextStyle(includeFontPadding = false),
            )
        }
        val selectedTextStyle = remember(labelFontSize, labelLineHeight) {
            TextStyle(
                fontSize = labelFontSize,
                lineHeight = labelLineHeight,
                fontWeight = FontWeight.Bold,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = TABULAR_NUMS_FEATURE,
                platformStyle = PlatformTextStyle(includeFontPadding = false),
            )
        }

        if (dragging && scrubbingBucket != null) {
            Surface(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .zIndex(2f)
                    .offset {
                        val maxY = (railHeightPxState.intValue - pillSizePx).coerceAtLeast(0f)
                        val offsetY = (pointerYPxState.floatValue - pillSizePx / 2f)
                            .coerceIn(0f, maxY)
                            .roundToInt()
                        IntOffset(x = pillOffsetX, y = offsetY)
                    }
                    .wrapContentSize(align = Alignment.TopEnd, unbounded = true)
                    .size(PILL_SIZE),
                shape = PILL_SHAPE,
                color = DapColors.elevated,
                border = pillBorder,
                shadowElevation = 0.dp,
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Text(
                        text = scrubbingBucket.orEmpty(),
                        color = selectedColor,
                        style = PILL_TEXT_STYLE,
                    )
                }
            }
        }

        Column(
            modifier = Modifier
                .width(RAIL_VISUAL_WIDTH)
                .fillMaxHeight()
                .background(color = railBgColor, shape = RAIL_SHAPE)
                .padding(vertical = verticalPadDp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.SpaceEvenly,
        ) {
            val highlighted = if (dragging) scrubbingBucket else activeBucket
            for (i in visibleBuckets.indices) {
                val bucket = visibleBuckets[i]
                val isSelected = if (isCompactRail) {
                    compactBucketCovers(bucket, highlighted)
                } else {
                    bucket == highlighted
                }
                val isAvailable = if (isCompactRail) {
                    compactBucketAvailable(bucket, availableBuckets)
                } else {
                    availableBuckets.isEmpty() || availableBuckets.contains(bucket)
                }
                val color = when {
                    isSelected -> selectedColor
                    isAvailable -> availableColor
                    else -> dimColor
                }
                Text(
                    text = bucket,
                    color = color,
                    maxLines = 1,
                    style = if (isSelected) selectedTextStyle else normalTextStyle,
                )
            }
        }
    }
}
