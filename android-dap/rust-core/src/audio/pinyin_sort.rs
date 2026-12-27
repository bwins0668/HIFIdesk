//! Zero-dependency Chinese Pinyin, Traditional->Simplified, Polyphone, and Japanese Kana->Romaji
//! sorting & alphabetical bucket classification engine for HiResDesk Android DAP v3.0.
//!
//! - Uses `encoding_rs::GBK` (already in `Cargo.toml`) for exact official GB2312-80 Level-1
//!   (`0xB0A1..=0xD7F9`) syllable lookup across all 3,755 Level-1 Hanzi.
//! - Includes a binary-searched Traditional->Simplified table (`> 2,400` unique HK/TW/JP pairs),
//!   a music/surname polyphone phrase table, a Level-2/non-GB2312 common music character table,
//!   and a complete Hiragana (`U+3041..=U+3096`) / Katakana (`U+30A1..=U+30FA`) -> Romaji converter.
//! - Zero heap allocations for table initialization (`const` sorted slices with binary search).

use encoding_rs::GBK;

/// Compute a normalized lowercase ASCII sort key for CJK, Japanese Kana, and Latin text.
///
/// - Strips punctuation and whitespace.
/// - Converts Traditional HK/TW/JP-variant Kanji to Simplified before dictionary & GB2312 lookup.
/// - Applies longest-match music/surname polyphone phrases before single-character lookup.
/// - Converts Hiragana (`U+3041..=U+3096`) and Katakana (`U+30A1..=U+30FA`) to Romaji syllables.
/// - Preserves ASCII digits and lowercased alphanumeric Latin (folding fullwidth & accented chars).
pub fn compute_pinyin_sort_key(input: &str) -> String {
    let normalized: Vec<char> = input
        .trim()
        .chars()
        .map(traditional_to_simplified_char)
        .collect();

    let mut out = String::with_capacity(normalized.len().saturating_mul(3));
    let mut i = 0usize;
    let mut last_romaji_vowel: Option<char> = None;

    while i < normalized.len() {
        let ch = normalized[i];

        // 1. ASCII alphanumeric fast path
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_romaji_vowel = None;
            i += 1;
            continue;
        }

        // 2. Fullwidth ASCII digits / Latin & accented Latin folding
        if let Some(folded) = fold_latin_char(ch) {
            out.push_str(folded);
            last_romaji_vowel = None;
            i += 1;
            continue;
        }

        // 3. Japanese Hiragana / Katakana -> Romaji (with sokuon, yoon digraphs, prolonged mark)
        if is_kana(ch) || ch == '\u{30FC}' || is_kana_iter_mark(ch) {
            if ch == '\u{30FC}' {
                if let Some(v) = last_romaji_vowel {
                    out.push(v);
                }
                i += 1;
                continue;
            }
            if is_kana_iter_mark(ch) {
                if let Some(v) = last_romaji_vowel {
                    out.push(v);
                }
                i += 1;
                continue;
            }
            let (romaji, consumed) = convert_kana_at(&normalized[i..]);
            if consumed > 0 {
                if !romaji.is_empty() {
                    last_romaji_vowel = romaji
                        .chars()
                        .rev()
                        .find(|c| matches!(c, 'a' | 'i' | 'u' | 'e' | 'o'));
                    out.push_str(&romaji);
                }
                i += consumed;
                continue;
            }
        }

        // 4. Music / surname polyphone phrase match (longest match first on T2S-normalized chars)
        if is_cjk_ideograph(ch) {
            if let Some((syllables, consumed_chars)) = match_polyphone_phrase(&normalized[i..]) {
                out.push_str(syllables);
                last_romaji_vowel = None;
                i += consumed_chars;
                continue;
            }

            // 5. Level-2 / non-GB2312 common music character table (plus surname single-char overrides)
            if let Some(syl) = lookup_non_gb2312_pinyin(ch) {
                out.push_str(syl);
                last_romaji_vowel = None;
                i += 1;
                continue;
            }

            // 6. Exact GB2312 Level-1 syllable lookup via encoding_rs::GBK
            if let Some(syl) = lookup_gb2312_pinyin(ch) {
                out.push_str(syl);
                last_romaji_vowel = None;
                i += 1;
                continue;
            }
        }

        // Punctuation, spaces, symbols, and unknown marks are stripped.
        last_romaji_vowel = None;
        i += 1;
    }

    out
}

/// Classify an input title or artist name into its alphabetical bucket (`'A'..='Z'` or `'#'`).
pub fn compute_alpha_bucket(input: &str) -> char {
    let key = compute_pinyin_sort_key(input);
    match key.bytes().next() {
        Some(b @ b'a'..=b'z') => (b - b'a' + b'A') as char,
        _ => '#',
    }
}

/// Classify an input title or artist name into its alphabetical bucket string (`"A"..="Z"` or `"#"`).
pub fn compute_alpha_bucket_str(input: &str) -> String {
    compute_alpha_bucket(input).to_string()
}

/// Convert a single Traditional Chinese (HK/TW/variant) or Japanese Shinjitai Kanji character
/// to its Simplified Chinese equivalent using a sorted static binary-search table.
/// Returns the original character unchanged if no mapping exists.
#[inline]
pub fn traditional_to_simplified_char(ch: char) -> char {
    match TRAD_TO_SIMP.binary_search_by_key(&ch, |&(t, _)| t) {
        Ok(idx) => TRAD_TO_SIMP[idx].1,
        Err(_) => ch,
    }
}

#[inline]
fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{323AF}'
    )
}

#[inline]
fn is_kana(ch: char) -> bool {
    matches!(ch, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}')
}

#[inline]
fn is_kana_iter_mark(ch: char) -> bool {
    matches!(ch, '\u{309D}' | '\u{309E}' | '\u{30FD}' | '\u{30FE}')
}

#[inline]
fn normalize_to_hiragana(ch: char) -> Option<char> {
    match ch {
        '\u{3041}'..='\u{3096}' => Some(ch),
        '\u{30A1}'..='\u{30F6}' => char::from_u32(ch as u32 - 0x60),
        // Katakana extended v-series handled directly in `kana_single_romaji`
        '\u{30F7}'..='\u{30FA}' => Some(ch),
        _ => None,
    }
}

fn convert_kana_at(chars: &[char]) -> (String, usize) {
    let Some(&first_raw) = chars.first() else {
        return (String::new(), 0);
    };
    let Some(first) = normalize_to_hiragana(first_raw) else {
        return (String::new(), 0);
    };

    // Sokuon (geminate consonant marker): っ / ッ
    if first == 'っ' {
        if chars.len() >= 2 {
            let (next_romaji, _) = convert_kana_no_sokuon(&chars[1..]);
            if let Some(c) = next_romaji.chars().next() {
                if c.is_ascii_alphabetic() && !matches!(c, 'a' | 'i' | 'u' | 'e' | 'o') {
                    return (c.to_string(), 1);
                }
            }
        }
        return (String::new(), 1);
    }

    let (s, n) = convert_kana_no_sokuon(chars);
    (s.to_string(), n)
}

fn convert_kana_no_sokuon(chars: &[char]) -> (&'static str, usize) {
    let Some(&c0_raw) = chars.first() else {
        return ("", 0);
    };
    let Some(c0) = normalize_to_hiragana(c0_raw) else {
        return ("", 0);
    };

    // Check 2-kana yoon & extended loanword digraphs first
    if chars.len() >= 2 {
        if let Some(c1) = normalize_to_hiragana(chars[1]) {
            if let Some(digraph) = kana_digraph_romaji(c0, c1) {
                return (digraph, 2);
            }
        }
    }

    if let Some(single) = kana_single_romaji(c0) {
        return (single, 1);
    }
    ("", 1)
}

fn kana_digraph_romaji(c0: char, c1: char) -> Option<&'static str> {
    let s = match (c0, c1) {
        // Standard yoon
        ('き', 'ゃ') => "kya", ('き', 'ゅ') => "kyu", ('き', 'ょ') => "kyo",
        ('し', 'ゃ') => "sha", ('し', 'ゅ') => "shu", ('し', 'ょ') => "sho",
        ('ち', 'ゃ') => "cha", ('ち', 'ゅ') => "chu", ('ち', 'ょ') => "cho",
        ('に', 'ゃ') => "nya", ('に', 'ゅ') => "nyu", ('に', 'ょ') => "nyo",
        ('ひ', 'ゃ') => "hya", ('ひ', 'ゅ') => "hyu", ('ひ', 'ょ') => "hyo",
        ('み', 'ゃ') => "mya", ('み', 'ゅ') => "myu", ('み', 'ょ') => "myo",
        ('り', 'ゃ') => "rya", ('り', 'ゅ') => "ryu", ('り', 'ょ') => "ryo",
        ('ぎ', 'ゃ') => "gya", ('ぎ', 'ゅ') => "gyu", ('ぎ', 'ょ') => "gyo",
        ('じ', 'ゃ') => "ja",  ('じ', 'ゅ') => "ju",  ('じ', 'ょ') => "jo",
        ('ぢ', 'ゃ') => "ja",  ('ぢ', 'ゅ') => "ju",  ('ぢ', 'ょ') => "jo",
        ('び', 'ゃ') => "bya", ('び', 'ゅ') => "byu", ('び', 'ょ') => "byo",
        ('ぴ', 'ゃ') => "pya", ('ぴ', 'ゅ') => "pyu", ('ぴ', 'ょ') => "pyo",
        // Extended Katakana/Hiragana loanword digraphs (City Pop / Jazz / Classical titles)
        ('て', 'ぃ') => "ti",  ('で', 'ぃ') => "di",
        ('て', 'ゅ') => "tyu", ('で', 'ゅ') => "dyu",
        ('と', 'ぅ') => "tu",  ('ど', 'ぅ') => "du",
        ('ふ', 'ぁ') => "fa",  ('ふ', 'ぃ') => "fi",  ('ふ', 'ぇ') => "fe",  ('ふ', 'ぉ') => "fo",
        ('ふ', 'ゅ') => "fyu",
        ('う', 'ぃ') => "wi",  ('う', 'ぇ') => "we",  ('う', 'ぉ') => "wo",
        ('ゔ', 'ぁ') => "va",  ('ゔ', 'ぃ') => "vi",  ('ゔ', 'ぇ') => "ve",  ('ゔ', 'ぉ') => "vo",
        ('ゔ', 'ゅ') => "vyu",
        ('し', 'ぇ') => "she", ('じ', 'ぇ') => "je",  ('ち', 'ぇ') => "che",
        ('つ', 'ぁ') => "tsa", ('つ', 'ぃ') => "tsi", ('つ', 'ぇ') => "tse", ('つ', 'ぉ') => "tso",
        ('く', 'ぁ') => "kwa", ('く', 'ぃ') => "kwi", ('く', 'ぇ') => "kwe", ('く', 'ぉ') => "kwo",
        ('ぐ', 'ぁ') => "gwa", ('い', 'ぇ') => "ye",
        _ => return None,
    };
    Some(s)
}

fn kana_single_romaji(c: char) -> Option<&'static str> {
    let s = match c {
        'あ' | 'ぁ' => "a",  'い' | 'ぃ' => "i",  'う' | 'ぅ' => "u",  'え' | 'ぇ' => "e",  'お' | 'ぉ' => "o",
        'か' | 'ゕ' => "ka", 'き' => "ki", 'く' => "ku", 'け' | 'ゖ' => "ke", 'こ' => "ko",
        'さ' => "sa", 'し' => "shi", 'す' => "su", 'せ' => "se", 'そ' => "so",
        'た' => "ta", 'ち' => "chi", 'つ' => "tsu", 'て' => "te", 'と' => "to",
        'な' => "na", 'に' => "ni", 'ぬ' => "nu", 'ね' => "ne", 'の' => "no",
        'は' => "ha", 'ひ' => "hi", 'ふ' => "fu", 'へ' => "he", 'ほ' => "ho",
        'ま' => "ma", 'み' => "mi", 'む' => "mu", 'め' => "me", 'も' => "mo",
        'や' | 'ゃ' => "ya", 'ゆ' | 'ゅ' => "yu", 'よ' | 'ょ' => "yo",
        'ら' => "ra", 'り' => "ri", 'る' => "ru", 'れ' => "re", 'ろ' => "ro",
        'わ' | 'ゎ' => "wa", 'ゐ' => "wi", 'ゑ' => "we", 'を' => "wo", 'ん' => "n",
        'が' => "ga", 'ぎ' => "gi", 'ぐ' => "gu", 'げ' => "ge", 'ご' => "go",
        'ざ' => "za", 'じ' => "ji", 'ず' => "zu", 'ぜ' => "ze", 'ぞ' => "zo",
        'だ' => "da", 'ぢ' => "ji", 'づ' => "zu", 'で' => "de", 'ど' => "do",
        'ば' => "ba", 'び' => "bi", 'ぶ' => "bu", 'べ' => "be", 'ぼ' => "bo",
        'ぱ' => "pa", 'ぴ' => "pi", 'ぷ' => "pu", 'ぺ' => "pe", 'ぽ' => "po",
        'ゔ' => "vu",
        '\u{30F7}' => "va", '\u{30F8}' => "vi", '\u{30F9}' => "ve", '\u{30FA}' => "vo",
        _ => return None,
    };
    Some(s)
}

fn fold_latin_char(ch: char) -> Option<&'static str> {
    // Fullwidth digits U+FF10..=U+FF19 and Fullwidth Latin U+FF21..=U+FF3A / U+FF41..=U+FF5A
    const LOWER_ALPHA: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m",
        "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    match ch {
        '\u{FF10}'..='\u{FF19}' => return Some(DIGITS[(ch as u32 - 0xFF10) as usize]),
        '\u{FF21}'..='\u{FF3A}' => return Some(LOWER_ALPHA[(ch as u32 - 0xFF21) as usize]),
        '\u{FF41}'..='\u{FF5A}' => return Some(LOWER_ALPHA[(ch as u32 - 0xFF41) as usize]),
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā' | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' => return Some("a"),
        'Æ' | 'æ' => return Some("ae"),
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => return Some("c"),
        'Đ' | 'đ' | 'Ð' | 'ð' | 'Ď' | 'ď' => return Some("d"),
        'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ė' | 'ė' | 'Ę' | 'ę' | 'Ě' | 'ě' => return Some("e"),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ī' | 'ī' | 'Į' | 'į' => return Some("i"),
        'Ł' | 'ł' | 'Ľ' | 'ľ' => return Some("l"),
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ň' | 'ň' => return Some("n"),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ō' | 'ō' | 'Ő' | 'ő' => return Some("o"),
        'Œ' | 'œ' => return Some("oe"),
        'Ř' | 'ř' => return Some("r"),
        'Ś' | 'ś' | 'Š' | 'š' | 'Ş' | 'ş' => return Some("s"),
        'ß' | 'ẞ' => return Some("ss"),
        'Þ' | 'þ' => return Some("th"),
        'Ť' | 'ť' => return Some("t"),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ū' | 'ū' | 'Ů' | 'ů' | 'Ű' | 'ű' => return Some("u"),
        'Ý' | 'ý' | 'ÿ' | 'Ÿ' => return Some("y"),
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => return Some("z"),
        _ => None,
    }
}

fn match_polyphone_phrase(chars: &[char]) -> Option<(&'static str, usize)> {
    let first = *chars.first()?;
    for &(phrase, pinyin, char_len) in POLYPHONE_PHRASES {
        if char_len > chars.len() {
            continue;
        }
        // Fast reject on first char
        if !phrase.starts_with(first) {
            continue;
        }
        if phrase.chars().zip(chars.iter()).all(|(p, &c)| p == c) {
            return Some((pinyin, char_len));
        }
    }
    None
}

#[inline]
fn lookup_non_gb2312_pinyin(ch: char) -> Option<&'static str> {
    match NON_GB2312_PINYIN.binary_search_by_key(&ch, |&(c, _)| c) {
        Ok(idx) => Some(NON_GB2312_PINYIN[idx].1),
        Err(_) => None,
    }
}

/// Exact official GB2312-80 Level-1 (`0xB0A1..=0xD7F9`) syllable lookup via `encoding_rs::GBK`.
fn lookup_gb2312_pinyin(ch: char) -> Option<&'static str> {
    let mut utf8_buf = [0u8; 4];
    let ch_str = ch.encode_utf8(&mut utf8_buf);
    let (gb_bytes, _, had_errors) = GBK.encode(ch_str);
    if had_errors || gb_bytes.len() != 2 {
        return None;
    }
    let code = u16::from_be_bytes([gb_bytes[0], gb_bytes[1]]);
    if !(0xB0A1..=0xD7F9).contains(&code) {
        return None;
    }
    let idx = GB2312_SYLLABLES.partition_point(|&(start, _)| start <= code);
    if idx == 0 {
        None
    } else {
        Some(GB2312_SYLLABLES[idx - 1].1)
    }
}

