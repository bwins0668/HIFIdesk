/**
 * Zero-dependency, high-throughput A-Z / # alphabetical indexing engine.
 * Supports Latin ASCII, accented/fullwidth Latin, and Simplified/Traditional
 * CJK Unified Ideographs mapped to Mandarin Pinyin initials via
 * `Intl.Collator('zh-Hans-CN-u-co-pinyin')`.
 */

export const ALPHA_BUCKETS = [
  'A',
  'B',
  'C',
  'D',
  'E',
  'F',
  'G',
  'H',
  'I',
  'J',
  'K',
  'L',
  'M',
  'N',
  'O',
  'P',
  'Q',
  'R',
  'S',
  'T',
  'U',
  'V',
  'W',
  'X',
  'Y',
  'Z',
  '#',
] as const;

export type AlphaBucket = (typeof ALPHA_BUCKETS)[number];

type PinyinAnchor = readonly [AlphaBucket, string];

/**
 * 23 standard Mandarin Pinyin initial boundary anchors (A-Z excluding I, U, V).
 */
const STANDARD_PINYIN_ANCHORS: readonly PinyinAnchor[] = [
  ['A', '阿'],
  ['B', '芭'],
  ['C', '擦'],
  ['D', '搭'],
  ['E', '蛾'],
  ['F', '发'],
  ['G', '噶'],
  ['H', '哈'],
  ['J', '击'],
  ['K', '喀'],
  ['L', '垃'],
  ['M', '妈'],
  ['N', '拿'],
  ['O', '哦'],
  ['P', '啪'],
  ['Q', '期'],
  ['R', '然'],
  ['S', '撒'],
  ['T', '塌'],
  ['W', '挖'],
  ['X', '昔'],
  ['Y', '压'],
  ['Z', '匝'],
];

const PINYIN_COLLATOR = new Intl.Collator('zh-Hans-CN-u-co-pinyin');
const SORT_COLLATOR = new Intl.Collator('zh-Hans-CN-u-co-pinyin', {
  numeric: true,
});

/**
 * Resolve the active Pinyin boundary anchor table.
 *
 * When the runtime ICU collator supports CLDR index boundary markers
 * (`\uFDD0A`..`\uFDD0Z`), prefer them so characters sorting before the GB2312
 * level-1 anchor within the same syllable (e.g. 八/巴->B, 七->Q, 他/她->T,
 * 西/夕->X, 鹅->E, 丫->Y) land in their exact Pinyin bucket while remaining
 * 100% consistent with STANDARD_PINYIN_ANCHORS. Falls back to
 * STANDARD_PINYIN_ANCHORS on runtimes without CLDR `\uFDD0` index markers.
 */
function resolvePinyinAnchors(): readonly PinyinAnchor[] {
  const cldrAnchors: PinyinAnchor[] = STANDARD_PINYIN_ANCHORS.map(
    ([letter]) => [letter, `\uFDD0${letter}`] as const,
  );

  let supported =
    PINYIN_COLLATOR.compare('八', '\uFDD0B') >= 0 &&
    PINYIN_COLLATOR.compare('阿', '\uFDD0B') < 0;

  for (let i = 0; i < cldrAnchors.length && supported; i += 1) {
    const [, cldrMarker] = cldrAnchors[i];
    const [, standardChar] = STANDARD_PINYIN_ANCHORS[i];
    if (PINYIN_COLLATOR.compare(cldrMarker, standardChar) > 0) {
      supported = false;
      break;
    }
    if (
      i > 0 &&
      PINYIN_COLLATOR.compare(cldrAnchors[i - 1][1], cldrMarker) >= 0
    ) {
      supported = false;
      break;
    }
  }

  return supported ? cldrAnchors : STANDARD_PINYIN_ANCHORS;
}

const PINYIN_ANCHORS: readonly PinyinAnchor[] = resolvePinyinAnchors();

/**
 * Per-character CJK memoization map so 3,000+ albums resolve in < 1ms.
 */
const CJK_BUCKET_CACHE = new Map<string, AlphaBucket>();

const LATIN_CHAR_RE = /\p{Script=Latin}/u;
const UNICODE_SPACE_RE = /\s/;

const SPECIAL_LATIN_BUCKETS: Readonly<Record<string, AlphaBucket>> = {
  Æ: 'A',
  æ: 'A',
  Đ: 'D',
  đ: 'D',
  Ð: 'D',
  ð: 'D',
  Ł: 'L',
  ł: 'L',
  Ø: 'O',
  ø: 'O',
  Œ: 'O',
  œ: 'O',
  ß: 'S',
  ẞ: 'S',
  Þ: 'T',
  þ: 'T',
};

const BUCKET_RANK: Readonly<Record<AlphaBucket, number>> = {
  A: 0,
  B: 1,
  C: 2,
  D: 3,
  E: 4,
  F: 5,
  G: 6,
  H: 7,
  I: 8,
  J: 9,
  K: 10,
  L: 11,
  M: 12,
  N: 13,
  O: 14,
  P: 15,
  Q: 16,
  R: 17,
  S: 18,
  T: 19,
  U: 20,
  V: 21,
  W: 22,
  X: 23,
  Y: 24,
  Z: 25,
  '#': 26,
};