/// Music / surname polyphone phrase dictionary (longest match first).
const POLYPHONE_PHRASES: &[(&str, &str, usize)] = &[
    ("拉赫玛尼诺夫", "lahemaninuofu", 6),
    ("斯特拉文斯基", "sitelawensiji", 6),
    ("普罗科菲耶夫", "puluokefeiyefu", 6),
    ("肖斯塔科维奇", "xiaositakeweiqi", 6),
    ("柴可夫斯基", "chaikefusiji", 5),
    ("世界音乐", "shijieyinyue", 4),
    ("勃拉姆斯", "bolamusi", 4),
    ("坂本龙一", "banbenlongyi", 4),
    ("布鲁克纳", "bulukena", 4),
    ("帕格尼尼", "pagenini", 4),
    ("德沃夏克", "dewoxiake", 4),
    ("曾几何时", "cengjiheshi", 4),
    ("爱恨情仇", "aihenqingchou", 4),
    ("维瓦尔第", "weiwaerdi", 4),
    ("行云流水", "xingyunliushui", 4),
    ("西贝柳斯", "xibeiliusi", 4),
    ("门德尔松", "mendeersong", 4),
    ("七重奏", "qichongzou", 3),
    ("三重唱", "sanchongchang", 3),
    ("三重奏", "sanchongzou", 3),
    ("丝竹乐", "sizhuyue", 3),
    ("为什么", "weishenme", 3),
    ("久石让", "jiushirang", 3),
    ("乡村乐", "xiangcunyue", 3),
    ("二重唱", "erchongchang", 3),
    ("二重奏", "erchongzou", 3),
    ("五重奏", "wuchongzou", 3),
    ("九重奏", "jiuchongzou", 3),
    ("交响乐", "jiaoxiangyue", 3),
    ("交响曲", "jiaoxiangqu", 3),
    ("任家萱", "renjiaxuan", 3),
    ("任素汐", "rensuxi", 3),
    ("任贤齐", "renxianqi", 3),
    ("伍乐城", "wuyuecheng", 3),
    ("八重奏", "bachongzou", 3),
    ("六重奏", "liuchongzou", 3),
    ("冼星海", "xianxinghai", 3),
    ("前奏曲", "qianzouqu", 3),
    ("十重奏", "shichongzou", 3),
    ("区丁平", "oudingping", 3),
    ("区丽庄", "oulizhuang", 3),
    ("区新明", "ouxinming", 3),
    ("区文诗", "ouwenshi", 3),
    ("区楚坚", "ouchujian", 3),
    ("区永权", "ouyongquan", 3),
    ("区瑞强", "ouruiqiang", 3),
    ("区耀荣", "ouyaorong", 3),
    ("区雪儿", "ouxueer", 3),
    ("协奏曲", "xiezouqu", 3),
    ("单仰萍", "shanyangping", 3),
    ("单依纯", "shanyichun", 3),
    ("单小源", "shanxiaoyuan", 3),
    ("单田芳", "shantianfang", 3),
    ("单雄信", "shanxiongxin", 3),
    ("原声乐", "yuanshengyue", 3),
    ("变奏曲", "bianzouqu", 3),
    ("古典乐", "gudianyue", 3),
    ("古天乐", "gutianle", 3),
    ("吹奏乐", "chuizouyue", 3),
    ("喜多郎", "xiduolang", 3),
    ("四重唱", "sichongchang", 3),
    ("四重奏", "sichongzou", 3),
    ("圆舞曲", "yuanwuqu", 3),
    ("奏鸣曲", "zoumingqu", 3),
    ("威尔第", "weierdi", 3),
    ("安魂曲", "anhunqu", 3),
    ("宗次郎", "zongcilang", 3),
    ("室内乐", "shineiyue", 3),
    ("小夜曲", "xiaoyequ", 3),
    ("小行板", "xiaoxingban", 3),
    ("幻想曲", "huanxiangqu", 3),
    ("弹拨乐", "tanboyue", 3),
    ("德彪西", "debiaoxi", 3),
    ("打击乐", "dajiyue", 3),
    ("拉威尔", "laweier", 3),
    ("排行榜", "paihangbang", 3),
    ("摇滚乐", "yaogunyue", 3),
    ("摇篮曲", "yaolanqu", 3),
    ("数不清", "shubuqing", 3),
    ("数星星", "shuxingxing", 3),
    ("新音乐", "xinyinyue", 3),
    ("普契尼", "puqini", 3),
    ("曾咏熙", "zengyongxi", 3),
    ("曾国藩", "zengguofan", 3),
    ("曾宝仪", "zengbaoyi", 3),
    ("曾庆瑜", "zengqingyu", 3),
    ("曾志伟", "zengzhiwei", 3),
    ("曾比特", "zengbite", 3),
    ("曾沛慈", "zengpeici", 3),
    ("曾航生", "zenghangsheng", 3),
    ("曾路得", "zenglude", 3),
    ("曾轶可", "zengyike", 3),
    ("木管乐", "muguanyue", 3),
    ("朴信惠", "puxinhui", 3),
    ("朴孝信", "puxiaoxin", 3),
    ("朴宝剑", "pubaojian", 3),
    ("朴宰范", "puzaifan", 3),
    ("朴彩英", "pucaiying", 3),
    ("朴志效", "puzhixiao", 3),
    ("朴敏英", "puminying", 3),
    ("朴智旻", "puzhimin", 3),
    ("朴有天", "puyoutian", 3),
    ("朴正炫", "puzhengxuan", 3),
    ("朴海镇", "puhaizhen", 3),
    ("朴灿烈", "pucanlie", 3),
    ("李斯特", "lisite", 3),
    ("柏拉图", "bolatu", 3),
    ("查可欣", "zhakexin", 3),
    ("查小欣", "zhaxiaoxin", 3),
    ("查尔斯", "zhaersi", 3),
    ("查慕春", "zhamuchun", 3),
    ("查文浩", "zhawenhao", 3),
    ("查良镛", "zhaliangyong", 3),
    ("查阜西", "zhafuxi", 3),
    ("格里格", "gelige", 3),
    ("民族乐", "minzuyue", 3),
    ("水浒传", "shuihuzhuan", 3),
    ("流行乐", "liuxingyue", 3),
    ("爵士乐", "jueshiyue", 3),
    ("狂想曲", "kuangxiangqu", 3),
    ("瓦格纳", "wagena", 3),
    ("电子乐", "dianziyue", 3),
    ("电声乐", "dianshengyue", 3),
    ("管弦乐", "guanxianyue", 3),
    ("纯音乐", "chunyinyue", 3),
    ("练习曲", "lianxiqu", 3),
    ("舒伯特", "shubote", 3),
    ("莫扎特", "mozhate", 3),
    ("蓝调乐", "landiaoyue", 3),
    ("解小东", "xiexiaodong", 3),
    ("解晓东", "xiexiaodong", 3),
    ("解语花", "jieyuhua", 3),
    ("说唱乐", "shuochangyue", 3),
    ("贝多芬", "beiduofen", 3),
    ("轻音乐", "qingyinyue", 3),
    ("进行曲", "jinxingqu", 3),
    ("都柏林", "dubolin", 3),
    ("重金属", "zhongjinshu", 3),
    ("金属乐", "jinshuyue", 3),
    ("铜管乐", "tongguanyue", 3),
    ("长恨歌", "changhenge", 3),
    ("长相守", "changxiangshou", 3),
    ("长相忆", "changxiangyi", 3),
    ("长相思", "changxiangsi", 3),
    ("阿房宫", "epanggong", 3),
    ("随想曲", "suixiangqu", 3),
    ("音乐人", "yinyueren", 3),
    ("音乐会", "yinyuehui", 3),
    ("音乐剧", "yinyueju", 3),
    ("音乐厅", "yinyueting", 3),
    ("音乐家", "yinyuejia", 3),
    ("音乐节", "yinyuejie", 3),
    ("一行", "yihang", 2),
    ("一觉", "yijiao", 2),
    ("万俟", "moqi", 2),
    ("万重", "wanchong", 2),
    ("不曾", "buceng", 2),
    ("世仇", "shichou", 2),
    ("为了", "weile", 2),
    ("为何", "weihe", 2),
    ("乐句", "yueju", 2),
    ("乐器", "yueqi", 2),
    ("乐团", "yuetuan", 2),
    ("乐土", "letu", 2),
    ("乐坛", "yuetan", 2),
    ("乐天", "letian", 2),
    ("乐山", "leshan", 2),
    ("乐府", "yuefu", 2),
    ("乐思", "yuesi", 2),
    ("乐意", "leyi", 2),
    ("乐感", "yuegan", 2),
    ("乐手", "yueshou", 2),
    ("乐曲", "yuequ", 2),
    ("乐正", "yuezheng", 2),
    ("乐段", "yueduan", 2),
    ("乐池", "yuechi", 2),
    ("乐派", "yuepai", 2),
    ("乐理", "yueli", 2),
    ("乐章", "yuezhang", 2),
    ("乐观", "leguan", 2),
    ("乐评", "yueping", 2),
    ("乐谱", "yuepu", 2),
    ("乐迷", "yuemi", 2),
    ("乐长", "yuezhang", 2),
    ("乐队", "yuedui", 2),
    ("乐音", "yueyin", 2),
    ("乐风", "yuefeng", 2),
    ("九重", "jiuchong", 2),
    ("了解", "liaojie", 2),
    ("亳州", "bozhou", 2),
    ("享乐", "xiangle", 2),
    ("人为", "renwei", 2),
    ("仇人", "chouren", 2),
    ("仇恨", "chouhen", 2),
    ("仇怨", "chouyuan", 2),
    ("仇敌", "choudi", 2),
    ("仇杀", "chousha", 2),
    ("仇视", "choushi", 2),
    ("仙乐", "xianyue", 2),
    ("以为", "yiwei", 2),
    ("任然", "renran", 2),
    ("传奇", "chuanqi", 2),
    ("传承", "chuancheng", 2),
    ("传记", "zhuanji", 2),
    ("传说", "chuanshuo", 2),
    ("传送", "chuansong", 2),
    ("传递", "chuandi", 2),
    ("伯乐", "bole", 2),
    ("似曾", "siceng", 2),
    ("何曾", "heceng", 2),
    ("作为", "zuowei", 2),
    ("全都", "quandou", 2),
    ("六安", "luan", 2),
    ("内行", "neihang", 2),
    ("军乐", "junyue", 2),
    ("分解", "fenjie", 2),
    ("前行", "qianxing", 2),
    ("升调", "shengdiao", 2),
    ("午觉", "wujiao", 2),
    ("千重", "qianchong", 2),
    ("华乐", "huayue", 2),
    ("单于", "chanyu", 2),
    ("单县", "shanxian", 2),
    ("单曲", "danqu", 2),
    ("单色", "danse", 2),
    ("单调", "dandiao", 2),
    ("单雯", "shanwen", 2),
    ("卡农", "kanong", 2),
    ("厦门", "xiamen", 2),
    ("取乐", "qule", 2),
    ("发行", "faxing", 2),
    ("变调", "biandiao", 2),
    ("古乐", "guyue", 2),
    ("可乐", "kele", 2),
    ("同行", "tongxing", 2),
    ("听觉", "tingjue", 2),
    ("和解", "hejie", 2),
    ("哀乐", "aiyue", 2),
    ("哪吒", "nezha", 2),
    ("商行", "shanghang", 2),
    ("喜乐", "xile", 2),
    ("器乐", "qiyue", 2),
    ("因为", "yinwei", 2),
    ("团长", "tuanzhang", 2),
    ("国乐", "guoyue", 2),
    ("圣乐", "shengyue", 2),
    ("圣桑", "shengsang", 2),
    ("基调", "jidiao", 2),
    ("声乐", "shengyue", 2),
    ("声调", "shengdiao", 2),
    ("复仇", "fuchou", 2),
    ("外传", "waizhuan", 2),
    ("外行", "waihang", 2),
    ("夜曲", "yequ", 2),
    ("夜行", "yexing", 2),
    ("大调", "dadiao", 2),
    ("太行", "taihang", 2),
    ("头发", "toufa", 2),
    ("奏乐", "zouyue", 2),
    ("娱乐", "yule", 2),
    ("子弹", "zidan", 2),
    ("孤单", "gudan", 2),
    ("安乐", "anle", 2),
    ("宝藏", "baozang", 2),
    ("家仇", "jiachou", 2),
    ("导弹", "daodan", 2),
    ("尉迟", "yuchi", 2),
    ("小调", "xiaodiao", 2),
    ("巴赫", "bahe", 2),
    ("幻觉", "huanjue", 2),
    ("弦乐", "xianyue", 2),
    ("弹唱", "tanchang", 2),
    ("弹奏", "tanzou", 2),
    ("弹指", "tanzhi", 2),
    ("归还", "guihuan", 2),
    ("快乐", "kuaile", 2),
    ("快板", "kuaiban", 2),
    ("急板", "jiban", 2),
    ("恩仇", "enchou", 2),
    ("情仇", "qingchou", 2),
    ("情调", "qingdiao", 2),
    ("感觉", "ganjue", 2),
    ("慢板", "manban", 2),
    ("成为", "chengwei", 2),
    ("成长", "chengzhang", 2),
    ("报仇", "baochou", 2),
    ("排行", "paihang", 2),
    ("排解", "paijie", 2),
    ("收藏", "shoucang", 2),
    ("新仇", "xinchou", 2),
    ("旅行", "lvxing", 2),
    ("无数", "wushu", 2),
    ("无解", "wujie", 2),
    ("旧仇", "jiuchou", 2),
    ("曲调", "qudiao", 2),
    ("曾经", "cengjing", 2),
    ("曾黎", "zengli", 2),
    ("朝露", "zhaolu", 2),
    ("未曾", "weiceng", 2),
    ("朴春", "puchun", 2),
    ("朴树", "pushu", 2),
    ("朴素", "pusu", 2),
    ("极乐", "jile", 2),
    ("松柏", "songbai", 2),
    ("柏林", "bolin", 2),
    ("查克", "zhake", 2),
    ("查杰", "zhajie", 2),
    ("查理", "zhali", 2),
    ("校长", "xiaozhang", 2),
    ("格调", "gediao", 2),
    ("歌单", "gedan", 2),
    ("欢乐", "huanle", 2),
    ("步调", "budiao", 2),
    ("民乐", "minyue", 2),
    ("民调", "mindiao", 2),
    ("永乐", "yongle", 2),
    ("流行", "liuxing", 2),
    ("流露", "liulu", 2),
    ("海顿", "haidun", 2),
    ("消解", "xiaojie", 2),
    ("深仇", "shenchou", 2),
    ("清单", "qingdan", 2),
    ("清乐", "qingyue", 2),
    ("溶解", "rongjie", 2),
    ("澹台", "tantai", 2),
    ("炸弹", "zhadan", 2),
    ("爱乐", "aiyue", 2),
    ("独行", "duxing", 2),
    ("玩乐", "wanle", 2),
    ("珍藏", "zhencang", 2),
    ("琴行", "qinhang", 2),
    ("理解", "lijie", 2),
    ("甘露", "ganlu", 2),
    ("生长", "shengzhang", 2),
    ("白发", "baifa", 2),
    ("白露", "bailu", 2),
    ("睡觉", "shuijiao", 2),
    ("知觉", "zhijue", 2),
    ("短发", "duanfa", 2),
    ("礼乐", "liyue", 2),
    ("秀发", "xiufa", 2),
    ("秘鲁", "bilu", 2),
    ("简单", "jiandan", 2),
    ("管乐", "guanyue", 2),
    ("繁昌", "fanchang", 2),
    ("绿光", "lvguang", 2),
    ("绿洲", "lvzhou", 2),
    ("缓解", "huanjie", 2),
    ("肖邦", "xiaobang", 2),
    ("自传", "zizhuan", 2),
    ("舒曼", "shuman", 2),
    ("舞乐", "wuyue", 2),
    ("蓝调", "landiao", 2),
    ("蔚县", "yuxian", 2),
    ("藏族", "zangzu", 2),
    ("藏歌", "zangge", 2),
    ("藏语", "zangyu", 2),
    ("蚌埠", "bengbu", 2),
    ("行业", "hangye", 2),
    ("行人", "xingren", 2),
    ("行为", "xingwei", 2),
    ("行列", "hanglie", 2),
    ("行当", "hangdang", 2),
    ("行板", "xingban", 2),
    ("行者", "xingzhe", 2),
    ("行走", "xingzou", 2),
    ("西藏", "xizang", 2),
    ("视觉", "shijue", 2),
    ("觉得", "juede", 2),
    ("解决", "jiejue", 2),
    ("解冻", "jiedong", 2),
    ("解压", "jieya", 2),
    ("解开", "jiekai", 2),
    ("解忧", "jieyou", 2),
    ("解惑", "jiehuo", 2),
    ("解放", "jiefang", 2),
    ("解散", "jiesan", 2),
    ("解析", "jiexi", 2),
    ("解构", "jiegou", 2),
    ("解渴", "jieke", 2),
    ("解码", "jiema", 2),
    ("解密", "jiemi", 2),
    ("解答", "jieda", 2),
    ("解脱", "jietuo", 2),
    ("解药", "jieyao", 2),
    ("解读", "jiedu", 2),
    ("解释", "jieshi", 2),
    ("解锁", "jiesuo", 2),
    ("解闷", "jiemen", 2),
    ("认为", "renwei", 2),
    ("误解", "wujie", 2),
    ("调性", "diaoxing", 2),
    ("调音", "tiaoyin", 2),
    ("车行", "chehang", 2),
    ("转调", "zhuandiao", 2),
    ("还乡", "huanxiang", 2),
    ("还原", "huanyuan", 2),
    ("还在", "haizai", 2),
    ("还愿", "huanyuan", 2),
    ("还是", "haishi", 2),
    ("还有", "haiyou", 2),
    ("还没", "haimei", 2),
    ("还给", "huangei", 2),
    ("还能", "haineng", 2),
    ("还要", "haiyao", 2),
    ("进行", "jinxing", 2),
    ("远行", "yuanxing", 2),
    ("逗乐", "doule", 2),
    ("都会", "duhui", 2),
    ("都在", "douzai", 2),
    ("都好", "douhao", 2),
    ("都市", "dushi", 2),
    ("都是", "doushi", 2),
    ("都有", "douyou", 2),
    ("都能", "douneng", 2),
    ("都要", "douyao", 2),
    ("配乐", "peiyue", 2),
    ("重制", "chongzhi", 2),
    ("重叠", "chongdie", 2),
    ("重唱", "chongchang", 2),
    ("重回", "chonghui", 2),
    ("重塑", "chongsu", 2),
    ("重复", "chongfu", 2),
    ("重奏", "chongzou", 2),
    ("重庆", "chongqing", 2),
    ("重录", "chonglu", 2),
    ("重拾", "chongshi", 2),
    ("重新", "chongxin", 2),
    ("重来", "chonglai", 2),
    ("重混", "chonghun", 2),
    ("重温", "chongwen", 2),
    ("重演", "chongyan", 2),
    ("重现", "chongxian", 2),
    ("重生", "chongsheng", 2),
    ("重编", "chongbian", 2),
    ("重聚", "chongju", 2),
    ("重返", "chongfan", 2),
    ("重逢", "chongfeng", 2),
    ("重阳", "chongyang", 2),
    ("重霄", "chongxiao", 2),
    ("铅山", "yanshan", 2),
    ("银发", "yinfa", 2),
    ("银行", "yinhang", 2),
    ("错觉", "cuojue", 2),
    ("长乐", "changle", 2),
    ("长久", "changjiu", 2),
    ("长亭", "changting", 2),
    ("长发", "changfa", 2),
    ("长号", "changhao", 2),
    ("长城", "changcheng", 2),
    ("长夜", "changye", 2),
    ("长大", "zhangda", 2),
    ("长安", "changan", 2),
    ("长度", "changdu", 2),
    ("长情", "changqing", 2),
    ("长歌", "changge", 2),
    ("长江", "changjiang", 2),
    ("长生", "changsheng", 2),
    ("长短", "changduan", 2),
    ("长空", "changkong", 2),
    ("长笛", "changdi", 2),
    ("长老", "zhanglao", 2),
    ("长调", "changdiao", 2),
    ("长路", "changlu", 2),
    ("长辈", "zhangbei", 2),
    ("长风", "changfeng", 2),
    ("闵行", "minhang", 2),
    ("阿信", "axin", 2),
    ("阿尔", "aer", 2),
    ("降调", "jiangdiao", 2),
    ("陶喆", "taozhe", 2),
    ("隐藏", "yincang", 2),
    ("雅乐", "yayue", 2),
    ("雨露", "yulu", 2),
    ("露水", "lushui", 2),
    ("露营", "luying", 2),
    ("青藏", "qingzang", 2),
    ("音乐", "yinyue", 2),
    ("音调", "yindiao", 2),
    ("飞行", "feixing", 2),
    ("首都", "shoudu", 2),
    ("马勒", "male", 2),
    ("黑发", "heifa", 2),
    ("龟兹", "qiuci", 2),
];