function isLeadingTrimChar(code: number, raw: string, index: number): boolean {
  // Fast ASCII path: whitespace + [ ( " ' _ -
  if (code < 0x80) {
    return (
      code === 0x20 || // space
      code === 0x09 || // \t
      code === 0x0a || // \n
      code === 0x0d || // \r
      code === 0x0b || // \v
      code === 0x0c || // \f
      code === 0x5b || // [
      code === 0x28 || // (
      code === 0x22 || // "
      code === 0x27 || // '
      code === 0x5f || // _
      code === 0x2d    // -
    );
  }

  // Leading CJK/typographic brackets, quotes, and common Unicode spaces
  if (
    code === 0x3010 || // 【
    code === 0x300c || // 「
    code === 0x300e || // 『
    code === 0x300a || // 《
    code === 0xff08 || // （
    code === 0xff3b || // ［
    code === 0x201c || // “
    code === 0x2018 || // ‘
    code === 0x3000 || // ideographic space
    code === 0x00a0 || // NBSP
    code === 0xfeff    // BOM
  ) {
    return true;
  }

  if (code >= 0x2000 && code <= 0x205f) {
    return UNICODE_SPACE_RE.test(raw[index]);
  }

  return false;
}

function findMeaningfulStart(raw: string): number {
  let index = 0;
  const len = raw.length;
  while (index < len && isLeadingTrimChar(raw.charCodeAt(index), raw, index)) {
    index += 1;
  }
  return index;
}

function resolveAsciiLatinBucket(code: number): AlphaBucket | null {
  if (code >= 0x41 && code <= 0x5a) {
    return ALPHA_BUCKETS[code - 0x41];
  }
  if (code >= 0x61 && code <= 0x7a) {
    return ALPHA_BUCKETS[code - 0x61];
  }
  return null;
}

function resolveCjkBucket(ch: string): AlphaBucket {
  const cached = CJK_BUCKET_CACHE.get(ch);
  if (cached !== undefined) {
    return cached;
  }

  let low = 0;
  let high = PINYIN_ANCHORS.length - 1;
  let matchedIndex = 0;

  if (PINYIN_COLLATOR.compare(ch, PINYIN_ANCHORS[0][1]) >= 0) {
    while (low <= high) {
      const mid = (low + high) >> 1;
      if (PINYIN_COLLATOR.compare(ch, PINYIN_ANCHORS[mid][1]) >= 0) {
        matchedIndex = mid;
        low = mid + 1;
      } else {
        high = mid - 1;
      }
    }
  }

  const bucket = PINYIN_ANCHORS[matchedIndex][0];
  CJK_BUCKET_CACHE.set(ch, bucket);
  return bucket;
}

/**
 * Resolve a raw title/artist string to its A-Z or '#' index bucket.
 */
export function getInitialBucket(raw: string | null | undefined): AlphaBucket {
  if (!raw) {
    return '#';
  }

  const start = findMeaningfulStart(raw);
  if (start >= raw.length) {
    return '#';
  }

  const code = raw.charCodeAt(start);

  // Hot path: ASCII Latin A-Z / a-z and ASCII symbols/digits
  if (code < 0x80) {
    return resolveAsciiLatinBucket(code) ?? '#';
  }

  // Hot path: CJK Unified Ideographs (\u4E00-\u9FFF)
  if (code >= 0x4e00 && code <= 0x9fff) {
    return resolveCjkBucket(raw[start]);
  }

  // Handle astral code points cleanly without splitting surrogate pairs
  const codePoint = raw.codePointAt(start);
  if (codePoint === undefined) {
    return '#';
  }
  const ch = codePoint > 0xffff ? String.fromCodePoint(codePoint) : raw[start];

  // CJK Compatibility Ideographs (\uF900-\uFAFF) decompose via NFKD to \u4E00-\u9FFF
  if (code >= 0xf900 && code <= 0xfaff) {
    const decomposedCjk = ch.normalize('NFKD');
    const cjkCode = decomposedCjk.charCodeAt(0);
    if (cjkCode >= 0x4e00 && cjkCode <= 0x9fff) {
      return resolveCjkBucket(decomposedCjk[0]);
    }
    return '#';
  }

  // Accented and fullwidth Latin letters (e.g. É -> E, ü -> U, Ａ -> A)
  if (LATIN_CHAR_RE.test(ch)) {
    const decomposed = ch.normalize('NFKD');
    const baseBucket = resolveAsciiLatinBucket(decomposed.charCodeAt(0));
    if (baseBucket !== null) {
      return baseBucket;
    }
    const special = SPECIAL_LATIN_BUCKETS[ch];
    if (special !== undefined) {
      return special;
    }
  }

  return '#';
}

/**
 * Single-pass index builder recording the first item index for each populated
 * AlphaBucket.
 */
export function buildAlphaJumpMap<T>(
  items: readonly T[],
  getKey: (item: T) => string,
): Map<AlphaBucket, number> {
  const jumpMap = new Map<AlphaBucket, number>();
  for (let i = 0; i < items.length; i += 1) {
    const bucket = getInitialBucket(getKey(items[i]));
    if (!jumpMap.has(bucket)) {
      jumpMap.set(bucket, i);
    }
  }
  return jumpMap;
}

/**
 * Comparator ordering items by AlphaBucket (A..Z, then '#'), then cleanly via
 * `Intl.Collator('zh-Hans-CN-u-co-pinyin')`.
 */
export function compareByAlphaKey(a: string, b: string): number {
  if (a === b) {
    return 0;
  }

  const bucketA = getInitialBucket(a);
  const bucketB = getInitialBucket(b);
  const rankDiff = BUCKET_RANK[bucketA] - BUCKET_RANK[bucketB];
  if (rankDiff !== 0) {
    return rankDiff;
  }

  const startA = findMeaningfulStart(a);
  const startB = findMeaningfulStart(b);
  const keyA = startA > 0 ? a.slice(startA) : a;
  const keyB = startB > 0 ? b.slice(startB) : b;

  const primary = SORT_COLLATOR.compare(keyA, keyB);
  if (primary !== 0) {
    return primary;
  }

  return SORT_COLLATOR.compare(a, b);
}