/// Level-2 / non-GB2312 common music character Pinyin table (sorted by char, plus surname single-char overrides).
const NON_GB2312_PINYIN: &[(char, &str)] = &[
    ('丞', "cheng"), ('乜', "nie"), ('亀', "gui"), ('仇', "qiu"), ('仝', "tong"), ('佴', "nai"), ('俢', "xiu"),
    ('倩', "qian"), ('內', "nei"), ('円', "yuan"), ('冴', "hu"), ('冼', "xian"), ('凃', "tu"),
    ('凜', "lin"), ('凪', "zhi"), ('劉', "liu"), ('厍', "she"), ('吳', "wu"), ('呂', "lv"),
    ('咲', "xiao"), ('啓', "qi"), ('喆', "zhe"), ('坂', "ban"), ('塚', "zhong"), ('塤', "xun"),
    ('壎', "xun"), ('夔', "kui"), ('奕', "yi"), ('妍', "yan"), ('妤', "yu"), ('姝', "shu"),
    ('姫', "ji"), ('娅', "ya"), ('娴', "xian"), ('婀', "e"), ('婕', "jie"), ('婧', "jing"),
    ('婭', "ya"), ('婷', "ting"), ('媖', "ying"), ('媛', "yuan"), ('嫣', "yan"), ('嫦', "chang"),
    ('嫻', "xian"), ('嫿', "hua"), ('嬅', "hua"), ('嬋', "chan"), ('嬌', "jiao"), ('孫', "sun"),
    ('宓', "mi"), ('宥', "you"), ('宸', "chen"), ('寰', "huan"), ('岐', "qi"), ('岑', "cen"),
    ('岚', "lan"), ('岬', "jia"), ('峯', "feng"), ('島', "dao"), ('崬', "dong"), ('嵇', "ji"),
    ('嵐', "lan"), ('嵩', "song"), ('嶋', "dao"), ('嶠', "jiao"), ('嶸', "rong"), ('嶺', "ling"),
    ('嶼', "yu"), ('嶽', "yue"), ('広', "guang"), ('庾', "yu"), ('張', "zhang"), ('怡', "yi"),
    ('恆', "heng"), ('恪', "ke"), ('恵', "hui"), ('恺', "kai"), ('悅', "yue"), ('愷', "kai"),
    ('慊', "qian"), ('懋', "mao"), ('懌', "yi"), ('懷', "huai"), ('懿', "yi"), ('斉', "qi"),
    ('斎', "zhai"), ('於', "yu"), ('旻', "min"), ('昀', "yun"), ('昇', "sheng"), ('昊', "hao"),
    ('昕', "xin"), ('昱', "yu"), ('昴', "mao"), ('昶', "chang"), ('晏', "yan"), ('晗', "han"),
    ('晞', "xi"), ('晟', "sheng"), ('晧', "hao"), ('暉', "hui"), ('曄', "ye"), ('曜', "yao"),
    ('曦', "xi"), ('曾', "zeng"), ('柊', "zhong"), ('柚', "you"), ('栎', "li"), ('栞', "kan"),
    ('栾', "luan"), ('桜', "ying"), ('梓', "zi"), ('梶', "wei"), ('楊', "yang"), ('楓', "feng"),
    ('楠', "nan"), ('榕', "rong"), ('榛', "zhen"), ('槇', "dian"), ('樂', "le"), ('樋', "tong"),
    ('樫', "jian"), ('樾', "yue"), ('檎', "qin"), ('櫻', "ying"), ('欒', "luan"), ('気', "qi"),
    ('沅', "yuan"), ('沐', "mu"), ('沢', "ze"), ('泓', "hong"), ('泠', "ling"), ('泯', "min"),
    ('泱', "yang"), ('泷', "long"), ('洌', "lie"), ('洵', "xun"), ('浜', "bin"), ('淇', "qi"),
    ('淵', "yuan"), ('淼', "miao"), ('渋', "se"), ('湊', "cou"), ('溫', "wen"), ('溱', "zhen"),
    ('滕', "teng"), ('滝', "long"), ('潼', "tong"), ('澁', "se"), ('澤', "ze"), ('澪', "ling"),
    ('澹', "tan"), ('濠', "hao"), ('濡', "ru"), ('濤', "tao"), ('濬', "jun"), ('濯', "zhuo"),
    ('濱', "bin"), ('瀅', "ying"), ('瀚', "han"), ('瀟', "xiao"), ('瀧', "long"), ('瀾', "lan"),
    ('灏', "hao"), ('灝', "hao"), ('灩', "yan"), ('炫', "xuan"), ('烊', "yang"), ('煊', "xuan"),
    ('煒', "wei"), ('煜', "yu"), ('煥', "huan"), ('燁', "ye"), ('爲', "wei"), ('猬', "wei"),
    ('玥', "yue"), ('玮', "wei"), ('玺', "xi"), ('珂', "ke"), ('珈', "jia"), ('珉', "min"),
    ('珏', "jue"), ('珩', "heng"), ('珮', "pei"), ('琛', "chen"), ('琦', "qi"), ('琨', "kun"),
    ('琪', "qi"), ('琬', "wan"), ('琮', "cong"), ('琰', "yan"), ('瑄', "xuan"), ('瑋', "wei"),
    ('瑛', "ying"), ('瑜', "yu"), ('瑤', "yao"), ('瑾', "jin"), ('璀', "cui"), ('璇', "xuan"),
    ('璐', "lu"), ('璟', "jing"), ('璨', "can"), ('甯', "ning"), ('盧', "lu"), ('睿', "rui"),
    ('瞿', "qu"), ('矶', "ji"), ('碩', "shuo"), ('磬', "qing"), ('祐', "you"), ('祺', "qi"),
    ('禇', "chu"), ('禎', "zhen"), ('禧', "xi"), ('窦', "dou"), ('窪', "wa"), ('竜', "long"),
    ('笙', "sheng"), ('笹', "ti"), ('箏', "zheng"), ('箜', "kong"), ('篌', "hou"), ('簫', "xiao"),
    ('紀', "ji"), ('紬', "chou"), ('結', "jie"), ('絵', "hui"), ('綫', "xian"), ('綾', "ling"),
    ('繪', "hui"), ('绫', "ling"), ('绮', "qi"), ('缪', "miao"), ('羅', "luo"), ('羣', "qun"),
    ('羿', "yi"), ('聲', "sheng"), ('芮', "rui"), ('芷', "zhi"), ('芸', "yun"), ('苓', "ling"),
    ('茉', "mo"), ('茗', "ming"), ('茜', "qian"), ('荀', "xun"), ('荻', "di"), ('莊', "zhuang"),
    ('莘', "shen"), ('菀', "wan"), ('菁', "jing"), ('菅', "jian"), ('萱', "xuan"), ('葉', "ye"),
    ('蒓', "chun"), ('蒼', "cang"), ('蓁', "zhen"), ('蓂', "ming"), ('蓓', "bei"), ('蕙', "hui"),
    ('蕭', "xiao"), ('薇', "wei"), ('薌', "xiang"), ('薩', "sa"), ('薫', "xun"), ('薬', "yao"),
    ('藍', "lan"), ('蘅', "heng"), ('蘇', "su"), ('蘊', "yun"), ('蘋', "ping"), ('衆', "zhong"),
    ('衛', "wei"), ('衞', "wei"), ('裏', "li"), ('裘', "qiu"), ('裡', "li"), ('褚', "chu"),
    ('解', "xie"), ('許', "xu"), ('詠', "yong"), ('調', "diao"), ('諶', "chen"), ('謝', "xie"),
    ('譚', "tan"), ('譜', "pu"), ('谌', "chen"), ('貟', "yun"), ('賴', "lai"), ('贠', "yun"),
    ('轶', "yi"), ('辺', "bian"), ('辻', "shi"), ('逯', "lu"), ('遙', "yao"), ('邝', "kuang"),
    ('邬', "wu"), ('邴', "bing"), ('郏', "jia"), ('郗', "chi"), ('郜', "gao"), ('郦', "li"),
    ('鄔', "wu"), ('鄢', "yan"), ('鄧', "deng"), ('鄭', "zheng"), ('鄹', "zou"), ('鄺', "kuang"),
    ('酈', "li"), ('鈴', "ling"), ('鈸', "bo"), ('鍾', "zhong"), ('鐘', "zhong"), ('鑫', "xin"),
    ('鑼', "luo"), ('钭', "dou"), ('钰', "yu"), ('铮', "zheng"), ('閆', "yan"), ('閔', "min"),
    ('関', "guan"), ('闕', "que"), ('闞', "kan"), ('闫', "yan"), ('闵', "min"), ('阙', "que"),
    ('阚', "kan"), ('陳', "chen"), ('隽', "juan"), ('雫', "na"), ('雯', "wen"), ('霆', "ting"),
    ('霏', "fei"), ('霑', "zhan"), ('靓', "liang"), ('韋', "wei"), ('韓', "han"), ('韬', "tao"),
    ('韻', "yun"), ('響', "xiang"), ('頔', "di"), ('願', "yuan"), ('馥', "fu"), ('馨', "xin"),
    ('馬', "ma"), ('馮', "feng"), ('駅', "yi"), ('駿', "jun"), ('騏', "qi"), ('騫', "qian"),
    ('騮', "liu"), ('驊', "hua"), ('鴻', "hong"), ('鵬', "peng"), ('鶯', "ying"), ('鶴', "he"),
    ('鷲', "jiu"), ('鷹', "ying"), ('鹭', "lu"), ('麒', "qi"), ('麟', "lin"), ('麥', "mai"),
    ('黃', "huang"), ('黒', "hei"), ('黛', "dai"), ('齊', "qi"), ('齋', "zhai"), ('龍', "long"),
    ('龐', "pang"), ('龜', "gui"),
];

/// Exact GB2312-80 Level-1 syllable start codes (397 entries, `0xB0A1..=0xD7F9`).
const GB2312_SYLLABLES: &[(u16, &str)] = &[
    (0xB0A1, "a"), (0xB0A5, "ai"), (0xB0B0, "an"), (0xB0B9, "ang"), (0xB0BC, "ao"), (0xB0C5, "ba"),
    (0xB0D7, "bai"), (0xB0DF, "ban"), (0xB0EE, "bang"), (0xB0FA, "bao"), (0xB1AD, "bei"), (0xB1BC, "ben"),
    (0xB1C0, "beng"), (0xB1C6, "bi"), (0xB1DE, "bian"), (0xB1EA, "biao"), (0xB1EF, "bie"), (0xB1F2, "bin"),
    (0xB1F8, "bing"), (0xB2A3, "bo"), (0xB2B6, "bu"), (0xB2C1, "ca"), (0xB2C2, "cai"), (0xB2CD, "can"),
    (0xB2D4, "cang"), (0xB2D9, "cao"), (0xB2DE, "ce"), (0xB2E3, "ceng"), (0xB2E5, "cha"), (0xB2F0, "chai"),
    (0xB2F3, "chan"), (0xB2FD, "chang"), (0xB3AC, "chao"), (0xB3B5, "che"), (0xB3BB, "chen"), (0xB3C5, "cheng"),
    (0xB3D4, "chi"), (0xB3E4, "chong"), (0xB3E9, "chou"), (0xB3F5, "chu"), (0xB4A7, "chuai"), (0xB4A8, "chuan"),
    (0xB4AF, "chuang"), (0xB4B5, "chui"), (0xB4BA, "chun"), (0xB4C1, "chuo"), (0xB4C3, "ci"), (0xB4CF, "cong"),
    (0xB4D5, "cou"), (0xB4D6, "cu"), (0xB4DA, "cuan"), (0xB4DD, "cui"), (0xB4E5, "cun"), (0xB4E8, "cuo"),
    (0xB4EE, "da"), (0xB4F4, "dai"), (0xB5A2, "dan"), (0xB5B1, "dang"), (0xB5B6, "dao"), (0xB5C2, "de"),
    (0xB5C5, "deng"), (0xB5CC, "di"), (0xB5DF, "dian"), (0xB5EF, "diao"), (0xB5F8, "die"), (0xB6A1, "ding"),
    (0xB6AA, "diu"), (0xB6AB, "dong"), (0xB6B5, "dou"), (0xB6BC, "du"), (0xB6CB, "duan"), (0xB6D1, "dui"),
    (0xB6D5, "dun"), (0xB6DE, "duo"), (0xB6EA, "e"), (0xB6F7, "en"), (0xB6F8, "er"), (0xB7A2, "fa"),
    (0xB7AA, "fan"), (0xB7BB, "fang"), (0xB7C6, "fei"), (0xB7D2, "fen"), (0xB7E1, "feng"), (0xB7F0, "fo"),
    (0xB7F1, "fou"), (0xB7F2, "fu"), (0xB8C1, "ga"), (0xB8C3, "gai"), (0xB8C9, "gan"), (0xB8D4, "gang"),
    (0xB8DD, "gao"), (0xB8E7, "ge"), (0xB8F8, "gei"), (0xB8F9, "gen"), (0xB8FC, "geng"), (0xB9A4, "gong"),
    (0xB9B3, "gou"), (0xB9BC, "gu"), (0xB9CE, "gua"), (0xB9D4, "guai"), (0xB9D7, "guan"), (0xB9E2, "guang"),
    (0xB9E5, "gui"), (0xB9F5, "gun"), (0xB9F8, "guo"), (0xB9FE, "ha"), (0xBAA1, "hai"), (0xBAA8, "han"),
    (0xBABB, "hang"), (0xBABE, "hao"), (0xBAC7, "he"), (0xBAD9, "hei"), (0xBADB, "hen"), (0xBADF, "heng"),
    (0xBAE4, "hong"), (0xBAED, "hou"), (0xBAF4, "hu"), (0xBBA8, "hua"), (0xBBB1, "huai"), (0xBBB6, "huan"),
    (0xBBC4, "huang"), (0xBBD2, "hui"), (0xBBE7, "hun"), (0xBBED, "huo"), (0xBBF7, "ji"), (0xBCCE, "jia"),
    (0xBCDF, "jian"), (0xBDA9, "jiang"), (0xBDB6, "jiao"), (0xBDD2, "jie"), (0xBDED, "jin"), (0xBEA3, "jing"),
    (0xBEBC, "jiong"), (0xBEBE, "jiu"), (0xBECF, "ju"), (0xBEE8, "juan"), (0xBEEF, "jue"), (0xBEF9, "jun"),
    (0xBFA6, "ka"), (0xBFAA, "kai"), (0xBFAF, "kan"), (0xBFB5, "kang"), (0xBFBC, "kao"), (0xBFC0, "ke"),
    (0xBFCF, "ken"), (0xBFD3, "keng"), (0xBFD5, "kong"), (0xBFD9, "kou"), (0xBFDD, "ku"), (0xBFE4, "kua"),
    (0xBFE9, "kuai"), (0xBFED, "kuan"), (0xBFEF, "kuang"), (0xBFF7, "kui"), (0xC0A4, "kun"), (0xC0A8, "kuo"),
    (0xC0AC, "la"), (0xC0B3, "lai"), (0xC0B6, "lan"), (0xC0C5, "lang"), (0xC0CC, "lao"), (0xC0D5, "le"),
    (0xC0D7, "lei"), (0xC0E2, "leng"), (0xC0E5, "li"), (0xC1A9, "lia"), (0xC1AA, "lian"), (0xC1B8, "liang"),
    (0xC1C3, "liao"), (0xC1D0, "lie"), (0xC1D5, "lin"), (0xC1E0, "ling"), (0xC1EF, "liu"), (0xC1FA, "long"),
    (0xC2A5, "lou"), (0xC2AB, "lu"), (0xC2BF, "lv"), (0xC2CD, "luan"), (0xC2D3, "lue"), (0xC2D5, "lun"),
    (0xC2DC, "luo"), (0xC2E8, "ma"), (0xC2F1, "mai"), (0xC2F7, "man"), (0xC3A2, "mang"), (0xC3A8, "mao"),
    (0xC3B4, "me"), (0xC3B5, "mei"), (0xC3C5, "men"), (0xC3C8, "meng"), (0xC3D0, "mi"), (0xC3DE, "mian"),
    (0xC3E7, "miao"), (0xC3EF, "mie"), (0xC3F1, "min"), (0xC3F7, "ming"), (0xC3FD, "miu"), (0xC3FE, "mo"),
    (0xC4B1, "mou"), (0xC4B4, "mu"), (0xC4C3, "na"), (0xC4CA, "nai"), (0xC4CF, "nan"), (0xC4D2, "nang"),
    (0xC4D3, "nao"), (0xC4D8, "ne"), (0xC4D9, "nei"), (0xC4DB, "nen"), (0xC4DC, "neng"), (0xC4DD, "ni"),
    (0xC4E8, "nian"), (0xC4EF, "niang"), (0xC4F1, "niao"), (0xC4F3, "nie"), (0xC4FA, "nin"), (0xC4FB, "ning"),
    (0xC5A3, "niu"), (0xC5A7, "nong"), (0xC5AB, "nu"), (0xC5AE, "nv"), (0xC5AF, "nuan"), (0xC5B0, "nue"),
    (0xC5B2, "nuo"), (0xC5B6, "o"), (0xC5B7, "ou"), (0xC5BE, "pa"), (0xC5C4, "pai"), (0xC5CA, "pan"),
    (0xC5D2, "pang"), (0xC5D7, "pao"), (0xC5DE, "pei"), (0xC5E7, "pen"), (0xC5EA, "peng"), (0xC5F7, "pi"),
    (0xC6AA, "pian"), (0xC6AE, "piao"), (0xC6B2, "pie"), (0xC6B4, "pin"), (0xC6B9, "ping"), (0xC6C2, "po"),
    (0xC6CA, "pou"), (0xC6CB, "pu"), (0xC6DA, "qi"), (0xC6FE, "qia"), (0xC7A3, "qian"), (0xC7B9, "qiang"),
    (0xC7C1, "qiao"), (0xC7D0, "qie"), (0xC7D5, "qin"), (0xC7E0, "qing"), (0xC7ED, "qiong"), (0xC7EF, "qiu"),
    (0xC7F7, "qu"), (0xC8A6, "quan"), (0xC8B1, "que"), (0xC8B9, "qun"), (0xC8BB, "ran"), (0xC8BF, "rang"),
    (0xC8C4, "rao"), (0xC8C7, "re"), (0xC8C9, "ren"), (0xC8D3, "reng"), (0xC8D5, "ri"), (0xC8D6, "rong"),
    (0xC8E0, "rou"), (0xC8E3, "ru"), (0xC8ED, "ruan"), (0xC8EF, "rui"), (0xC8F2, "run"), (0xC8F4, "ruo"),
    (0xC8F6, "sa"), (0xC8F9, "sai"), (0xC8FD, "san"), (0xC9A3, "sang"), (0xC9A6, "sao"), (0xC9AA, "se"),
    (0xC9AD, "sen"), (0xC9AE, "seng"), (0xC9AF, "sha"), (0xC9B8, "shai"), (0xC9BA, "shan"), (0xC9CA, "shang"),
    (0xC9D2, "shao"), (0xC9DD, "she"), (0xC9E9, "shen"), (0xC9F9, "sheng"), (0xCAA6, "shi"), (0xCAD5, "shou"),
    (0xCADF, "shu"), (0xCBA2, "shua"), (0xCBA5, "shuai"), (0xCBA8, "shuan"), (0xCBAA, "shuang"), (0xCBAD, "shui"),
    (0xCBB1, "shun"), (0xCBB5, "shuo"), (0xCBB9, "si"), (0xCBC9, "song"), (0xCBD1, "sou"), (0xCBD5, "su"),
    (0xCBE1, "suan"), (0xCBE4, "sui"), (0xCBEF, "sun"), (0xCBF2, "suo"), (0xCBFA, "ta"), (0xCCA5, "tai"),
    (0xCCAE, "tan"), (0xCCC0, "tang"), (0xCCCD, "tao"), (0xCCD8, "te"), (0xCCD9, "teng"), (0xCCDD, "ti"),
    (0xCCEC, "tian"), (0xCCF4, "tiao"), (0xCCF9, "tie"), (0xCCFC, "ting"), (0xCDA8, "tong"), (0xCDB5, "tou"),
    (0xCDB9, "tu"), (0xCDC4, "tuan"), (0xCDC6, "tui"), (0xCDCC, "tun"), (0xCDCF, "tuo"), (0xCDDA, "wa"),
    (0xCDE1, "wai"), (0xCDE3, "wan"), (0xCDF4, "wang"), (0xCDFE, "wei"), (0xCEC1, "wen"), (0xCECB, "weng"),
    (0xCECE, "wo"), (0xCED7, "wu"), (0xCEF4, "xi"), (0xCFB9, "xia"), (0xCFC6, "xian"), (0xCFE0, "xiang"),
    (0xCFF4, "xiao"), (0xD0A8, "xie"), (0xD0BD, "xin"), (0xD0C7, "xing"), (0xD0D6, "xiong"), (0xD0DD, "xiu"),
    (0xD0E6, "xu"), (0xD0F9, "xuan"), (0xD1A5, "xue"), (0xD1AB, "xun"), (0xD1B9, "ya"), (0xD1C9, "yan"),
    (0xD1EA, "yang"), (0xD1FB, "yao"), (0xD2AC, "ye"), (0xD2BB, "yi"), (0xD2F0, "yin"), (0xD3A2, "ying"),
    (0xD3B4, "yo"), (0xD3B5, "yong"), (0xD3C4, "you"), (0xD3D8, "yu"), (0xD4A7, "yuan"), (0xD4BB, "yue"),
    (0xD4C5, "yun"), (0xD4D1, "za"), (0xD4D4, "zai"), (0xD4DB, "zan"), (0xD4DF, "zang"), (0xD4E2, "zao"),
    (0xD4F0, "ze"), (0xD4F4, "zei"), (0xD4F5, "zen"), (0xD4F6, "zeng"), (0xD4FA, "zha"), (0xD5AA, "zhai"),
    (0xD5B0, "zhan"), (0xD5C1, "zhang"), (0xD5D0, "zhao"), (0xD5DA, "zhe"), (0xD5E4, "zhen"), (0xD5F4, "zheng"),
    (0xD6A5, "zhi"), (0xD6D0, "zhong"), (0xD6DB, "zhou"), (0xD6E9, "zhu"), (0xD7A5, "zhua"), (0xD7A7, "zhuai"),
    (0xD7A8, "zhuan"), (0xD7AE, "zhuang"), (0xD7B5, "zhui"), (0xD7BB, "zhun"), (0xD7BD, "zhuo"), (0xD7C8, "zi"),
    (0xD7D7, "zong"), (0xD7DE, "zou"), (0xD7E2, "zu"), (0xD7EA, "zuan"), (0xD7EC, "zui"), (0xD7F0, "zun"),
    (0xD7F2, "zuo"),
];

/// Traditional (HK/TW/variant) & JP Shinjitai -> Simplified Chinese table (2438 unique entries, sorted by char).
const TRAD_TO_SIMP: &[(char, char)] = &[
    ('丟', '丢'), ('両', '两'), ('乗', '乘'), ('亂', '乱'), ('亜', '亚'), ('亞', '亚'), ('仏', '佛'), ('仮', '假'),
    ('伝', '传'), ('佈', '布'), ('佔', '占'), ('併', '并'), ('來', '来'), ('侖', '仑'), ('価', '价'), ('侶', '侣'),
    ('侷', '局'), ('係', '系'), ('俠', '侠'), ('倉', '仓'), ('個', '个'), ('們', '们'), ('値', '值'), ('倫', '伦'),
    ('偉', '伟'), ('偪', '逼'), ('偭', '面'), ('偯', '依'), ('偰', '契'), ('側', '侧'), ('偵', '侦'), ('偽', '伪'),
    ('傎', '颠'), ('傑', '杰'), ('傔', '歉'), ('傖', '伧'), ('傘', '伞'), ('備', '备'), ('傢', '家'), ('傭', '佣'),
    ('傯', '偬'), ('傳', '传'), ('傴', '伛'), ('債', '债'), ('傷', '伤'), ('傾', '倾'), ('僅', '仅'), ('僉', '佥'),
    ('僊', '仙'), ('僎', '撰'), ('僑', '侨'), ('僕', '仆'), ('僞', '伪'), ('僣', '僭'), ('僥', '侥'), ('僨', '偾'),
    ('僱', '雇'), ('價', '价'), ('儀', '仪'), ('儂', '侬'), ('億', '亿'), ('儈', '侩'), ('儉', '俭'), ('儎', '载'),
    ('儐', '傧'), ('儔', '俦'), ('儕', '侪'), ('儘', '尽'), ('償', '偿'), ('優', '优'), ('儲', '储'), ('儳', '巉'),
    ('儵', '倏'), ('儷', '俪'), ('儹', '攒'), ('儺', '傩'), ('儼', '俨'), ('儽', '累'), ('儾', '囊'), ('兇', '凶'),
    ('兌', '兑'), ('児', '儿'), ('兒', '儿'), ('內', '内'), ('兩', '两'), ('円', '圆'), ('冊', '册'), ('冪', '幂'),
    ('凍', '冻'), ('凓', '栗'), ('凜', '凛'), ('処', '处'), ('凱', '凯'), ('別', '别'), ('刪', '删'), ('刼', '劫'),
    ('剄', '刭'), ('則', '则'), ('剋', '克'), ('剛', '刚'), ('剝', '剥'), ('剤', '剂'), ('剮', '剐'), ('剰', '剩'),
    ('剴', '剀'), ('創', '创'), ('劃', '划'), ('劇', '剧'), ('劉', '刘'), ('劊', '刽'), ('劌', '刿'), ('劍', '剑'),
    ('劑', '剂'), ('劒', '剑'), ('劚', '斫'), ('劤', '劲'), ('労', '劳'), ('勀', '克'), ('勁', '劲'), ('勅', '敕'),
    ('動', '动'), ('務', '务'), ('勝', '胜'), ('勞', '劳'), ('勢', '势'), ('勧', '劝'), ('勩', '勚'), ('勱', '迈'),
    ('勲', '勋'), ('勳', '勋'), ('勵', '励'), ('勸', '劝'), ('勻', '匀'), ('匯', '汇'), ('匱', '匮'), ('匳', '奁'),
    ('區', '区'), ('協', '协'), ('単', '单'), ('卨', '契'), ('卻', '却'), ('厙', '厍'), ('厭', '厌'), ('厲', '厉'),
    ('厳', '严'), ('厴', '厣'), ('參', '参'), ('叅', '参'), ('収', '收'), ('叢', '丛'), ('吳', '吴'), ('吶', '呐'),
    ('呂', '吕'), ('呾', '咀'), ('咜', '咤'), ('咼', '呙'), ('員', '员'), ('哢', '咔'), ('哯', '现'), ('哰', '唠'),
    ('唄', '呗'), ('唚', '吣'), ('問', '问'), ('啓', '启'), ('啞', '哑'), ('啟', '启'), ('啢', '两'), ('喚', '唤'),
    ('喞', '唧'), ('喩', '喻'), ('喪', '丧'), ('喫', '吃'), ('喬', '乔'), ('單', '单'), ('喰', '餐'), ('喲', '哟'),
    ('営', '营'), ('嗁', '啼'), ('嗆', '呛'), ('嗎', '吗'), ('嗚', '呜'), ('嗶', '哔'), ('嗹', '连'), ('嘂', '叫'),
    ('嘑', '呼'), ('嘔', '呕'), ('嘗', '尝'), ('嘩', '哗'), ('嘰', '叽'), ('嘳', '咵'), ('噆', '啈'), ('噝', '嘶'),
    ('噟', '应'), ('噠', '哒'), ('噥', '哝'), ('噦', '哕'), ('噲', '哙'), ('嚇', '吓'), ('嚌', '哜'), ('嚔', '嚏'),
    ('嚥', '咽'), ('嚦', '呖'), ('嚫', '衬'), ('嚲', '亸'), ('嚳', '喾'), ('嚴', '严'), ('嚹', '啦'), ('嚾', '欢'),
    ('囀', '转'), ('囁', '嗫'), ('囅', '冁'), ('囈', '呓'), ('囉', '啰'), ('囌', '苏'), ('囑', '嘱'), ('囒', '兰'),
    ('囕', '兰'), ('団', '团'), ('囲', '围'), ('図', '图'), ('圇', '囵'), ('國', '国'), ('圍', '围'), ('園', '园'),
    ('圓', '圆'), ('圖', '图'), ('團', '团'), ('圝', '团'), ('圞', '团'), ('圧', '压'), ('坁', '址'), ('坿', '附'),
    ('垏', '律'), ('垻', '坝'), ('埡', '垭'), ('埣', '碎'), ('埨', '伦'), ('埬', '东'), ('埯', '掩'), ('執', '执'),
    ('堅', '坚'), ('堖', '垴'), ('堯', '尧'), ('報', '报'), ('場', '场'), ('堽', '冈'), ('塄', '楞'), ('塊', '块'),
    ('塋', '莹'), ('塏', '垲'), ('塗', '涂'), ('塚', '冢'), ('塜', '冢'), ('塢', '坞'), ('塤', '埙'), ('塩', '盐'),
    ('塵', '尘'), ('墊', '垫'), ('墜', '坠'), ('墤', '块'), ('墪', '墩'), ('墰', '坛'), ('墲', '模'), ('墳', '坟'),
    ('墺', '澳'), ('墻', '墙'), ('墼', '击'), ('墾', '垦'), ('壇', '坛'), ('壈', '坎'), ('壋', '垱'), ('壌', '壤'),
    ('壎', '埙'), ('壓', '压'), ('壘', '垒'), ('壙', '圹'), ('壚', '垆'), ('壜', '坛'), ('壞', '坏'), ('壟', '垄'),
    ('壡', '睿'), ('壢', '坜'), ('壣', '林'), ('壩', '坝'), ('壪', '湾'), ('壯', '壮'), ('売', '卖'), ('壺', '壶'),
    ('壽', '寿'), ('変', '变'), ('夓', '夏'), ('夠', '够'), ('夢', '梦'), ('夥', '伙'), ('夾', '夹'), ('奧', '奥'),
    ('奨', '奖'), ('奩', '奁'), ('奪', '夺'), ('奫', '渊'), ('奮', '奋'), ('妝', '妆'), ('妸', '阿'), ('姍', '姗'),
    ('娛', '娱'), ('娽', '录'), ('婁', '娄'), ('婦', '妇'), ('婭', '娅'), ('媂', '缔'), ('媼', '媪'), ('媽', '妈'),
    ('嫇', '冥'), ('嫕', '意'), ('嫗', '妪'), ('嫵', '妩'), ('嫻', '娴'), ('嬀', '妫'), ('嬌', '娇'), ('嬙', '嫱'),
    ('嬡', '嫒'), ('嬥', '跳'), ('嬪', '嫔'), ('嬰', '婴'), ('嬸', '婶'), ('孂', '娇'), ('孄', '懒'), ('孆', '婴'),
    ('孇', '双'), ('孌', '娈'), ('孡', '胎'), ('孫', '孙'), ('孮', '宗'), ('孶', '孜'), ('學', '学'), ('孹', '孽'),
    ('孾', '婴'), ('孿', '孪'), ('宆', '穹'), ('宊', '突'), ('実', '实'), ('宮', '宫'), ('寢', '寝'), ('實', '实'),
    ('寧', '宁'), ('審', '审'), ('寫', '写'), ('寬', '宽'), ('寵', '宠'), ('寶', '宝'), ('尀', '叵'), ('將', '将'),
    ('專', '专'), ('尋', '寻'), ('對', '对'), ('導', '导'), ('尟', '鲜'), ('尠', '鲜'), ('尷', '尴'), ('屆', '届'),
    ('屍', '尸'), ('屜', '屉'), ('屢', '屡'), ('層', '层'), ('屬', '属'), ('岡', '冈'), ('岪', '沸'), ('峩', '峨'),
    ('峯', '峰'), ('島', '岛'), ('峽', '峡'), ('崗', '岗'), ('崠', '东'), ('崡', '函'), ('崢', '峥'), ('崣', '委'),
    ('崱', '则'), ('崳', '喻'), ('崶', '封'), ('嵁', '堪'), ('嵄', '美'), ('嵆', '嵇'), ('嵗', '岁'), ('嵡', '翁'),
    ('嵪', '敲'), ('嵲', '臬'), ('嶁', '嵝'), ('嶃', '崭'), ('嶇', '岖'), ('嶋', '岛'), ('嶒', '曾'), ('嶓', '幡'),
    ('嶔', '嵚'), ('嶗', '崂'), ('嶘', '山'), ('嶠', '峤'), ('嶢', '峣'), ('嶤', '峣'), ('嶦', '詹'), ('嶧', '峄'),
    ('嶨', '学'), ('嶮', '崄'), ('嶰', '解'), ('嶲', '巂'), ('嶴', '岙'), ('嶸', '嵘'), ('嶹', '岛'), ('嶺', '岭'),
    ('嶼', '屿'), ('嶽', '岳'), ('巀', '截'), ('巋', '岿'), ('巒', '峦'), ('巔', '巅'), ('巖', '岩'), ('巗', '岩'),
    ('巙', '夔'), ('巜', '川'), ('巣', '巢'), ('巤', '鬣'), ('巸', '颐'), ('巻', '卷'), ('帠', '既'), ('帤', '如'),
    ('帥', '帅'), ('師', '师'), ('帯', '带'), ('帰', '归'), ('帳', '帐'), ('帶', '带'), ('幀', '帧'), ('幃', '帷'),
    ('幎', '幂'), ('幗', '帼'), ('幘', '帻'), ('幙', '幕'), ('幟', '帜'), ('幣', '币'), ('幨', '襜'), ('幫', '帮'),
    ('幬', '帱'), ('幹', '干'), ('幾', '几'), ('庁', '厅'), ('広', '广'), ('庫', '库'), ('廁', '厕'), ('廂', '厢'),
    ('廃', '废'), ('廄', '厩'), ('廈', '厦'), ('廚', '厨'), ('廝', '厮'), ('廞', '欣'), ('廟', '庙'), ('廠', '厂'),
    ('廡', '庑'), ('廢', '废'), ('廣', '广'), ('廩', '廪'), ('廬', '庐'), ('廳', '厅'), ('廵', '巡'), ('弁', '辨'),
    ('弳', '弪'), ('張', '张'), ('強', '强'), ('弾', '弹'), ('彃', '毕'), ('彈', '弹'), ('彌', '弥'), ('彎', '弯'),
    ('彙', '汇'), ('彞', '彝'), ('彠', '彟'), ('彥', '彦'), ('彨', '螭'), ('彫', '雕'), ('徃', '往'), ('後', '后'),
    ('徑', '径'), ('従', '从'), ('從', '从'), ('徠', '徕'), ('復', '复'), ('徵', '征'), ('徹', '彻'), ('応', '应'),
    ('忞', '旻'), ('忢', '悟'), ('忥', '喜'), ('忨', '玩'), ('忭', '抃'), ('忰', '悴'), ('忳', '囤'), ('忺', '掀'),
    ('忼', '慷'), ('怐', '扣'), ('怑', '伴'), ('怚', '沮'), ('怞', '忧'), ('怢', '突'), ('恆', '恒'), ('恥', '耻'),
    ('悁', '怨'), ('悂', '丕'), ('悅', '悦'), ('悆', '预'), ('悇', '除'), ('悊', '哲'), ('悎', '浩'), ('悕', '希'),
    ('悜', '逞'), ('悢', '朗'), ('悩', '恼'), ('悪', '恶'), ('悰', '琮'), ('悳', '德'), ('悵', '怅'), ('悶', '闷'),
    ('悽', '凄'), ('惃', '困'), ('惄', '溺'), ('惇', '敦'), ('惉', '占'), ('惎', '忌'), ('惏', '贪'), ('惓', '拳'),
    ('惔', '谈'), ('惡', '恶'), ('惢', '蕊'), ('惤', '浅'), ('惥', '勇'), ('惪', '德'), ('惱', '恼'), ('惲', '恽'),
    ('惸', '茕'), ('惻', '恻'), ('愄', '畏'), ('愅', '革'), ('愊', '逼'), ('愋', '暖'), ('愌', '涣'), ('愐', '腼'),
    ('愑', '勇'), ('愒', '歇'), ('愓', '荡'), ('愔', '音'), ('愗', '茂'), ('愘', '恪'), ('愙', '恪'), ('愛', '爱'),
    ('愜', '惬'), ('愝', '厌'), ('愞', '懦'), ('愨', '悫'), ('愪', '殒'), ('愭', '齐'), ('愱', '嫉'), ('愲', '骨'),
    ('愴', '怆'), ('愵', '溺'), ('愷', '恺'), ('愸', '整'), ('愹', '容'), ('愺', '草'), ('愽', '博'), ('愾', '忾'),
    ('慁', '混'), ('慂', '涌'), ('慃', '涌'), ('慄', '栗'), ('慅', '骚'), ('慆', '滔'), ('慇', '殷'), ('態', '态'),
    ('慍', '愠'), ('慘', '惨'), ('慚', '惭'), ('慟', '恸'), ('慣', '惯'), ('慤', '悫'), ('慪', '怄'), ('慫', '怂'),
    ('慬', '仅'), ('慮', '虑'), ('慳', '悭'), ('慶', '庆'), ('慼', '戚'), ('憂', '忧'), ('憊', '惫'), ('憐', '怜'),
    ('憑', '凭'), ('憒', '愦'), ('憕', '澄'), ('憖', '慭'), ('憚', '惮'), ('憝', '怼'), ('憤', '愤'), ('憫', '悯'),
    ('憮', '怃'), ('憲', '宪'), ('憶', '忆'), ('憷', '怵'), ('懇', '恳'), ('應', '应'), ('懌', '怿'), ('懍', '懔'),
    ('懐', '怀'), ('懕', '厌'), ('懖', '怯'), ('懗', '吓'), ('懘', '滞'), ('懙', '预'), ('懚', '隐'), ('懛', '代'),
    ('懜', '梦'), ('懝', '碍'), ('懞', '蒙'), ('懟', '怼'), ('懣', '懑'), ('懤', '愁'), ('懥', '质'), ('懧', '弱'),
    ('懨', '恹'), ('懩', '养'), ('懪', '暴'), ('懫', '质'), ('懬', '旷'), ('懭', '旷'), ('懮', '忧'), ('懯', '夫'),
    ('懱', '灭'), ('懲', '惩'), ('懶', '懒'), ('懷', '怀'), ('懸', '悬'), ('懺', '忏'), ('懼', '惧'), ('懽', '欢'),
    ('懾', '慑'), ('戀', '恋'), ('戂', '靡'), ('戃', '倘'), ('戄', '惧'), ('戇', '戆'), ('戔', '戋'), ('戦', '战'),
    ('戧', '戗'), ('戩', '戬'), ('戰', '战'), ('戲', '戏'), ('戶', '户'), ('払', '拂'), ('抜', '拔'), ('択', '择'),
    ('拋', '抛'), ('拝', '拜'), ('拠', '据'), ('挙', '举'), ('挾', '挟'), ('挿', '插'), ('捜', '搜'), ('捨', '舍'),
    ('捫', '扪'), ('捲', '卷'), ('掃', '扫'), ('掄', '抡'), ('掗', '挜'), ('掙', '挣'), ('掛', '挂'), ('採', '采'),
    ('揀', '拣'), ('揚', '扬'), ('換', '换'), ('揮', '挥'), ('揺', '摇'), ('損', '损'), ('搖', '摇'), ('搗', '捣'),
    ('搶', '抢'), ('搾', '榨'), ('摂', '摄'), ('摑', '掴'), ('摜', '掼'), ('摟', '搂'), ('摣', '揸'), ('摯', '挚'),
    ('摳', '抠'), ('摶', '抟'), ('摺', '折'), ('摻', '掺'), ('撈', '捞'), ('撐', '撑'), ('撓', '挠'), ('撚', '捻'),
    ('撝', '挥'), ('撣', '掸'), ('撥', '拨'), ('撫', '抚'), ('撲', '扑'), ('撳', '揿'), ('撻', '挞'), ('撿', '捡'),
    ('擁', '拥'), ('擄', '掳'), ('擇', '择'), ('擊', '击'), ('擋', '挡'), ('擔', '担'), ('據', '据'), ('擠', '挤'),
    ('擬', '拟'), ('擯', '摈'), ('擰', '拧'), ('擱', '搁'), ('擲', '掷'), ('擴', '扩'), ('擷', '撷'), ('擺', '摆'),
    ('擻', '擞'), ('擼', '撸'), ('擾', '扰'), ('攄', '摅'), ('攆', '撵'), ('攏', '拢'), ('攔', '拦'), ('攖', '撄'),
    ('攙', '搀'), ('攛', '撺'), ('攜', '携'), ('攝', '摄'), ('攢', '攒'), ('攣', '挛'), ('攤', '摊'), ('攪', '搅'),
    ('攬', '揽'), ('敓', '夺'), ('敗', '败'), ('敘', '叙'), ('敵', '敌'), ('數', '数'), ('斂', '敛'), ('斃', '毙'),
    ('斉', '齐'), ('斎', '斋'), ('斕', '斓'), ('斬', '斩'), ('斷', '断'), ('於', '于'), ('昇', '升'), ('時', '时'),
    ('晉', '晋'), ('晝', '昼'), ('晩', '晚'), ('暁', '晓'), ('暈', '晕'), ('暉', '晖'), ('暘', '旸'), ('暢', '畅'),
    ('暦', '历'), ('暫', '暂'), ('暱', '昵'), ('曄', '晔'), ('曆', '历'), ('曇', '昙'), ('曉', '晓'), ('曖', '暧'),
    ('曠', '旷'), ('曬', '晒'), ('書', '书'), ('會', '会'), ('朧', '胧'), ('東', '东'), ('枱', '台'), ('柵', '栅'),
    ('栄', '荣'), ('桜', '樱'), ('桟', '栈'), ('梔', '栀'), ('梘', '枧'), ('條', '条'), ('梟', '枭'), ('棄', '弃'),
    ('棖', '枨'), ('棗', '枣'), ('棟', '栋'), ('棧', '栈'), ('棲', '栖'), ('棶', '梾'), ('検', '检'), ('楊', '杨'),
    ('楓', '枫'), ('楨', '桢'), ('業', '业'), ('極', '极'), ('楽', '乐'), ('榪', '杩'), ('榮', '荣'), ('榿', '桤'),
    ('構', '构'), ('槍', '枪'), ('槓', '杠'), ('様', '样'), ('槳', '桨'), ('樁', '桩'), ('樂', '乐'), ('樅', '枞'),
    ('樓', '楼'), ('標', '标'), ('樞', '枢'), ('樣', '样'), ('権', '权'), ('樸', '朴'), ('樹', '树'), ('樺', '桦'), ('橈', '桡'),
    ('橋', '桥'), ('機', '机'), ('橢', '椭'), ('橫', '横'), ('檁', '檩'), ('檉', '柽'), ('檔', '档'), ('檜', '桧'),
    ('檢', '检'), ('檯', '台'), ('檳', '槟'), ('檸', '柠'), ('檻', '槛'), ('櫃', '柜'), ('櫓', '橹'), ('櫚', '榈'),
    ('櫛', '栉'), ('櫝', '椟'), ('櫞', '橼'), ('櫟', '栎'), ('櫥', '橱'), ('櫧', '槠'), ('櫨', '栌'), ('櫪', '枥'),
    ('櫫', '橥'), ('櫬', '榇'), ('櫱', '蘖'), ('櫳', '栊'), ('櫸', '榉'), ('櫻', '樱'), ('欄', '栏'), ('權', '权'),
    ('欒', '栾'), ('欖', '榄'), ('欞', '棂'), ('欽', '钦'), ('歎', '叹'), ('歐', '欧'), ('歓', '欢'), ('歡', '欢'),
    ('歩', '步'), ('歯', '齿'), ('歲', '岁'), ('歳', '岁'), ('歴', '历'), ('歷', '历'), ('歸', '归'), ('歿', '殁'),
    ('殘', '残'), ('殞', '殒'), ('殤', '殇'), ('殫', '殚'), ('殭', '僵'), ('殮', '殓'), ('殯', '殡'), ('殲', '歼'),
    ('殺', '杀'), ('殼', '壳'), ('毀', '毁'), ('毆', '殴'), ('毿', '毵'), ('氂', '牦'), ('氈', '毡'), ('気', '气'),
    ('氣', '气'), ('氫', '氢'), ('氬', '氩'), ('氷', '冰'), ('決', '决'), ('沒', '没'), ('沖', '冲'), ('沢', '泽'),
    ('況', '况'), ('洩', '泄'), ('洶', '汹'), ('浄', '净'), ('浜', '滨'), ('浹', '浃'), ('涇', '泾'), ('涙', '泪'),
    ('涼', '凉'), ('淒', '凄'), ('淚', '泪'), ('淥', '渌'), ('淨', '净'), ('淩', '凌'), ('淪', '沦'), ('淵', '渊'),
    ('淶', '涞'), ('淺', '浅'), ('済', '济'), ('渉', '涉'), ('渋', '涩'), ('渙', '涣'), ('減', '减'), ('渦', '涡'),
    ('測', '测'), ('渾', '浑'), ('湊', '凑'), ('湞', '浈'), ('湧', '涌'), ('湯', '汤'), ('満', '满'), ('溈', '沩'),
    ('溝', '沟'), ('溫', '温'), ('溼', '湿'), ('滄', '沧'), ('滅', '灭'), ('滌', '涤'), ('滎', '荥'), ('滝', '泷'),
    ('滬', '沪'), ('滯', '滞'), ('滲', '渗'), ('滷', '卤'), ('滸', '浒'), ('滾', '滚'), ('滿', '满'), ('漁', '渔'),
    ('漚', '沤'), ('漢', '汉'), ('漣', '涟'), ('漬', '渍'), ('漲', '涨'), ('漵', '溆'), ('漸', '渐'), ('漿', '浆'),
    ('潁', '颍'), ('潑', '泼'), ('潔', '洁'), ('潤', '润'), ('潯', '浔'), ('潰', '溃'), ('潷', '滗'), ('潿', '涠'),
    ('澀', '涩'), ('澁', '涩'), ('澆', '浇'), ('澇', '涝'), ('澗', '涧'), ('澠', '渑'), ('澤', '泽'), ('澦', '滪'),
    ('澩', '泶'), ('澮', '浍'), ('澱', '淀'), ('濁', '浊'), ('濃', '浓'), ('濕', '湿'), ('濘', '泞'), ('濟', '济'),
    ('濤', '涛'), ('濫', '滥'), ('濱', '滨'), ('濶', '阔'), ('濺', '溅'), ('濼', '泺'), ('濾', '滤'), ('瀅', '滢'),
    ('瀆', '渎'), ('瀉', '泻'), ('瀋', '沈'), ('瀏', '浏'), ('瀘', '泸'), ('瀝', '沥'), ('瀠', '濙'), ('瀧', '泷'),
    ('瀲', '潋'), ('瀾', '澜'), ('灃', '沣'), ('灄', '滠'), ('灑', '洒'), ('灘', '滩'), ('灣', '湾'), ('灤', '滦'),
    ('災', '灾'), ('為', '为'), ('烏', '乌'), ('烴', '烃'), ('無', '无'), ('焼', '烧'), ('煆', '煅'), ('煉', '炼'),
    ('煒', '炜'), ('煙', '烟'), ('煥', '焕'), ('煩', '烦'), ('煬', '炀'), ('熒', '荧'), ('熗', '炝'), ('熱', '热'),
    ('熾', '炽'), ('燁', '烨'), ('燈', '灯'), ('燉', '炖'), ('燒', '烧'), ('燙', '烫'), ('燜', '焖'), ('營', '营'),
    ('燦', '灿'), ('燭', '烛'), ('燴', '烩'), ('燻', '熏'), ('燼', '烬'), ('燾', '焘'), ('爍', '烁'), ('爐', '炉'),
    ('爛', '烂'), ('爭', '争'), ('爲', '为'), ('爺', '爷'), ('爾', '尔'), ('牀', '床'), ('牆', '墙'), ('牘', '牍'),
    ('牽', '牵'), ('犠', '牺'), ('犢', '犊'), ('犧', '牺'), ('狀', '状'), ('狹', '狭'), ('狽', '狈'), ('猙', '狰'),
    ('猟', '猎'), ('猶', '犹'), ('猻', '狲'), ('獁', '犸'), ('獄', '狱'), ('獅', '狮'), ('獎', '奖'), ('獣', '兽'),
    ('獨', '独'), ('獪', '狯'), ('獫', '猃'), ('獲', '获'), ('獵', '猎'), ('獷', '犷'), ('獸', '兽'), ('獺', '獭'),
    ('獻', '献'), ('獼', '猕'), ('玀', '猡'), ('玨', '珏'), ('現', '现'), ('瑋', '玮'), ('瑤', '瑶'), ('瑩', '莹'),
    ('瑪', '玛'), ('璡', '琎'), ('璣', '玑'), ('環', '环'), ('璽', '玺'), ('瓊', '琼'), ('瓏', '珑'), ('瓔', '璎'),
    ('瓚', '瓒'), ('甌', '瓯'), ('甕', '瓮'), ('產', '产'), ('産', '产'), ('畝', '亩'), ('畢', '毕'), ('畧', '略'),
    ('畫', '画'), ('異', '异'), ('畳', '叠'), ('當', '当'), ('疇', '畴'), ('疊', '叠'), ('瘋', '疯'), ('瘍', '疡'),
    ('瘞', '瘗'), ('瘡', '疮'), ('瘧', '疟'), ('療', '疗'), ('癉', '瘅'), ('癒', '愈'), ('癘', '疠'), ('癟', '瘪'),
    ('癡', '痴'), ('癢', '痒'), ('癤', '疖'), ('癥', '症'), ('癧', '疬'), ('癩', '癞'), ('癬', '癣'), ('癮', '瘾'),
    ('癱', '瘫'), ('発', '发'), ('發', '发'), ('皚', '皑'), ('皺', '皱'), ('盜', '盗'), ('盞', '盏'), ('盡', '尽'),
    ('監', '监'), ('盤', '盘'), ('盧', '卢'), ('盪', '荡'), ('県', '县'), ('眾', '众'), ('睜', '睁'), ('瞇', '眯'),
    ('瞞', '瞒'), ('瞭', '了'), ('矚', '瞩'), ('矯', '矫'), ('砕', '碎'), ('硜', '硁'), ('硤', '硖'), ('硨', '砗'),
    ('硯', '砚'), ('碩', '硕'), ('碭', '砀'), ('碸', '砜'), ('確', '确'), ('碼', '码'), ('磑', '硙'), ('磚', '砖'),
    ('磣', '碜'), ('磧', '碛'), ('磯', '矶'), ('磽', '硗'), ('礆', '碱'), ('礎', '础'), ('礙', '碍'), ('礦', '矿'),
    ('礪', '砺'), ('礫', '砾'), ('礬', '矾'), ('礱', '砻'), ('祿', '禄'), ('禍', '祸'), ('禎', '祯'), ('禕', '祎'),
    ('禦', '御'), ('禪', '禅'), ('禮', '礼'), ('禰', '祢'), ('禱', '祷'), ('禿', '秃'), ('秈', '籼'), ('稅', '税'),
    ('稈', '秆'), ('稟', '禀'), ('種', '种'), ('稱', '称'), ('穀', '谷'), ('穂', '穗'), ('穌', '稣'), ('積', '积'),
    ('穎', '颖'), ('穏', '稳'), ('穠', '秾'), ('穡', '穑'), ('穢', '秽'), ('穩', '稳'), ('窩', '窝'), ('窪', '洼'),
    ('窮', '穷'), ('窯', '窑'), ('窺', '窥'), ('竄', '窜'), ('竅', '窍'), ('竇', '窦'), ('竊', '窃'), ('竜', '龙'),
    ('競', '竞'), ('筆', '笔'), ('筍', '笋'), ('筧', '笕'), ('箋', '笺'), ('箏', '筝'), ('節', '节'), ('範', '范'),
    ('築', '筑'), ('篤', '笃'), ('篩', '筛'), ('簀', '箦'), ('簞', '箪'), ('簡', '简'), ('簽', '签'), ('簾', '帘'),
    ('籃', '篮'), ('籌', '筹'), ('籙', '箓'), ('籜', '箨'), ('籟', '籁'), ('籠', '笼'), ('籤', '签'), ('籩', '笾'),
    ('籪', '簖'), ('籬', '篱'), ('籲', '吁'), ('粋', '粹'), ('粵', '粤'), ('糝', '糁'), ('糞', '粪'), ('糧', '粮'),
    ('糲', '粝'), ('糴', '籴'), ('糶', '粜'), ('糾', '纠'), ('紀', '纪'), ('紂', '纣'), ('約', '约'), ('紅', '红'),
    ('紆', '纡'), ('紇', '纥'), ('紈', '纨'), ('紋', '纹'), ('納', '纳'), ('紐', '纽'), ('紓', '纾'), ('純', '纯'),
    ('紕', '纰'), ('紖', '纼'), ('紗', '纱'), ('紙', '纸'), ('級', '级'), ('紛', '纷'), ('紡', '纺'), ('紮', '扎'),
    ('細', '细'), ('紱', '绂'), ('紳', '绅'), ('紹', '绍'), ('紺', '绀'), ('紼', '绋'), ('紿', '绐'), ('絀', '绌'),
    ('終', '终'), ('組', '组'), ('絆', '绊'), ('絏', '绁'), ('結', '结'), ('絕', '绝'), ('絛', '绦'), ('絞', '绞'),
    ('絡', '络'), ('絢', '绚'), ('給', '给'), ('絨', '绒'), ('絰', '绖'), ('統', '统'), ('絲', '丝'), ('絳', '绛'),
    ('絵', '绘'), ('絹', '绢'), ('綁', '绑'), ('綃', '绡'), ('綆', '绠'), ('綈', '绨'), ('綏', '绥'), ('經', '经'),
    ('継', '继'), ('続', '续'), ('綜', '综'), ('綠', '绿'), ('綢', '绸'), ('綣', '绻'), ('綫', '线'), ('綬', '绶'),
    ('維', '维'), ('綰', '绾'), ('綱', '纲'), ('網', '网'), ('綴', '缀'), ('綸', '纶'), ('綹', '绺'), ('綺', '绮'),
    ('綻', '绽'), ('綽', '绰'), ('綾', '绫'), ('綿', '绵'), ('緄', '绲'), ('緇', '缁'), ('緊', '紧'), ('緋', '绯'),
    ('総', '总'), ('緑', '绿'), ('緒', '绪'), ('緗', '缃'), ('緘', '缄'), ('緙', '缂'), ('線', '线'), ('緝', '缉'),
    ('緞', '缎'), ('締', '缔'), ('緣', '缘'), ('緦', '缌'), ('編', '编'), ('緩', '缓'), ('緬', '缅'), ('緯', '纬'),
    ('緲', '缈'), ('練', '练'), ('緶', '缏'), ('緹', '缇'), ('緻', '致'), ('縁', '缘'), ('縄', '绳'), ('縈', '萦'),
    ('縐', '绉'), ('縕', '缊'), ('縣', '县'), ('縦', '纵'), ('縫', '缝'), ('縮', '缩'), ('縰', '纚'), ('縱', '纵'),
    ('縲', '缧'), ('縵', '缦'), ('縶', '絷'), ('縹', '缥'), ('總', '总'), ('績', '绩'), ('繃', '绷'), ('繅', '缫'),
    ('繆', '缪'), ('繊', '纤'), ('織', '织'), ('繕', '缮'), ('繚', '缭'), ('繞', '绕'), ('繡', '绣'), ('繢', '缋'),
    ('繩', '绳'), ('繪', '绘'), ('繫', '系'), ('繭', '茧'), ('繮', '缰'), ('繰', '缲'), ('繳', '缴'), ('繹', '绎'),
    ('繼', '继'), ('繽', '缤'), ('繾', '缱'), ('纈', '缬'), ('纊', '纩'), ('續', '续'), ('纏', '缠'), ('纓', '缨'),
    ('纔', '才'), ('纖', '纤'), ('纜', '缆'), ('缽', '钵'), ('罇', '樽'), ('罰', '罚'), ('罵', '骂'), ('罷', '罢'),
    ('羅', '罗'), ('羆', '罴'), ('羈', '羁'), ('羋', '芈'), ('羣', '群'), ('羥', '羟'), ('羨', '羡'), ('義', '义'),
    ('習', '习'), ('翹', '翘'), ('翺', '翱'), ('耬', '耧'), ('聖', '圣'), ('聞', '闻'), ('聯', '联'), ('聰', '聪'),
    ('聲', '声'), ('聳', '耸'), ('聴', '听'), ('聶', '聂'), ('職', '职'), ('聽', '听'), ('聾', '聋'), ('肅', '肃'),
    ('脅', '胁'), ('脈', '脉'), ('脛', '胫'), ('脫', '脱'), ('脳', '脑'), ('脹', '胀'), ('腎', '肾'), ('腦', '脑'),
    ('腫', '肿'), ('腳', '脚'), ('腸', '肠'), ('膃', '腽'), ('膚', '肤'), ('膠', '胶'), ('膩', '腻'), ('膽', '胆'),
    ('膾', '脍'), ('膿', '脓'), ('臉', '脸'), ('臍', '脐'), ('臏', '膑'), ('臓', '脏'), ('臘', '腊'), ('臚', '胪'),
    ('臠', '脔'), ('臥', '卧'), ('臨', '临'), ('臺', '台'), ('與', '与'), ('興', '兴'), ('舉', '举'), ('舊', '旧'),
    ('艙', '舱'), ('艦', '舰'), ('艫', '舻'), ('艱', '艰'), ('艷', '艳'), ('芸', '艺'), ('苧', '苎'), ('茲', '兹'),
    ('荊', '荆'), ('莊', '庄'), ('莖', '茎'), ('莢', '荚'), ('莧', '苋'), ('華', '华'), ('萇', '苌'), ('萊', '莱'),
    ('萬', '万'), ('萵', '莴'), ('葉', '叶'), ('葒', '荭'), ('葦', '苇'), ('葷', '荤'), ('蒼', '苍'), ('蓀', '荪'),
    ('蓋', '盖'), ('蓮', '莲'), ('蓴', '莼'), ('蓽', '荜'), ('蔞', '蒌'), ('蔣', '蒋'), ('蔥', '葱'), ('蔭', '荫'),
    ('蔵', '藏'), ('蕁', '荨'), ('蕆', '蒇'), ('蕎', '荞'), ('蕒', '荬'), ('蕕', '莸'), ('蕘', '荛'), ('蕢', '蒉'),
    ('蕩', '荡'), ('蕪', '芜'), ('蕭', '萧'), ('薈', '荟'), ('薊', '蓟'), ('薌', '芗'), ('薔', '蔷'), ('薘', '荙'),
    ('薟', '莶'), ('薦', '荐'), ('薩', '萨'), ('薫', '熏'), ('薬', '药'), ('薺', '荠'), ('藍', '蓝'), ('藎', '荩'),
    ('藝', '艺'), ('藥', '药'), ('藪', '薮'), ('藶', '苈'), ('藺', '蔺'), ('蘆', '芦'), ('蘇', '苏'), ('蘊', '蕴'),
    ('蘋', '苹'), ('蘚', '藓'), ('蘢', '茏'), ('蘭', '兰'), ('蘺', '蓠'), ('蘿', '萝'), ('處', '处'), ('虛', '虚'),
    ('虜', '虏'), ('號', '号'), ('虧', '亏'), ('虯', '虬'), ('蛍', '萤'), ('蝕', '蚀'), ('蝦', '虾'), ('螞', '蚂'),
    ('螢', '萤'), ('蟄', '蛰'), ('蟈', '蝈'), ('蟎', '螨'), ('蟬', '蝉'), ('蟯', '蛲'), ('蟲', '虫'), ('蟶', '蛏'),
    ('蟻', '蚁'), ('蠆', '虿'), ('蠐', '蛴'), ('蠑', '蝾'), ('蠔', '蚝'), ('蠟', '蜡'), ('蠣', '蛎'), ('蠱', '蛊'),
    ('蠶', '蚕'), ('蠻', '蛮'), ('衆', '众'), ('術', '术'), ('衛', '卫'), ('衝', '冲'), ('衞', '卫'), ('袞', '衮'),
    ('裏', '里'), ('補', '补'), ('裝', '装'), ('裡', '里'), ('製', '制'), ('複', '复'), ('褌', '裈'), ('褲', '裤'),
    ('褸', '褛'), ('褻', '亵'), ('襇', '裥'), ('襖', '袄'), ('襠', '裆'), ('襤', '褴'), ('襪', '袜'), ('襯', '衬'),
    ('襲', '袭'), ('覇', '霸'), ('見', '见'), ('規', '规'), ('覓', '觅'), ('視', '视'), ('覚', '觉'), ('覡', '觋'),
    ('覧', '览'), ('親', '亲'), ('覬', '觊'), ('覯', '觏'), ('観', '观'), ('覷', '觑'), ('覺', '觉'), ('覽', '览'),
    ('覿', '觌'), ('觀', '观'), ('觶', '觯'), ('觸', '触'), ('訂', '订'), ('訃', '讣'), ('計', '计'), ('訊', '讯'),
    ('訌', '讧'), ('討', '讨'), ('訓', '训'), ('訕', '讪'), ('訖', '讫'), ('記', '记'), ('訛', '讹'), ('訝', '讶'),
    ('訟', '讼'), ('訣', '诀'), ('訥', '讷'), ('訪', '访'), ('設', '设'), ('許', '许'), ('訳', '译'), ('訴', '诉'),
    ('訶', '诃'), ('診', '诊'), ('詁', '诂'), ('詆', '诋'), ('詎', '讵'), ('詐', '诈'), ('詒', '诒'), ('評', '评'),
    ('詛', '诅'), ('詞', '词'), ('詠', '咏'), ('詡', '诩'), ('詢', '询'), ('詣', '诣'), ('試', '试'), ('詩', '诗'),
    ('詫', '诧'), ('詬', '诟'), ('詭', '诡'), ('詮', '诠'), ('詰', '诘'), ('話', '话'), ('該', '该'), ('詳', '详'),
    ('詼', '诙'), ('詿', '诖'), ('誅', '诛'), ('誇', '夸'), ('誕', '诞'), ('誘', '诱'), ('誠', '诚'), ('誤', '误'),
    ('誥', '诰'), ('誦', '诵'), ('誨', '诲'), ('說', '说'), ('説', '说'), ('読', '读'), ('誰', '谁'), ('課', '课'),
    ('誶', '谇'), ('誹', '诽'), ('誼', '谊'), ('調', '调'), ('諂', '谄'), ('諄', '谆'), ('談', '谈'), ('諉', '诿'),
    ('請', '请'), ('諍', '诤'), ('諏', '诹'), ('諑', '诼'), ('諒', '谅'), ('論', '论'), ('諗', '谂'), ('諛', '谀'),
    ('諜', '谍'), ('諞', '谝'), ('諡', '谥'), ('諢', '诨'), ('諤', '谔'), ('諦', '谛'), ('諧', '谐'), ('諫', '谏'),
    ('諭', '谕'), ('諮', '咨'), ('諱', '讳'), ('諳', '谙'), ('諷', '讽'), ('諸', '诸'), ('諺', '谚'), ('諼', '谖'),
    ('諾', '诺'), ('謀', '谋'), ('謁', '谒'), ('謂', '谓'), ('謊', '谎'), ('謎', '谜'), ('謐', '谧'), ('謔', '谑'),
    ('謗', '谤'), ('謙', '谦'), ('講', '讲'), ('謝', '谢'), ('謠', '谣'), ('謡', '谣'), ('謫', '谪'), ('謬', '谬'),
    ('謳', '讴'), ('謹', '谨'), ('謾', '谩'), ('證', '证'), ('譎', '谲'), ('譖', '谮'), ('識', '识'), ('譙', '谯'),
    ('譚', '谭'), ('譜', '谱'), ('譫', '谵'), ('譯', '译'), ('議', '议'), ('譴', '谴'), ('護', '护'), ('譾', '谫'),
    ('讀', '读'), ('變', '变'), ('讎', '仇'), ('讒', '谗'), ('讓', '让'), ('讕', '谰'), ('讖', '谶'), ('豈', '岂'),
    ('豊', '丰'), ('豎', '竖'), ('豐', '丰'), ('豔', '艳'), ('豬', '猪'), ('貓', '猫'), ('貝', '贝'), ('貞', '贞'),
    ('負', '负'), ('財', '财'), ('貢', '贡'), ('貧', '贫'), ('貨', '货'), ('販', '贩'), ('貪', '贪'), ('貫', '贯'),
    ('責', '责'), ('貯', '贮'), ('貰', '贳'), ('貲', '赀'), ('貳', '贰'), ('貴', '贵'), ('貶', '贬'), ('買', '买'),
    ('貸', '贷'), ('貺', '贶'), ('費', '费'), ('貼', '贴'), ('貽', '贻'), ('貿', '贸'), ('賀', '贺'), ('賁', '贲'),
    ('賂', '赂'), ('賃', '赁'), ('賄', '贿'), ('賅', '赅'), ('資', '资'), ('賈', '贾'), ('賊', '贼'), ('賒', '赊'),
    ('賓', '宾'), ('賙', '赒'), ('賚', '赉'), ('賜', '赐'), ('賞', '赏'), ('賠', '赔'), ('賢', '贤'), ('賣', '卖'),
    ('賤', '贱'), ('賦', '赋'), ('賧', '赕'), ('質', '质'), ('賬', '账'), ('賭', '赌'), ('賴', '赖'), ('賵', '赗'),
    ('賺', '赚'), ('賻', '赙'), ('購', '购'), ('賽', '赛'), ('賾', '赜'), ('贄', '贽'), ('贅', '赘'), ('贈', '赠'),
    ('贊', '赞'), ('贍', '赡'), ('贏', '赢'), ('贓', '赃'), ('贖', '赎'), ('贛', '赣'), ('趕', '赶'), ('趙', '赵'),
    ('趨', '趋'), ('跡', '迹'), ('踐', '践'), ('踴', '踊'), ('蹌', '跄'), ('蹕', '跸'), ('蹤', '踪'), ('躍', '跃'),
    ('躑', '踯'), ('躒', '跞'), ('躕', '蹰'), ('躡', '蹑'), ('軀', '躯'), ('車', '车'), ('軋', '轧'), ('軌', '轨'),
    ('軍', '军'), ('軒', '轩'), ('軛', '轭'), ('軟', '软'), ('転', '转'), ('軫', '轸'), ('軲', '轱'), ('軸', '轴'),
    ('軹', '轵'), ('軺', '轺'), ('軻', '轲'), ('軼', '轶'), ('軾', '轼'), ('較', '较'), ('輅', '辂'), ('輇', '辁'),
    ('輈', '辀'), ('載', '载'), ('輊', '轾'), ('輒', '辄'), ('輔', '辅'), ('輕', '轻'), ('輛', '辆'), ('輜', '辎'),
    ('輝', '辉'), ('輞', '辋'), ('輟', '辍'), ('輥', '辊'), ('輦', '辇'), ('輩', '辈'), ('輪', '轮'), ('輬', '辌'),
    ('輯', '辑'), ('輳', '辏'), ('輸', '输'), ('輻', '辐'), ('輾', '辗'), ('輿', '舆'), ('轂', '毂'), ('轄', '辖'),
    ('轅', '辕'), ('轆', '辘'), ('轉', '转'), ('轍', '辙'), ('轎', '轿'), ('轟', '轰'), ('轡', '辔'), ('轢', '轹'),
    ('轤', '轳'), ('辦', '办'), ('辭', '辞'), ('辮', '辫'), ('辯', '辩'), ('農', '农'), ('辺', '边'), ('逓', '递'),
    ('逕', '径'), ('這', '这'), ('連', '连'), ('進', '进'), ('遅', '迟'), ('遊', '游'), ('運', '运'), ('過', '过'),
    ('達', '达'), ('違', '违'), ('遙', '遥'), ('遜', '逊'), ('遞', '递'), ('遠', '远'), ('適', '适'), ('遲', '迟'),
    ('遷', '迁'), ('選', '选'), ('遺', '遗'), ('遼', '辽'), ('邁', '迈'), ('還', '还'), ('邇', '迩'), ('邊', '边'),
    ('邏', '逻'), ('邐', '逦'), ('郟', '郏'), ('郵', '邮'), ('鄆', '郓'), ('鄉', '乡'), ('鄒', '邹'), ('鄔', '邬'),
    ('鄧', '邓'), ('鄭', '郑'), ('鄰', '邻'), ('鄴', '邺'), ('鄶', '郐'), ('鄺', '邝'), ('酈', '郦'), ('酔', '醉'),
    ('醜', '丑'), ('醞', '酝'), ('醫', '医'), ('醬', '酱'), ('醱', '酦'), ('醸', '酿'), ('釀', '酿'), ('釁', '衅'),
    ('釈', '释'), ('釋', '释'), ('釐', '厘'), ('釓', '钆'), ('釔', '钇'), ('釕', '钌'), ('釗', '钊'), ('釘', '钉'),
    ('釙', '钋'), ('針', '针'), ('釣', '钓'), ('釤', '钐'), ('釧', '钏'), ('釩', '钒'), ('釵', '钗'), ('釷', '钍'),
    ('釹', '钕'), ('釺', '钎'), ('鈀', '钯'), ('鈁', '钫'), ('鈄', '钭'), ('鈈', '钚'), ('鈉', '钠'), ('鈍', '钝'),
    ('鈐', '钤'), ('鈑', '钣'), ('鈔', '钞'), ('鈕', '钮'), ('鈞', '钧'), ('鈣', '钙'), ('鈥', '钬'), ('鈦', '钛'),
    ('鈧', '钪'), ('鈮', '铌'), ('鈰', '铈'), ('鈳', '钶'), ('鈴', '铃'), ('鈷', '钴'), ('鈸', '钹'), ('鈹', '铍'),
    ('鈺', '钰'), ('鈽', '钸'), ('鈾', '铀'), ('鈿', '钿'), ('鉀', '钾'), ('鉄', '铁'), ('鉅', '钜'), ('鉈', '铊'),
    ('鉉', '铉'), ('鉍', '铋'), ('鉑', '铂'), ('鉕', '钷'), ('鉗', '钳'), ('鉚', '铆'), ('鉛', '铅'), ('鉞', '钺'),
    ('鉤', '钩'), ('鉦', '钲'), ('鉬', '钼'), ('鉭', '钽'), ('鉱', '矿'), ('鉸', '铰'), ('鉺', '铒'), ('鉿', '铪'),
    ('銀', '银'), ('銃', '铳'), ('銅', '铜'), ('銑', '铣'), ('銒', '钘'), ('銓', '铨'), ('銖', '铢'), ('銘', '铭'),
    ('銚', '铫'), ('銠', '铑'), ('銣', '铷'), ('銥', '铱'), ('銦', '铟'), ('銨', '铵'), ('銩', '铥'), ('銪', '铕'),
    ('銫', '铯'), ('銬', '铐'), ('銱', '铞'), ('銳', '锐'), ('銷', '销'), ('銻', '锑'), ('銼', '锉'), ('鋁', '铝'),
    ('鋃', '锒'), ('鋅', '锌'), ('鋇', '钡'), ('鋌', '铤'), ('鋏', '铗'), ('鋒', '锋'), ('鋙', '铻'), ('鋝', '锊'),
    ('鋟', '锓'), ('鋣', '铘'), ('鋤', '锄'), ('鋥', '锃'), ('鋦', '锔'), ('鋨', '锇'), ('鋪', '铺'), ('鋯', '锆'),
    ('鋰', '锂'), ('鋱', '铽'), ('鋳', '铸'), ('鋶', '锍'), ('鋸', '锯'), ('鋼', '钢'), ('錁', '锞'), ('錄', '录'),
    ('錆', '锖'), ('錐', '锥'), ('錒', '锕'), ('錕', '锟'), ('錘', '锤'), ('錙', '锱'), ('錚', '铮'), ('錟', '锬'),
    ('錠', '锭'), ('錡', '锜'), ('錢', '钱'), ('錦', '锦'), ('錨', '锚'), ('錫', '锡'), ('錬', '炼'), ('錮', '锢'),
    ('錯', '错'), ('録', '录'), ('錳', '锰'), ('錸', '铼'), ('鍀', '锝'), ('鍆', '钔'), ('鍇', '锴'), ('鍋', '锅'),
    ('鍍', '镀'), ('鍔', '锷'), ('鍘', '铡'), ('鍛', '锻'), ('鍤', '锸'), ('鍥', '锲'), ('鍬', '锹'), ('鍵', '键'),
    ('鍶', '锶'), ('鍺', '锗'), ('鍾', '钟'), ('鎂', '镁'), ('鎕', '镋'), ('鎖', '锁'), ('鎡', '镃'), ('鎢', '钨'),
    ('鎧', '铠'), ('鎩', '铩'), ('鎪', '锼'), ('鎬', '镐'), ('鎮', '镇'), ('鎳', '镍'), ('鎵', '镓'), ('鎿', '镎'),
    ('鏃', '镞'), ('鏇', '旋'), ('鏈', '链'), ('鏌', '镆'), ('鏍', '镙'), ('鏐', '镠'), ('鏑', '镝'), ('鏗', '铿'),
    ('鏘', '锵'), ('鏟', '铲'), ('鏡', '镜'), ('鏤', '镂'), ('鏨', '錾'), ('鏵', '铧'), ('鏷', '镤'), ('鏹', '镪'),
    ('鏽', '锈'), ('鐋', '铴'), ('鐐', '镣'), ('鐒', '铹'), ('鐓', '镦'), ('鐔', '镡'), ('鐖', '镄'), ('鐘', '钟'),
    ('鐙', '镫'), ('鐝', '镢'), ('鐠', '镨'), ('鐦', '锎'), ('鐧', '锏'), ('鐮', '镰'), ('鐲', '镯'), ('鐳', '镭'),
    ('鐵', '铁'), ('鐸', '铎'), ('鐺', '铛'), ('鑄', '铸'), ('鑊', '镬'), ('鑌', '镔'), ('鑑', '鉴'), ('鑒', '鉴'),
    ('鑕', '锧'), ('鑠', '铄'), ('鑣', '镖'), ('鑥', '镥'), ('鑰', '钥'), ('鑲', '镶'), ('鑼', '锣'), ('鑽', '钻'),
    ('鑾', '銮'), ('鑿', '凿'), ('長', '长'), ('門', '门'), ('閂', '闩'), ('閃', '闪'), ('閆', '闫'), ('閉', '闭'),
    ('開', '开'), ('閏', '闰'), ('閒', '闲'), ('間', '间'), ('閔', '闵'), ('閘', '闸'), ('関', '关'), ('閨', '闺'),
    ('閩', '闽'), ('閭', '闾'), ('閰', '闫'), ('閱', '阅'), ('閶', '阊'), ('閹', '阉'), ('閻', '阎'), ('閼', '阏'),
    ('閾', '阈'), ('閿', '阌'), ('闃', '阒'), ('闊', '阔'), ('闋', '阕'), ('闌', '阑'), ('闐', '阗'), ('闒', '阘'),
    ('闕', '阙'), ('闖', '闯'), ('闘', '斗'), ('關', '关'), ('闞', '阚'), ('闤', '阓'), ('陘', '陉'), ('陝', '陕'),
    ('陣', '阵'), ('陰', '阴'), ('陳', '陈'), ('陸', '陆'), ('陽', '阳'), ('隄', '堤'), ('隊', '队'), ('階', '阶'),
    ('隕', '陨'), ('際', '际'), ('隠', '隐'), ('隣', '邻'), ('隨', '随'), ('險', '险'), ('隱', '隐'), ('隴', '陇'),
    ('隸', '隶'), ('隻', '只'), ('雋', '隽'), ('雑', '杂'), ('雖', '虽'), ('雙', '双'), ('雛', '雏'), ('雜', '杂'),
    ('雞', '鸡'), ('離', '离'), ('難', '难'), ('雲', '云'), ('電', '电'), ('霊', '灵'), ('霧', '雾'), ('霽', '霁'),
    ('靂', '雳'), ('靄', '霭'), ('靈', '灵'), ('靜', '静'), ('鞏', '巩'), ('韋', '韦'), ('韌', '韧'), ('韍', '韨'),
    ('韓', '韩'), ('韙', '韪'), ('韜', '韬'), ('韞', '韫'), ('韻', '韵'), ('響', '响'), ('頁', '页'), ('頂', '顶'),
    ('頃', '顷'), ('項', '项'), ('順', '顺'), ('頇', '顸'), ('須', '须'), ('頊', '顼'), ('頌', '颂'), ('預', '预'),
    ('頑', '顽'), ('頒', '颁'), ('頓', '顿'), ('頗', '颇'), ('領', '领'), ('頡', '颉'), ('頤', '颐'), ('頭', '头'),
    ('頮', '颒'), ('頰', '颊'), ('頲', '颋'), ('頷', '颌'), ('頸', '颈'), ('頹', '颓'), ('頻', '频'), ('頼', '赖'),
    ('顆', '颗'), ('題', '题'), ('額', '额'), ('顎', '颚'), ('顏', '颜'), ('顒', '颙'), ('顓', '颛'), ('顔', '颜'),
    ('顕', '显'), ('願', '愿'), ('顛', '颠'), ('類', '类'), ('顢', '颟'), ('顥', '颢'), ('顧', '顾'), ('顫', '颤'),
    ('顯', '显'), ('顰', '颦'), ('顱', '颅'), ('顴', '颧'), ('風', '风'), ('颱', '台'), ('颺', '扬'), ('颼', '飕'),
    ('飄', '飘'), ('飆', '飙'), ('飛', '飞'), ('飯', '饭'), ('飲', '饮'), ('飼', '饲'), ('飽', '饱'), ('飾', '饰'),
    ('餅', '饼'), ('餉', '饷'), ('養', '养'), ('餌', '饵'), ('餑', '饽'), ('餒', '馁'), ('餓', '饿'), ('餘', '余'),
    ('餛', '馄'), ('餞', '饯'), ('餡', '馅'), ('館', '馆'), ('餷', '馇'), ('餾', '馏'), ('饃', '馍'), ('饅', '馒'),
    ('饈', '馐'), ('饋', '馈'), ('饌', '馔'), ('饑', '饥'), ('饒', '饶'), ('饞', '馋'), ('馬', '马'), ('馭', '驭'),
    ('馮', '冯'), ('馱', '驮'), ('馳', '驰'), ('馴', '驯'), ('駁', '驳'), ('駅', '驿'), ('駆', '驱'), ('駐', '驻'),
    ('駑', '驽'), ('駒', '驹'), ('駔', '驵'), ('駕', '驾'), ('駘', '骀'), ('駙', '驸'), ('駛', '驶'), ('駝', '驼'),
    ('駟', '驷'), ('駢', '骈'), ('駭', '骇'), ('駰', '骃'), ('駱', '骆'), ('駿', '骏'), ('騁', '骋'), ('騂', '骍'),
    ('騅', '骓'), ('騍', '骒'), ('騎', '骑'), ('騏', '骐'), ('騐', '验'), ('騒', '骚'), ('騙', '骗'), ('騤', '骙'),
    ('騰', '腾'), ('騷', '骚'), ('騾', '骡'), ('驀', '蓦'), ('驁', '骜'), ('驂', '骖'), ('驃', '骠'), ('驄', '骢'),
    ('驅', '驱'), ('驊', '骅'), ('驍', '骁'), ('驕', '骄'), ('驗', '验'), ('驚', '惊'), ('驛', '驿'), ('驟', '骤'),
    ('驢', '驴'), ('驥', '骥'), ('驪', '骊'), ('髒', '脏'), ('體', '体'), ('髕', '髌'), ('髖', '髋'), ('髪', '发'),
    ('髮', '发'), ('鬆', '松'), ('鬍', '胡'), ('鬚', '须'), ('鬢', '鬓'), ('鬥', '斗'), ('鬧', '闹'), ('鬱', '郁'),
    ('魘', '魇'), ('魚', '鱼'), ('魯', '鲁'), ('魴', '鲂'), ('魷', '鱿'), ('鮑', '鲍'), ('鮒', '鲋'), ('鮫', '鲛'),
    ('鮮', '鲜'), ('鯁', '鲠'), ('鯉', '鲤'), ('鯗', '鲞'), ('鯛', '鲷'), ('鯢', '鲵'), ('鯤', '鲲'), ('鯧', '鲳'),
    ('鯨', '鲸'), ('鯰', '鲶'), ('鯽', '鲫'), ('鰍', '鳅'), ('鰒', '鳆'), ('鰓', '鳃'), ('鰣', '鲥'), ('鰥', '鳏'),
    ('鰨', '鳎'), ('鰩', '鳐'), ('鰭', '鳍'), ('鰱', '鲢'), ('鰵', '鳘'), ('鰷', '鲦'), ('鰻', '鳗'), ('鰾', '鳔'),
    ('鱈', '鳕'), ('鱉', '鳖'), ('鱒', '鳟'), ('鱔', '鳝'), ('鱖', '鳜'), ('鱗', '鳞'), ('鱘', '鲟'), ('鱠', '鲙'),
    ('鱷', '鳄'), ('鱸', '鲈'), ('鳥', '鸟'), ('鳩', '鸠'), ('鳳', '凤'), ('鳴', '鸣'), ('鳶', '鸢'), ('鴆', '鸩'),
    ('鴉', '鸦'), ('鴨', '鸭'), ('鴰', '鸹'), ('鴻', '鸿'), ('鵑', '鹃'), ('鵒', '鹆'), ('鵜', '鹈'), ('鵝', '鹅'),
    ('鵠', '鹄'), ('鵬', '鹏'), ('鵲', '鹊'), ('鶉', '鹑'), ('鶚', '鹗'), ('鶯', '莺'), ('鶴', '鹤'), ('鷂', '鹞'),
    ('鷗', '鸥'), ('鷙', '鸷'), ('鷲', '鹫'), ('鷹', '鹰'), ('鷺', '鹭'), ('鸇', '鹯'), ('鸕', '鸬'), ('鸚', '鹦'),
    ('鸛', '鹳'), ('鹹', '咸'), ('鹼', '碱'), ('鹽', '盐'), ('麗', '丽'), ('麥', '麦'), ('麩', '麸'), ('麵', '面'),
    ('黃', '黄'), ('黒', '黑'), ('黙', '默'), ('點', '点'), ('黨', '党'), ('黲', '黪'), ('黴', '霉'), ('黶', '黡'),
    ('黷', '渎'), ('黽', '黾'), ('黿', '鼋'), ('鼉', '鼍'), ('齊', '齐'), ('齋', '斋'), ('齎', '赍'), ('齒', '齿'),
    ('齔', '龀'), ('齟', '龃'), ('齡', '龄'), ('齢', '龄'), ('齣', '出'), ('齦', '龈'), ('齪', '龊'), ('齲', '龋'),
    ('齶', '腭'), ('龍', '龙'), ('龐', '庞'), ('龔', '龚'), ('龕', '龛'), ('龜', '龟'),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_invariants_and_minimum_coverage() {
        assert!(TRAD_TO_SIMP.len() >= 1200, "expected >= 1200 T2S pairs");
        for w in TRAD_TO_SIMP.windows(2) {
            assert!(w[0].0 < w[1].0, "TRAD_TO_SIMP must be strictly sorted & unique");
        }
        for w in NON_GB2312_PINYIN.windows(2) {
            assert!(w[0].0 < w[1].0, "NON_GB2312_PINYIN must be strictly sorted & unique");
        }
        for w in GB2312_SYLLABLES.windows(2) {
            assert!(w[0].0 < w[1].0, "GB2312_SYLLABLES must be strictly sorted & unique");
        }
        for w in POLYPHONE_PHRASES.windows(2) {
            assert!(
                w[0].2 >= w[1].2,
                "POLYPHONE_PHRASES must be ordered longest-match first: {:?} before {:?}",
                w[0],
                w[1]
            );
        }
        for &(phrase, _py, len) in POLYPHONE_PHRASES {
            assert_eq!(phrase.chars().count(), len, "char_len mismatch for {phrase}");
            assert!(
                phrase.chars().all(|c| traditional_to_simplified_char(c) == c),
                "POLYPHONE_PHRASES entry {phrase} must use Simplified Chinese chars"
            );
        }
    }

    #[test]
    fn traditional_to_simplified_covers_music_library_chars() {
        let pairs = [
            ('陳', '陈'), ('張', '张'), ('鄭', '郑'), ('鄧', '邓'), ('譚', '谭'),
            ('劉', '刘'), ('黃', '黄'), ('謝', '谢'), ('楊', '杨'), ('吳', '吴'),
            ('羅', '罗'), ('孫', '孙'), ('許', '许'), ('呂', '吕'), ('蕭', '萧'),
            ('蘇', '苏'), ('盧', '卢'), ('葉', '叶'), ('鍾', '钟'), ('莊', '庄'),
            ('韓', '韩'), ('藍', '蓝'), ('紀', '纪'), ('賴', '赖'), ('溫', '温'),
            ('韋', '韦'), ('麥', '麦'), ('龐', '庞'), ('齊', '齐'), ('龍', '龙'),
            ('馬', '马'), ('馮', '冯'), ('愛', '爱'), ('國', '国'), ('聲', '声'),
            ('樂', '乐'), ('聽', '听'), ('說', '说'), ('轉', '转'), ('寫', '写'),
            ('經', '经'), ('點', '点'), ('開', '开'), ('關', '关'), ('門', '门'),
            ('長', '长'), ('華', '华'), ('萬', '万'), ('與', '与'), ('為', '为'),
            ('來', '来'), ('裏', '里'), ('實', '实'), ('學', '学'), ('覺', '觉'),
            ('歡', '欢'), ('慶', '庆'), ('歲', '岁'), ('時', '时'), ('雙', '双'),
            ('無', '无'), ('麗', '丽'), ('風', '风'), ('雲', '云'), ('飛', '飞'),
            ('電', '电'), ('夢', '梦'), ('戀', '恋'), ('淚', '泪'), ('紅', '红'),
            ('藍', '蓝'), ('綠', '绿'), ('舊', '旧'), ('總', '总'), ('專', '专'),
            ('輯', '辑'), ('選', '选'), ('會', '会'), ('況', '况'), ('獨', '独'),
            ('協', '协'), ('響', '响'), ('變', '变'), ('鋼', '钢'), ('啟', '启'),
            ('羣', '群'), ('峯', '峰'),
        ];
        for (trad, simp) in pairs {
            assert_eq!(traditional_to_simplified_char(trad), simp, "failed for {trad}");
        }
        // Already simplified remains unchanged
        assert_eq!(traditional_to_simplified_char('周'), '周');
        assert_eq!(traditional_to_simplified_char('A'), 'A');
    }

    #[test]
    fn music_and_surname_polyphones_resolve_accurately() {
        assert_eq!(compute_pinyin_sort_key("音乐"), "yinyue");
        assert_eq!(compute_pinyin_sort_key("音樂"), "yinyue");
        assert_eq!(compute_pinyin_sort_key("乐队"), "yuedui");
        assert_eq!(compute_pinyin_sort_key("乐团"), "yuetuan");
        assert_eq!(compute_pinyin_sort_key("交响乐"), "jiaoxiangyue");
        assert_eq!(compute_pinyin_sort_key("交響樂"), "jiaoxiangyue");
        assert_eq!(compute_pinyin_sort_key("重庆"), "chongqing");
        assert_eq!(compute_pinyin_sort_key("四重奏"), "sichongzou");
        assert_eq!(compute_pinyin_sort_key("重制版"), "chongzhiban");
        assert_eq!(compute_pinyin_sort_key("重金属"), "zhongjinshu");
        assert_eq!(compute_pinyin_sort_key("朴树"), "pushu");
        assert_eq!(compute_pinyin_sort_key("樸樹"), "pushu");
        assert_eq!(compute_pinyin_sort_key("单依纯"), "shanyichun");
        assert_eq!(compute_pinyin_sort_key("单田芳"), "shantianfang");
        assert_eq!(compute_pinyin_sort_key("区瑞强"), "ouruiqiang");
        assert_eq!(compute_pinyin_sort_key("查理"), "zhali");
        assert_eq!(compute_pinyin_sort_key("查阜西"), "zhafuxi");
        assert_eq!(compute_pinyin_sort_key("仇澜锡"), "qiulanxi");
        assert_eq!(compute_pinyin_sort_key("仇"), "qiu");
        assert_eq!(compute_pinyin_sort_key("仇恨"), "chouhen");
        assert_eq!(compute_pinyin_sort_key("复仇"), "fuchou");
        assert_eq!(compute_pinyin_sort_key("曾沛慈"), "zengpeici");
        assert_eq!(compute_pinyin_sort_key("曾轶可"), "zengyike");
        assert_eq!(compute_pinyin_sort_key("曾"), "zeng");
        assert_eq!(compute_pinyin_sort_key("解小东"), "xiexiaodong");
        assert_eq!(compute_pinyin_sort_key("解"), "xie");
        assert_eq!(compute_pinyin_sort_key("解码"), "jiema");
        assert_eq!(compute_pinyin_sort_key("快乐"), "kuaile");
        assert_eq!(compute_pinyin_sort_key("流行"), "liuxing");
        assert_eq!(compute_pinyin_sort_key("进行曲"), "jinxingqu");
        assert_eq!(compute_pinyin_sort_key("琴行"), "qinhang");
        assert_eq!(compute_pinyin_sort_key("陶喆"), "taozhe");
        assert_eq!(compute_pinyin_sort_key("長恨歌"), "changhenge");
        assert_eq!(compute_alpha_bucket("朴树"), 'P');
        assert_eq!(compute_alpha_bucket("樸樹"), 'P');
        assert_eq!(compute_alpha_bucket("单依纯"), 'S');
        assert_eq!(compute_alpha_bucket("单田芳"), 'S');
        assert_eq!(compute_alpha_bucket("区瑞强"), 'O');
        assert_eq!(compute_alpha_bucket("乐队"), 'Y');
        assert_eq!(compute_alpha_bucket("快乐"), 'K');
        assert_eq!(compute_alpha_bucket("曾沛慈"), 'Z');
        assert_eq!(compute_alpha_bucket("解小东"), 'X');
        assert_eq!(compute_alpha_bucket("查理"), 'Z');
        assert_eq!(compute_alpha_bucket("查阜西"), 'Z');
        assert_eq!(compute_alpha_bucket("仇澜锡"), 'Q');
        assert_eq!(compute_alpha_bucket("仇"), 'Q');
        assert_eq!(compute_alpha_bucket("重庆"), 'C');
        assert_eq!(compute_alpha_bucket("重奏"), 'C');
        assert_eq!(compute_alpha_bucket("重金属"), 'Z');
        assert_eq!(compute_alpha_bucket("流行"), 'L');
        assert_eq!(compute_alpha_bucket("进行曲"), 'J');
        assert_eq!(compute_alpha_bucket("行板"), 'X');
        assert_eq!(compute_alpha_bucket("银行"), 'Y');
    }

    #[test]
    fn level2_and_non_gb2312_music_chars_resolve() {
        assert_eq!(compute_pinyin_sort_key("喆"), "zhe");
        assert_eq!(compute_pinyin_sort_key("蓂"), "ming");
        assert_eq!(compute_pinyin_sort_key("詠"), "yong");
        assert_eq!(compute_pinyin_sort_key("峯"), "feng");
        assert_eq!(compute_pinyin_sort_key("啓"), "qi");
        assert_eq!(compute_pinyin_sort_key("羣"), "qun");
        assert_eq!(compute_pinyin_sort_key("裏"), "li");
        assert_eq!(compute_pinyin_sort_key("珮"), "pei");
        assert_eq!(compute_pinyin_sort_key("陳奕迅"), "chenyixun");
        assert_eq!(compute_pinyin_sort_key("謝霆鋒"), "xietingfeng");
        assert_eq!(compute_pinyin_sort_key("田馥甄"), "tianfuzhen");
        assert_eq!(compute_pinyin_sort_key("陳綺貞"), "chenqizhen");
        assert_eq!(compute_pinyin_sort_key("譚詠麟"), "tanyonglin");
        assert_eq!(compute_pinyin_sort_key("楊千嬅"), "yangqianhua");
        assert_eq!(compute_pinyin_sort_key("林宥嘉"), "linyoujia");
        assert_eq!(compute_pinyin_sort_key("嵐"), "lan");
        assert_eq!(compute_pinyin_sort_key("澤"), "ze");
        assert_eq!(compute_pinyin_sort_key("嶋"), "dao");
        assert_eq!(compute_pinyin_sort_key("濱"), "bin");
        assert_eq!(compute_pinyin_sort_key("櫻"), "ying");
        assert_eq!(compute_pinyin_sort_key("綾"), "ling");
        assert_eq!(compute_pinyin_sort_key("繪"), "hui");
        assert_eq!(compute_pinyin_sort_key("結"), "jie");
    }

    #[test]
    fn japanese_kana_and_mixed_titles_sort_into_alpha_buckets() {
        assert_eq!(compute_pinyin_sort_key("竹内まりや"), "zhuneimariya");
        assert_eq!(compute_alpha_bucket("竹内まりや"), 'Z');
        assert_eq!(compute_pinyin_sort_key("シティポップ"), "shitipoppu");
        assert_eq!(compute_alpha_bucket("シティポップ"), 'S');
        assert_eq!(compute_pinyin_sort_key("ゆずれない願い"), "yuzurenaiyuani");
        assert_eq!(compute_alpha_bucket("ゆずれない願い"), 'Y');
        assert_eq!(compute_pinyin_sort_key("坂本龍一"), "banbenlongyi");
        assert_eq!(compute_alpha_bucket("坂本龍一"), 'B');
        assert_eq!(compute_pinyin_sort_key("ロック"), "rokku");
        assert_eq!(compute_pinyin_sort_key("コーヒー"), "koohii");
    }

    #[test]
    fn latin_punctuation_digits_and_bucket_str() {
        assert_eq!(compute_pinyin_sort_key("《夜曲》"), "yequ");
        assert_eq!(compute_alpha_bucket("《夜曲》"), 'Y');
        assert_eq!(compute_alpha_bucket_str("《夜曲》"), "Y");
        assert_eq!(compute_pinyin_sort_key("  Miles Davis - Kind of Blue!  "), "milesdaviskindofblue");
        assert_eq!(compute_alpha_bucket("  Miles Davis"), 'M');
        assert_eq!(compute_pinyin_sort_key("1984"), "1984");
        assert_eq!(compute_alpha_bucket("1984"), '#');
        assert_eq!(compute_alpha_bucket_str(""), "#");
        assert_eq!(compute_pinyin_sort_key("Édith Piaf"), "edithpiaf");
        assert_eq!(compute_alpha_bucket("Édith Piaf"), 'E');
        assert_eq!(compute_pinyin_sort_key("ＡＢＣ"), "abc");
        assert_eq!(compute_alpha_bucket("ＡＢＣ"), 'A');
    }

    #[test]
    fn sorting_order_for_mandopop_and_cantopop_artists() {
        let mut artists = vec!["周杰伦", "張學友", "陈奕迅", "鄧麗君", "王菲", "單依純", "Bill Evans", "1999"];
        artists.sort_by_key(|a| compute_pinyin_sort_key(a));
        assert_eq!(artists[0], "1999");
        assert_eq!(artists[1], "Bill Evans");
        assert_eq!(artists[2], "陈奕迅");
        assert_eq!(artists[3], "鄧麗君");
        assert_eq!(artists[4], "單依純");
        assert_eq!(artists[5], "王菲");
        assert_eq!(artists[6], "張學友");
        assert_eq!(artists[7], "周杰伦");
    }
}
