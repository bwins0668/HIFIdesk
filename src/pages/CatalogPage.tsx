import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Award,
  Check,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Disc3,
  Download,
  Filter,
  Loader2,
  Lock,
  RefreshCw,
  Search,
  User,
  X,
} from 'lucide-react';
import type {
  AlbumCard as AlbumCardDto,
  CatalogSection,
  DownloadTask,
  LocalAlbum,
  TaskStage,
} from '../types/ipc';
import { formatRelativeTime, resolveCoverSrc } from '../api/tauri';
import { AlbumCard, AlbumCardSkeleton } from '../components/AlbumCard';
import { type ActiveLabelContext, useAppStore } from '../store/useAppStore';

const SECTION_TITLE: Record<CatalogSection, string> = {
  Home: '首页推荐',
  Hires: 'Hi-Res 专辑库',
  Class: 'DSD & WAV',
  Chanpai: '发烧厂牌',
  Latest: '更新日志',
  FreeAudition: '首页推荐',
  Search: '搜索结果',
};

const IN_PROGRESS_TASK_STAGES = new Set<TaskStage>([
  'Queued',
  'Parsing',
  'Transferring',
  'FetchingLink',
  'Downloading',
  'Verifying',
  'Extracting',
  'Importing',
  'Cleaning',
]);

interface CatalogHistoryEntry {
  section: CatalogSection;
  searchQuery: string;
  filterParamName: string | null;
  filterParamValue: string | null;
  label: ActiveLabelContext | null;
  scrollTop: number;
}

interface LocalOwnedSpecEntry {
  album: LocalAlbum;
  score: number;
  badge: string;
  artistCompact: string;
  artistTokens: readonly string[];
}

interface CachedCatalogCardSpec {
  title: string;
  artist: string;
  formatBadge: string;
  isHires: boolean;
  normTitle: string;
  rawTitleLower: string;
  normArtistTitle: string;
  artistCompact: string;
  artistTokens: readonly string[];
  onlineScore: number;
}

interface AlbumOwnershipInfo {
  localMatch: LocalOwnedSpecEntry | null;
  isOwned: boolean;
  isUpgradable: boolean;
}

const STALE_CATALOG_TTL_SECS = 15 * 60;
const AUTO_REFRESH_COOLDOWN_MS = 60_000;

function normalizeEpochSeconds(ts?: number | null): number | null {
  if (typeof ts !== 'number' || !Number.isFinite(ts) || ts <= 0) return null;
  return ts >= 1_000_000_000_000 ? ts / 1000 : ts;
}

function formatFullLocalDateTime(ts?: number | null): string | null {
  const secs = normalizeEpochSeconds(ts);
  if (secs === null) return null;
  const d = new Date(secs * 1000);
  if (Number.isNaN(d.getTime())) return null;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function formatSyncTimestampTooltip(ts?: number | null): string {
  const formatted = formatFullLocalDateTime(ts);
  if (!formatted) {
    return '尚未与云端目录同步 · 点击右侧刷新可立即更新';
  }
  return `上次与云端目录同步时间：${formatted} · 点击右侧刷新可立即更新`;
}

function normalizeFolderKey(raw?: string | null): string {
  if (!raw) return '';
  return raw.trim().replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
}

function isEditableEventTarget(target: EventTarget | null): boolean {
  if (target instanceof HTMLElement) {
    const tag = target.tagName;
    if (
      tag === 'INPUT' ||
      tag === 'TEXTAREA' ||
      tag === 'SELECT' ||
      target.isContentEditable
    ) {
      return true;
    }
  }
  if (
    typeof document !== 'undefined' &&
    document.activeElement instanceof HTMLElement
  ) {
    const active = document.activeElement;
    const tag = active.tagName;
    if (
      tag === 'INPUT' ||
      tag === 'TEXTAREA' ||
      tag === 'SELECT' ||
      active.isContentEditable
    ) {
      return true;
    }
  }
  return false;
}

function isCatalogActiveWithoutModals(): boolean {
  const s = useAppStore.getState();
  return (
    s.activeWorkspace === 'catalog' &&
    !s.detailOpen &&
    !s.loginModalOpen &&
    !s.baiduWizardModalOpen &&
    !s.passwordPromptTask &&
    !s.queueDrawerOpen &&
    !s.nowPlayingOpen &&
    !s.commandPaletteOpen &&
    !s.purityModalOpen &&
    !s.editionDiffModalOpen &&
    !s.repackageModalOpen &&
    !s.tagFilenameModalOpen &&
    !s.cueSplitModalOpen &&
    !s.opticalRipModalOpen &&
    !s.batchPurityModalOpen &&
    !s.duplicateEditionsModalOpen &&
    !s.coverRematchModalOpen &&
    !(
      typeof document !== 'undefined' &&
      document.querySelector(
        '[data-top-modal="true"], [role="dialog"][aria-modal="true"]',
      )
    )
  );
}

const MAX_HISTORY_ENTRIES = 50;
let persistedHistoryStack: CatalogHistoryEntry[] = [];
let persistedHistoryIdx = -1;
let persistedCatalogScrollTop = 0;
let persistedFiltersCollapsed = false;

function buildHistoryEntryKey(entry: {
  section: CatalogSection;
  searchQuery: string;
  filterParamName: string | null;
  filterParamValue: string | null;
  labelId: string | null;
}): string {
  return [
    entry.section,
    entry.section === 'Search' ? entry.searchQuery.trim() : '',
    entry.filterParamName ?? '',
    entry.filterParamValue ?? '',
    entry.section === 'Chanpai' ? (entry.labelId ?? '') : '',
  ].join('\u0001');
}

function splitFilterOptionLabel(raw: string): { name: string; count: string | null } {
  const trimmed = raw.trim();
  const match = trimmed.match(/^(.+?)\s*[（(]\s*(\d[\d,]*)\s*[)）]$/);
  if (!match) return { name: trimmed, count: null };
  const name = match[1].trim();
  const numeric = Number(match[2].replace(/,/g, ''));
  const formatted = Number.isFinite(numeric) ? numeric.toLocaleString('en-US') : match[2];
  return { name, count: formatted };
}

const FORMAT_EDITION_BRACKET_RE =
  /\s*[([【（]\s*[^)\]】）]*(?:dsd\s*\d*|sacd|shm|xrcd|k2hd|mqa|flac|wav|aiff|alac|ape|iso|dsf|dff|hi-?res|hires|lossless|remaster(?:ed)?|master(?:ed)?|母带|无损|首版|日版|港版|台版|美版|欧版|典藏版|纪念版|限定版|豪华版|重制版|复刻版|珍藏版|bit|khz|mhz|24\s*[-/_]\s*(?:44|48|88|96|176|192|352|384)|16\s*[-/_]\s*(?:44|48)|cd\s*\d*)[^)\]】）]*[)\]】）]/gi;

const TRAILING_FORMAT_RE =
  /\s+(?:dsd\s*(?:64|128|256|512)|sacd(?:\s*iso)?|hi-?res|hires|flac|wav|aiff|alac|ape|24\s*bit(?:\/[0-9.]+k?hz)?|16\s*bit(?:\/[0-9.]+k?hz)?)$/i;

function normalizeTitleKey(raw: string): string {
  const base = (raw || '').normalize('NFKC').toLowerCase().trim();
  if (!base) return '';
  const stripped = base
    .replace(FORMAT_EDITION_BRACKET_RE, ' ')
    .replace(TRAILING_FORMAT_RE, ' ')
    .replace(/[^\p{L}\p{N}]+/gu, '')
    .trim();
  if (!stripped) {
    return base.replace(/[^\p{L}\p{N}]+/gu, '').trim();
  }
  return stripped;
}

const UNKNOWN_ARTIST_LABELS = new Set<string>([
  '',
  '未知艺人',
  '未知',
  'unknown',
  'unknown artist',
  'various',
  'various artists',
  'va',
  'v.a.',
  '群星',
  '合辑',
  '合集',
]);

const ARTIST_SPLIT_RE =
  /(?:[/&,、;；+×·•|\-–—()[\]（）【】\s]+|\b(?:feat\.?|ft\.?|featuring|with|and|vs\.?)\b)+/gi;

const ARTIST_SCRIPT_RUN_RE =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]+|[^\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]+/gu;

function parseArtistIdentity(raw?: string | null): {
  compact: string;
  tokens: readonly string[];
} {
  const base = (raw || '').normalize('NFKC').toLowerCase().trim();
  if (!base || UNKNOWN_ARTIST_LABELS.has(base)) {
    return { compact: '', tokens: [] };
  }
  const compact = base.replace(/[^\p{L}\p{N}]+/gu, '');
  if (!compact || UNKNOWN_ARTIST_LABELS.has(compact)) {
    return { compact: '', tokens: [] };
  }
  const rawParts = base.split(ARTIST_SPLIT_RE);
  const tokenSet = new Set<string>();
  for (const part of rawParts) {
    const cleaned = part.replace(/[^\p{L}\p{N}]+/gu, '');
    if (!cleaned || UNKNOWN_ARTIST_LABELS.has(cleaned)) continue;
    const subRuns = cleaned.match(ARTIST_SCRIPT_RUN_RE);
    if (subRuns && subRuns.length > 1) {
      for (const run of subRuns) {
        if (run.length >= 2 || /[^\x00-\x7f]/.test(run)) {
          tokenSet.add(run);
        }
      }
    } else if (cleaned.length >= 2 || /[^\x00-\x7f]/.test(cleaned)) {
      tokenSet.add(cleaned);
    }
  }
  const tokens = Array.from(tokenSet);
  return {
    compact,
    tokens: tokens.length > 0 ? tokens : [compact],
  };
}

function areArtistsCompatible(
  aCompact: string,
  aTokens: readonly string[],
  bCompact: string,
  bTokens: readonly string[],
): boolean {
  if (!aCompact || !bCompact || aTokens.length === 0 || bTokens.length === 0) {
    return true;
  }
  if (aCompact === bCompact) return true;
  if (
    (aCompact.length >= 2 && bCompact.includes(aCompact)) ||
    (bCompact.length >= 2 && aCompact.includes(bCompact))
  ) {
    return true;
  }
  for (const ta of aTokens) {
    for (const tb of bTokens) {
      if (ta === tb) return true;
      if (
        ta.length >= 2 &&
        tb.length >= 2 &&
        (ta.includes(tb) || tb.includes(ta))
      ) {
        return true;
      }
    }
  }
  return false;
}

function scorePcmSpec(bitDepth: number, sampleRateHz: number): number {
  if (bitDepth >= 24) {
    if (sampleRateHz >= 350_000) return 760;
    if (sampleRateHz >= 170_000) return 720;
    if (sampleRateHz >= 92_000) return 680;
    if (sampleRateHz >= 80_000) return 660;
    if (sampleRateHz >= 47_000) return 620;
    return 600;
  }
  if (bitDepth >= 16) {
    if (sampleRateHz >= 47_000) return 420;
    return 400;
  }
  return 0;
}

function computeAudioSpecScore(
  badge?: string | null,
  sampleRate?: number | null,
  bitDepth?: number | null,
  isHires?: boolean,
): number {
  let numericScore = 0;
  const sr = Number(sampleRate || 0);
  const bd = Number(bitDepth || 0);
  if (sr >= 22_000_000) {
    numericScore = 950;
  } else if (sr >= 11_000_000) {
    numericScore = 900;
  } else if (sr >= 5_500_000) {
    numericScore = 850;
  } else if (sr >= 2_500_000 || bd === 1) {
    numericScore = 800;
  } else if (bd >= 16) {
    numericScore = scorePcmSpec(bd, sr);
  } else if (sr >= 80_000) {
    numericScore = scorePcmSpec(24, sr);
  } else if (sr >= 44_000) {
    numericScore = scorePcmSpec(16, sr);
  }

  let badgeScore = 0;
  const text = (badge || '').trim().toLowerCase();
  if (text) {
    if (/dsd\s*512|22\.5\s*m(?:hz)?/.test(text)) {
      badgeScore = 950;
    } else if (/dsd\s*256|11\.2\s*m(?:hz)?/.test(text)) {
      badgeScore = 900;
    } else if (/dsd\s*128|5\.6\s*m(?:hz)?/.test(text)) {
      badgeScore = 850;
    } else if (/dsd\s*64|2\.8\s*m(?:hz)?|\b(?:dsd|sacd|dsf|dff)\b/.test(text)) {
      badgeScore = 800;
    } else if (/\bdxd\b/.test(text)) {
      badgeScore = 760;
    } else {
      const pairMatch = text.match(
        /(16|24|32)\s*(?:bit)?\s*[/\-_\s]\s*(384|352\.8|352|192|176\.4|176|96|88\.2|88|48|44\.1|44)(?:\s*k(?:hz)?)?/,
      );
      if (pairMatch) {
        const parsedBits = Number(pairMatch[1]);
        const parsedHz = Math.round(parseFloat(pairMatch[2]) * 1000);
        badgeScore = scorePcmSpec(parsedBits, parsedHz);
      } else {
        const khzMatch = text.match(/\b(384|352\.8|352|192|176\.4|176|96|88\.2|88)\s*k(?:hz)?\b/);
        if (khzMatch) {
          const parsedHz = Math.round(parseFloat(khzMatch[1]) * 1000);
          badgeScore = scorePcmSpec(24, parsedHz);
        } else if (/\b(?:24\s*bit|32\s*bit|hi-?res|hires|mqa)\b/.test(text)) {
          badgeScore = 620;
        } else if (/\b(?:16\s*bit|flac|wav|aiff|alac|ape|cd)\b/.test(text)) {
          badgeScore = isHires ? 600 : 400;
        } else if (/\b(?:mp3|aac|ogg|m4a|wma|opus)\b/.test(text)) {
          badgeScore = 200;
        }
      }
    }
  } else if (isHires) {
    badgeScore = 600;
  }

  return Math.max(numericScore, badgeScore);
}

function formatLocalAlbumBadge(la: LocalAlbum): string {
  if (la.formatBadge && la.formatBadge.trim()) {
    return la.formatBadge.trim();
  }
  if (la.sampleRate >= 2_500_000 || la.bitDepth === 1) {
    if (la.sampleRate >= 22_000_000) return 'DSD512';
    if (la.sampleRate >= 11_000_000) return 'DSD256';
    if (la.sampleRate >= 5_500_000) return 'DSD128';
    return 'DSD64';
  }
  if (la.bitDepth > 0 && la.sampleRate > 0) {
    const khz =
      la.sampleRate % 1000 === 0
        ? `${la.sampleRate / 1000}kHz`
        : `${(la.sampleRate / 1000).toFixed(1)}kHz`;
    return `${la.bitDepth}bit/${khz}`;
  }
  return '本地曲库';
}

export const CatalogPage: React.FC = () => {
  const activeSection = useAppStore((s) => s.activeSection);
  const searchQuery = useAppStore((s) => s.searchQuery);
  const activeFilterParamName = useAppStore((s) => s.activeFilterParamName);
  const activeFilterParamValue = useAppStore((s) => s.activeFilterParamValue);
  const activeLabel = useAppStore((s) => s.activeLabel);
  const searchFocusToken = useAppStore((s) => s.searchFocusToken);

  const catalogPage = useAppStore((s) => s.catalogPage);
  const catalogLoading = useAppStore((s) => s.catalogLoading);
  const catalogLoadingMore = useAppStore((s) => s.catalogLoadingMore);
  const catalogError = useAppStore((s) => s.catalogError);
  const catalogNeedsLogin = useAppStore((s) => s.catalogNeedsLogin);
  const siteLoggedIn = useAppStore((s) => s.siteAuth.loggedIn);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const taskBadgeSig = useAppStore((s) => {
    if (s.tasks.length === 0) return '';
    const parts: string[] = [];
    for (const t of s.tasks) {
      if (!t.albumId) continue;
      const pct = Math.min(100, Math.max(0, Math.round(t.progress || 0)));
      const partialCount =
        t.selectedFsIds?.length || t.selectedTrackNames?.length || 0;
      parts.push(`${t.albumId}\u0001${t.stage}\u0001${pct}\u0001${partialCount}`);
    }
    return parts.join('\u0002');
  });
  const catalogBatchProgress = useAppStore((s) => s.catalogBatchProgress);
  const autoSyncDownloadsToDap = useAppStore((s) => Boolean(s.settings.autoSyncDownloadsToDap));

  const completedTaskDirKey = useAppStore((s) => {
    const pairs: string[] = [];
    for (const t of s.tasks) {
      if (t.stage === 'Completed' && t.albumId && t.outputDir) {
        const normDir = normalizeFolderKey(t.outputDir);
        if (normDir) {
          pairs.push(`${t.albumId}\u0001${normDir}`);
        }
      }
    }
    return pairs.join('\u0002');
  });

  const fetchCatalog = useAppStore((s) => s.fetchCatalog);
  const searchCatalog = useAppStore((s) => s.searchCatalog);
  const applyCatalogFilter = useAppStore((s) => s.applyCatalogFilter);
  const openLabelCatalog = useAppStore((s) => s.openLabelCatalog);
  const navigateCatalogSection = useAppStore((s) => s.navigateCatalogSection);
  const loadNextCatalogPage = useAppStore((s) => s.loadNextCatalogPage);
  const openAlbumDetail = useAppStore((s) => s.openAlbumDetail);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const enqueueCatalogBatch = useAppStore((s) => s.enqueueCatalogBatch);

  const [inputValue, setInputValue] = useState(searchQuery);
  const [showBackTop, setShowBackTop] = useState(() => persistedCatalogScrollTop > 520);
  const [filtersCollapsed, setFiltersCollapsed] = useState(() => persistedFiltersCollapsed);
  const [batchMode, setBatchMode] = useState(false);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set());
  const [batchSyncToDap, setBatchSyncToDap] = useState<boolean>(autoSyncDownloadsToDap);
  const [canGoBack, setCanGoBack] = useState(() => persistedHistoryIdx > 0);
  const [canGoForward, setCanGoForward] = useState(
    () =>
      persistedHistoryIdx >= 0 &&
      persistedHistoryIdx < persistedHistoryStack.length - 1,
  );

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const loadMoreSentinelRef = useRef<HTMLDivElement | null>(null);
  const historyStackRef = useRef<CatalogHistoryEntry[]>(persistedHistoryStack);
  const historyIdxRef = useRef<number>(persistedHistoryIdx);
  const suppressPushRef = useRef<boolean>(false);
  const pendingScrollRestoreRef = useRef<number | null>(null);
  const liveScrollTopRef = useRef<number>(persistedCatalogScrollTop);
  const mountedRef = useRef<boolean>(false);
  const prevBatchRunningRef = useRef<boolean>(false);
  const lastToggledIndexRef = useRef<number | null>(null);
  const lastAutoRefreshAtRef = useRef<number>(0);
  const catalogCardSpecCacheRef = useRef<Map<string, CachedCatalogCardSpec>>(
    new Map(),
  );
  const batchModeRef = useRef<boolean>(batchMode);
  batchModeRef.current = batchMode;

  const syncHistoryFlags = useCallback(() => {
    persistedHistoryStack = historyStackRef.current;
    persistedHistoryIdx = historyIdxRef.current;
    setCanGoBack(historyIdxRef.current > 0);
    setCanGoForward(
      historyIdxRef.current >= 0 &&
        historyIdxRef.current < historyStackRef.current.length - 1,
    );
  }, []);

  const taskByAlbumId = useMemo<Map<string, DownloadTask>>(() => {
    void taskBadgeSig;
    const currentTasks = useAppStore.getState().tasks;
    const map = new Map<string, DownloadTask>();
    for (const task of currentTasks) {
      if (!task.albumId) continue;
      const existing = map.get(task.albumId);
      if (!existing) {
        map.set(task.albumId, task);
      } else if (
        !IN_PROGRESS_TASK_STAGES.has(existing.stage) &&
        IN_PROGRESS_TASK_STAGES.has(task.stage)
      ) {
        map.set(task.albumId, task);
      }
    }
    return map;
  }, [taskBadgeSig]);

  const localAlbumLookup = useMemo(() => {
    const byTitleKey = new Map<string, LocalOwnedSpecEntry[]>();
    const byArtistTitleKey = new Map<string, LocalOwnedSpecEntry>();
    const byFolderLower = new Map<string, LocalOwnedSpecEntry>();
    const registerTitle = (key: string, entry: LocalOwnedSpecEntry) => {
      if (!key) return;
      const bucket = byTitleKey.get(key);
      if (!bucket) {
        byTitleKey.set(key, [entry]);
        return;
      }
      const existingIdx = bucket.findIndex(
        (item) => item.artistCompact === entry.artistCompact,
      );
      if (existingIdx >= 0) {
        if (entry.score > bucket[existingIdx].score) {
          bucket[existingIdx] = entry;
        }
      } else {
        bucket.push(entry);
      }
    };
    const registerArtistTitle = (key: string, entry: LocalOwnedSpecEntry) => {
      if (!key) return;
      const prev = byArtistTitleKey.get(key);
      if (!prev || entry.score > prev.score) {
        byArtistTitleKey.set(key, entry);
      }
    };
    for (const la of localAlbums) {
      const score = computeAudioSpecScore(la.formatBadge, la.sampleRate, la.bitDepth, false);
      const artistId = parseArtistIdentity(la.artist);
      const entry: LocalOwnedSpecEntry = {
        album: la,
        score,
        badge: formatLocalAlbumBadge(la),
        artistCompact: artistId.compact,
        artistTokens: artistId.tokens,
      };
      registerTitle(normalizeTitleKey(la.title), entry);
      const rawTitleLower = la.title.trim().toLowerCase();
      if (rawTitleLower) {
        registerTitle(rawTitleLower, entry);
      }
      if (artistId.compact) {
        registerArtistTitle(normalizeTitleKey(`${la.artist} ${la.title}`), entry);
      }
      const folderKey = normalizeFolderKey(la.folderPath);
      if (folderKey) {
        const prevFolder = byFolderLower.get(folderKey);
        if (!prevFolder || entry.score > prevFolder.score) {
          byFolderLower.set(folderKey, entry);
        }
      }
    }
    return { byTitleKey, byArtistTitleKey, byFolderLower };
  }, [localAlbums]);

  const completedTaskDirByAlbumId = useMemo(() => {
    const map = new Map<string, LocalOwnedSpecEntry>();
    if (!completedTaskDirKey || localAlbumLookup.byFolderLower.size === 0) {
      return map;
    }
    for (const pair of completedTaskDirKey.split('\u0002')) {
      const sepIdx = pair.indexOf('\u0001');
      if (sepIdx <= 0) continue;
      const albumId = pair.slice(0, sepIdx);
      const dirKey = pair.slice(sepIdx + 1);
      const matchedSpec = localAlbumLookup.byFolderLower.get(dirKey);
      if (matchedSpec) {
        const prev = map.get(albumId);
        if (!prev || matchedSpec.score > prev.score) {
          map.set(albumId, matchedSpec);
        }
      }
    }
    return map;
  }, [completedTaskDirKey, localAlbumLookup.byFolderLower]);

  const getCatalogCardSpec = useCallback(
    (album: AlbumCardDto): CachedCatalogCardSpec => {
      const cache = catalogCardSpecCacheRef.current;
      const cached = cache.get(album.id);
      if (
        cached &&
        cached.title === album.title &&
        cached.artist === album.artist &&
        cached.formatBadge === album.formatBadge &&
        cached.isHires === album.isHires
      ) {
        return cached;
      }

      const normTitle = normalizeTitleKey(album.title);
      const rawTitleLower = album.title.trim().toLowerCase();
      const artistId = parseArtistIdentity(album.artist);
      const normArtistTitle =
        artistId.compact && normTitle
          ? normalizeTitleKey(`${album.artist} ${album.title}`)
          : '';
      const onlineScore = computeAudioSpecScore(
        album.formatBadge,
        null,
        null,
        album.isHires,
      );

      const spec: CachedCatalogCardSpec = {
        title: album.title,
        artist: album.artist,
        formatBadge: album.formatBadge,
        isHires: album.isHires,
        normTitle,
        rawTitleLower,
        normArtistTitle,
        artistCompact: artistId.compact,
        artistTokens: artistId.tokens,
        onlineScore,
      };

      if (cache.size > 5000) {
        let removeCount = cache.size - 2500;
        for (const key of cache.keys()) {
          cache.delete(key);
          removeCount -= 1;
          if (removeCount <= 0) break;
        }
      }
      cache.set(album.id, spec);
      return spec;
    },
    [],
  );

  const resolveAlbumOwnership = useCallback(
    (album: AlbumCardDto): AlbumOwnershipInfo => {
      const { byTitleKey, byArtistTitleKey, byFolderLower } = localAlbumLookup;
      if (
        byTitleKey.size === 0 &&
        byArtistTitleKey.size === 0 &&
        byFolderLower.size === 0
      ) {
        return { localMatch: null, isOwned: false, isUpgradable: false };
      }

      const spec = getCatalogCardSpec(album);
      let localMatch: LocalOwnedSpecEntry | null =
        completedTaskDirByAlbumId.get(album.id) ?? null;

      const considerCandidate = (candidate: LocalOwnedSpecEntry | undefined) => {
        if (!candidate) return;
        if (
          !areArtistsCompatible(
            spec.artistCompact,
            spec.artistTokens,
            candidate.artistCompact,
            candidate.artistTokens,
          )
        ) {
          return;
        }
        if (!localMatch || candidate.score > localMatch.score) {
          localMatch = candidate;
        }
      };

      if (spec.normArtistTitle) {
        considerCandidate(byArtistTitleKey.get(spec.normArtistTitle));
      }
      if (spec.normTitle) {
        const candidates = byTitleKey.get(spec.normTitle);
        if (candidates) {
          for (const candidate of candidates) {
            considerCandidate(candidate);
          }
        }
        considerCandidate(byArtistTitleKey.get(spec.normTitle));
      }
      if (spec.rawTitleLower) {
        const candidates = byTitleKey.get(spec.rawTitleLower);
        if (candidates) {
          for (const candidate of candidates) {
            considerCandidate(candidate);
          }
        }
      }

      if (!localMatch) {
        return { localMatch: null, isOwned: false, isUpgradable: false };
      }

      const isUpgradable = Boolean(
        localMatch.score > 0 && spec.onlineScore > localMatch.score + 40,
      );
      return {
        localMatch,
        isOwned: true,
        isUpgradable,
      };
    },
    [localAlbumLookup, completedTaskDirByAlbumId, getCatalogCardSpec],
  );

  useEffect(() => {
    setBatchSyncToDap(autoSyncDownloadsToDap);
  }, [autoSyncDownloadsToDap]);

  useEffect(() => {
    setInputValue(searchQuery);
  }, [searchQuery]);

  useEffect(() => {
    if (searchFocusToken > 0) {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    }
  }, [searchFocusToken]);

  useEffect(() => {
    persistedFiltersCollapsed = filtersCollapsed;
  }, [filtersCollapsed]);

  useEffect(() => {
    const scrollEl = document.getElementById('hiresdesk-main-scroll');
    if (!scrollEl) return;
    const onScroll = () => {
      const st = useAppStore.getState();
      if (st.activeWorkspace !== 'catalog') return;
      const currentTop = scrollEl.scrollTop;
      setShowBackTop(currentTop > 520);
      if (
        !st.catalogLoading &&
        pendingScrollRestoreRef.current === null
      ) {
        liveScrollTopRef.current = currentTop;
        persistedCatalogScrollTop = currentTop;
        const curEntry = historyStackRef.current[historyIdxRef.current];
        if (curEntry) {
          curEntry.scrollTop = currentTop;
        }
      }
      const remaining = scrollEl.scrollHeight - currentTop - scrollEl.clientHeight;
      if (remaining < 560) {
        if (
          !st.catalogLoading &&
          !st.catalogLoadingMore &&
          !st.catalogNeedsLogin &&
          st.catalogPage?.nextCursorUrl
        ) {
          void st.loadNextCatalogPage();
        }
      }
    };
    scrollEl.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      scrollEl.removeEventListener('scroll', onScroll);
      if (pendingScrollRestoreRef.current === null) {
        const savedTop = Math.max(0, liveScrollTopRef.current);
        persistedCatalogScrollTop = savedTop;
        const curEntry = historyStackRef.current[historyIdxRef.current];
        if (curEntry) {
          curEntry.scrollTop = savedTop;
        }
      }
    };
  }, []);

  useEffect(() => {
    const sentinel = loadMoreSentinelRef.current;
    if (!sentinel || !catalogPage?.nextCursorUrl || catalogLoading || catalogNeedsLogin) return;
    const scrollRoot = document.getElementById('hiresdesk-main-scroll');
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0]?.isIntersecting && !useAppStore.getState().catalogLoadingMore) {
          void useAppStore.getState().loadNextCatalogPage();
        }
      },
      {
        root: scrollRoot,
        rootMargin: '560px',
      },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [
    catalogPage?.nextCursorUrl,
    catalogPage?.items.length,
    catalogPage?.latestGroups.length,
    catalogLoading,
    catalogNeedsLogin,
  ]);

  // Wake-from-sleep / stale cache (>15 min) silent auto-refresh with 60s cooldown
  useEffect(() => {
    const maybeAutoRefreshStaleCatalog = () => {
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
        return;
      }
      if (batchModeRef.current) return;
      const st = useAppStore.getState();
      if (
        st.activeWorkspace !== 'catalog' ||
        st.catalogLoading ||
        st.catalogLoadingMore ||
        st.catalogNeedsLogin ||
        st.catalogBatchProgress?.running
      ) {
        return;
      }
      const fetchedAtSecs = normalizeEpochSeconds(st.catalogPage?.fetchedAt);
      if (fetchedAtSecs === null) return;
      const nowMs = Date.now();
      if (nowMs / 1000 - fetchedAtSecs <= STALE_CATALOG_TTL_SECS) {
        return;
      }
      if (nowMs - lastAutoRefreshAtRef.current < AUTO_REFRESH_COOLDOWN_MS) {
        return;
      }
      lastAutoRefreshAtRef.current = nowMs;
      const scrollEl = document.getElementById('hiresdesk-main-scroll');
      if (scrollEl && scrollEl.scrollTop > 0 && pendingScrollRestoreRef.current === null) {
        pendingScrollRestoreRef.current = scrollEl.scrollTop;
      }
      void fetchCatalog({ forceRefresh: true });
    };

    window.addEventListener('focus', maybeAutoRefreshStaleCatalog);
    document.addEventListener('visibilitychange', maybeAutoRefreshStaleCatalog);
    return () => {
      window.removeEventListener('focus', maybeAutoRefreshStaleCatalog);
      document.removeEventListener('visibilitychange', maybeAutoRefreshStaleCatalog);
    };
  }, [fetchCatalog]);

  const sectionTitle = SECTION_TITLE[activeSection];

  const handleSearchSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void searchCatalog(inputValue);
  };

  const handleRefresh = () => {
    lastAutoRefreshAtRef.current = Date.now();
    void fetchCatalog({ forceRefresh: true });
  };

  const scrollToTop = () => {
    const scrollEl = document.getElementById('hiresdesk-main-scroll');
    scrollEl?.scrollTo({ top: 0, behavior: 'smooth' });
  };

  const showFilterBar =
    (activeSection === 'Hires' || activeSection === 'Class') &&
    catalogPage &&
    catalogPage.filterGroups.length > 0;

  const activeFilterSummary = (() => {
    if (!catalogPage) return activeFilterParamValue || null;
    for (const group of catalogPage.filterGroups) {
      for (const opt of group.options) {
        const isActive =
          opt.active ||
          (activeFilterParamName === opt.paramName &&
            activeFilterParamValue === opt.paramValue);
        if (isActive && opt.paramValue) {
          const { name } = splitFilterOptionLabel(opt.label);
          return `${group.title}：${name}`;
        }
      }
    }
    return activeFilterParamValue || null;
  })();

  const isChanpaiOverview = Boolean(
    activeSection === 'Chanpai' &&
      !activeLabel &&
      catalogPage &&
      catalogPage.labels.length > 0,
  );

  const isLatestTimeline = Boolean(
    activeSection === 'Latest' &&
      catalogPage &&
      catalogPage.latestGroups.length > 0,
  );

  const isAlbumGridView = !catalogNeedsLogin && !(activeSection === 'Chanpai' && !activeLabel);

  const visibleCatalogItems = useMemo<AlbumCardDto[]>(() => {
    if (!catalogPage || isChanpaiOverview) return [];
    if (isLatestTimeline) {
      const seen = new Set<string>();
      const list: AlbumCardDto[] = [];
      for (const group of catalogPage.latestGroups) {
        for (const item of group.items) {
          if (!seen.has(item.id)) {
            seen.add(item.id);
            list.push(item);
          }
        }
      }
      return list;
    }
    return catalogPage.items;
  }, [catalogPage, isChanpaiOverview, isLatestTimeline]);

  const visibleIndexById = useMemo(() => {
    const map = new Map<string, number>();
    visibleCatalogItems.forEach((item, idx) => {
      if (!map.has(item.id)) {
        map.set(item.id, idx);
      }
    });
    return map;
  }, [visibleCatalogItems]);

  const catalogOwnershipStats = useMemo(() => {
    const byId = new Map<string, AlbumOwnershipInfo>();
    const unownedIds: string[] = [];
    const upgradableIds: string[] = [];
    const seenIds = new Set<string>();

    for (const album of visibleCatalogItems) {
      if (seenIds.has(album.id)) continue;
      seenIds.add(album.id);
      const info = resolveAlbumOwnership(album);
      byId.set(album.id, info);
      if (!info.isOwned) {
        unownedIds.push(album.id);
      }
      if (info.isUpgradable) {
        upgradableIds.push(album.id);
      }
    }

    return {
      byId,
      unownedIds,
      upgradableIds,
      unownedCount: unownedIds.length,
      upgradableCount: upgradableIds.length,
    };
  }, [visibleCatalogItems, resolveAlbumOwnership]);

  const navigateHistoryTo = useCallback(
    (targetIdx: number) => {
      const stack = historyStackRef.current;
      if (targetIdx < 0 || targetIdx >= stack.length || targetIdx === historyIdxRef.current) {
        return;
      }

      const scrollEl = document.getElementById('hiresdesk-main-scroll');
      const curIdx = historyIdxRef.current;
      if (
        curIdx >= 0 &&
        curIdx < stack.length &&
        scrollEl &&
        !useAppStore.getState().catalogLoading &&
        pendingScrollRestoreRef.current === null
      ) {
        stack[curIdx] = {
          ...stack[curIdx],
          scrollTop: scrollEl.scrollTop,
        };
      }

      const target = stack[targetIdx];
      const st = useAppStore.getState();
      const currentKey = buildHistoryEntryKey({
        section: st.activeSection,
        searchQuery: st.searchQuery,
        filterParamName: st.activeFilterParamName,
        filterParamValue: st.activeFilterParamValue,
        labelId: st.activeLabel?.id ?? null,
      });
      const targetKey = buildHistoryEntryKey({
        section: target.section,
        searchQuery: target.searchQuery,
        filterParamName: target.filterParamName,
        filterParamValue: target.filterParamValue,
        labelId: target.label?.id ?? null,
      });

      historyIdxRef.current = targetIdx;
      syncHistoryFlags();
      pendingScrollRestoreRef.current = Math.max(0, target.scrollTop || 0);
      setSelectedIds(new Set());
      lastToggledIndexRef.current = null;

      if (targetKey !== currentKey) {
        suppressPushRef.current = true;
      }

      void fetchCatalog({
        section: target.section,
        query: target.searchQuery,
        filterParamName: target.filterParamName,
        filterParamValue: target.filterParamValue,
        label: target.label,
        forceRefresh: false,
      });
    },
    [fetchCatalog, syncHistoryFlags],
  );

  const handleHistoryBack = useCallback(() => {
    if (historyIdxRef.current > 0) {
      navigateHistoryTo(historyIdxRef.current - 1);
    }
  }, [navigateHistoryTo]);

  const handleHistoryForward = useCallback(() => {
    if (historyIdxRef.current < historyStackRef.current.length - 1) {
      navigateHistoryTo(historyIdxRef.current + 1);
    }
  }, [navigateHistoryTo]);

  const handleOpenLabel = useCallback(
    (label: ActiveLabelContext) => {
      const scrollEl = document.getElementById('hiresdesk-main-scroll');
      if (scrollEl) {
        liveScrollTopRef.current = scrollEl.scrollTop;
        const curEntry = historyStackRef.current[historyIdxRef.current];
        if (curEntry) {
          curEntry.scrollTop = scrollEl.scrollTop;
        }
      }
      void openLabelCatalog(label);
    },
    [openLabelCatalog],
  );

  const handleBackToChanpai = useCallback(() => {
    const prevIdx = historyIdxRef.current - 1;
    const prevEntry = prevIdx >= 0 ? historyStackRef.current[prevIdx] : null;
    if (prevEntry && prevEntry.section === 'Chanpai' && !prevEntry.label) {
      navigateHistoryTo(prevIdx);
      return;
    }
    void navigateCatalogSection('Chanpai');
  }, [navigateCatalogSection, navigateHistoryTo]);

  // Unified Catalog History Stack tracking
  useEffect(() => {
    const normalizedEntry: CatalogHistoryEntry = {
      section: activeSection,
      searchQuery: activeSection === 'Search' ? searchQuery : '',
      filterParamName: activeFilterParamName,
      filterParamValue: activeFilterParamValue,
      label: activeSection === 'Chanpai' && activeLabel ? { ...activeLabel } : null,
      scrollTop: 0,
    };
    const nextKey = buildHistoryEntryKey({
      section: normalizedEntry.section,
      searchQuery: normalizedEntry.searchQuery,
      filterParamName: normalizedEntry.filterParamName,
      filterParamValue: normalizedEntry.filterParamValue,
      labelId: normalizedEntry.label?.id ?? null,
    });

    if (suppressPushRef.current) {
      suppressPushRef.current = false;
      mountedRef.current = true;
      syncHistoryFlags();
      return;
    }

    const stack = historyStackRef.current;
    const idx = historyIdxRef.current;
    const isInitialMount = !mountedRef.current;
    mountedRef.current = true;

    if (stack.length === 0 || idx < 0 || idx >= stack.length) {
      historyStackRef.current = [normalizedEntry];
      historyIdxRef.current = 0;
      liveScrollTopRef.current = 0;
      persistedCatalogScrollTop = 0;
      pendingScrollRestoreRef.current = 0;
      syncHistoryFlags();
      return;
    }

    const cur = stack[idx];
    const curKey = buildHistoryEntryKey({
      section: cur.section,
      searchQuery: cur.searchQuery,
      filterParamName: cur.filterParamName,
      filterParamValue: cur.filterParamValue,
      labelId: cur.label?.id ?? null,
    });

    if (curKey === nextKey) {
      // Returned to Catalog workspace on the same route: always restore remembered scroll offset (even 0)
      if (isInitialMount) {
        const restoredTop = Math.max(0, cur.scrollTop ?? persistedCatalogScrollTop ?? 0);
        pendingScrollRestoreRef.current = restoredTop;
        liveScrollTopRef.current = restoredTop;
      }
      syncHistoryFlags();
      return;
    }

    // Save outgoing entry's scroll position before pushing
    const outgoingScrollTop =
      pendingScrollRestoreRef.current !== null
        ? cur.scrollTop
        : Math.max(0, liveScrollTopRef.current);
    stack[idx] = {
      ...cur,
      scrollTop: outgoingScrollTop,
    };

    const nextStack = stack.slice(0, idx + 1);
    nextStack.push(normalizedEntry);
    if (nextStack.length > MAX_HISTORY_ENTRIES) {
      nextStack.splice(0, nextStack.length - MAX_HISTORY_ENTRIES);
    }

    historyStackRef.current = nextStack;
    historyIdxRef.current = nextStack.length - 1;
    pendingScrollRestoreRef.current = null;
    liveScrollTopRef.current = 0;
    persistedCatalogScrollTop = 0;
    setShowBackTop(false);
    setSelectedIds(new Set());
    lastToggledIndexRef.current = null;
    if (activeSection === 'Chanpai' && !activeLabel) {
      setBatchMode(false);
    }
    syncHistoryFlags();

    const scrollEl = document.getElementById('hiresdesk-main-scroll');
    if (scrollEl) {
      scrollEl.scrollTo({ top: 0, behavior: 'instant' });
      if (scrollEl.scrollTop !== 0) {
        scrollEl.scrollTop = 0;
      }
    }
  }, [
    activeSection,
    searchQuery,
    activeFilterParamName,
    activeFilterParamValue,
    activeLabel?.id,
    syncHistoryFlags,
  ]);

  // Unified Alt+ArrowLeft / Alt+ArrowRight and Mouse Side Buttons (3/4) Navigation
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      if (isEditableEventTarget(e.target)) return;
      if (e.key === 'ArrowLeft' && isCatalogActiveWithoutModals()) {
        if (historyIdxRef.current > 0) {
          e.preventDefault();
          handleHistoryBack();
        }
      } else if (e.key === 'ArrowRight' && isCatalogActiveWithoutModals()) {
        if (historyIdxRef.current < historyStackRef.current.length - 1) {
          e.preventDefault();
          handleHistoryForward();
        }
      }
    };

    const handleMouseUp = (e: MouseEvent) => {
      if (e.button !== 3 && e.button !== 4) return;
      if (!isCatalogActiveWithoutModals()) return;
      e.preventDefault();
      if (e.button === 3) {
        handleHistoryBack();
      } else if (e.button === 4) {
        handleHistoryForward();
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('mouseup', handleMouseUp);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('mouseup', handleMouseUp);
    };
  }, [handleHistoryBack, handleHistoryForward]);

  // Restore remembered scrollTop once catalogLoading settles to false
  useEffect(() => {
    if (catalogLoading || pendingScrollRestoreRef.current === null) {
      return;
    }

    const targetTop = Math.max(0, pendingScrollRestoreRef.current);
    let innerRafId: number | null = null;
    const applyScrollTop = () => {
      const scrollEl = document.getElementById('hiresdesk-main-scroll');
      if (!scrollEl) return;
      scrollEl.scrollTo({ top: targetTop, behavior: 'instant' });
      if (scrollEl.scrollTop !== targetTop) {
        scrollEl.scrollTop = targetTop;
      }
      liveScrollTopRef.current = scrollEl.scrollTop;
      persistedCatalogScrollTop = scrollEl.scrollTop;
      setShowBackTop(scrollEl.scrollTop > 520);
    };

    const rafId = window.requestAnimationFrame(() => {
      applyScrollTop();
      innerRafId = window.requestAnimationFrame(() => {
        const scrollEl = document.getElementById('hiresdesk-main-scroll');
        if (scrollEl && Math.abs(scrollEl.scrollTop - targetTop) > 2) {
          applyScrollTop();
        }
        if (scrollEl) {
          liveScrollTopRef.current = scrollEl.scrollTop;
        }
        pendingScrollRestoreRef.current = null;
      });
    });

    return () => {
      window.cancelAnimationFrame(rafId);
      if (innerRafId !== null) {
        window.cancelAnimationFrame(innerRafId);
      }
    };
  }, [
    catalogLoading,
    activeSection,
    activeLabel?.id,
    searchQuery,
    activeFilterParamName,
    activeFilterParamValue,
  ]);

  // Reset range anchor on full page reload (preserving anchor during infinite-scroll loadMore)
  useEffect(() => {
    if (catalogLoading) {
      lastToggledIndexRef.current = null;
    }
  }, [catalogLoading]);

  // Clear batch selections cleanly after a batch enqueue run completes
  useEffect(() => {
    const isRunning = Boolean(catalogBatchProgress?.running);
    if (prevBatchRunningRef.current && !isRunning) {
      setSelectedIds(new Set());
      lastToggledIndexRef.current = null;
    }
    prevBatchRunningRef.current = isRunning;
  }, [catalogBatchProgress?.running]);

  useEffect(() => {
    if (!isAlbumGridView && batchMode) {
      setBatchMode(false);
      setSelectedIds(new Set());
      lastToggledIndexRef.current = null;
    }
  }, [isAlbumGridView, batchMode]);

  const handleBatchCardSelect = useCallback(
    (albumId: string, cardIndex: number, isShiftRange: boolean) => {
      const resolvedIdx =
        cardIndex >= 0 ? cardIndex : (visibleIndexById.get(albumId) ?? -1);

      if (
        isShiftRange &&
        lastToggledIndexRef.current !== null &&
        resolvedIdx >= 0 &&
        visibleCatalogItems.length > 0
      ) {
        const anchor = Math.max(
          0,
          Math.min(visibleCatalogItems.length - 1, lastToggledIndexRef.current),
        );
        const target = Math.max(
          0,
          Math.min(visibleCatalogItems.length - 1, resolvedIdx),
        );
        const start = Math.min(anchor, target);
        const end = Math.max(anchor, target);

        setSelectedIds((prev) => {
          const next = new Set(prev);
          for (let i = start; i <= end; i += 1) {
            const item = visibleCatalogItems[i];
            if (item) {
              next.add(item.id);
            }
          }
          return next;
        });
        lastToggledIndexRef.current = target;
        return;
      }

      setSelectedIds((prev) => {
        const next = new Set(prev);
        if (next.has(albumId)) {
          next.delete(albumId);
        } else {
          next.add(albumId);
        }
        return next;
      });
      if (resolvedIdx >= 0) {
        lastToggledIndexRef.current = resolvedIdx;
      }
    },
    [visibleCatalogItems, visibleIndexById],
  );

  const handleDirectModifierEnterBatch = useCallback(
    (albumId: string, cardIndex: number, isShiftKey: boolean) => {
      if (!isAlbumGridView) return;
      const resolvedIdx =
        cardIndex >= 0 ? cardIndex : (visibleIndexById.get(albumId) ?? -1);
      setBatchMode(true);

      if (
        isShiftKey &&
        lastToggledIndexRef.current !== null &&
        resolvedIdx >= 0 &&
        visibleCatalogItems.length > 0
      ) {
        const anchor = Math.max(
          0,
          Math.min(visibleCatalogItems.length - 1, lastToggledIndexRef.current),
        );
        const target = Math.max(
          0,
          Math.min(visibleCatalogItems.length - 1, resolvedIdx),
        );
        const start = Math.min(anchor, target);
        const end = Math.max(anchor, target);
        setSelectedIds((prev) => {
          const next = new Set(prev);
          for (let i = start; i <= end; i += 1) {
            const item = visibleCatalogItems[i];
            if (item) {
              next.add(item.id);
            }
          }
          return next;
        });
        lastToggledIndexRef.current = target;
        return;
      }

      setSelectedIds((prev) => {
        const next = new Set(prev);
        next.add(albumId);
        return next;
      });
      if (resolvedIdx >= 0) {
        lastToggledIndexRef.current = resolvedIdx;
      }
    },
    [isAlbumGridView, visibleCatalogItems, visibleIndexById],
  );

  const handleToggleBatchMode = useCallback(() => {
    setBatchMode((prev) => {
      if (prev) {
        setSelectedIds(new Set());
      }
      lastToggledIndexRef.current = null;
      return !prev;
    });
  }, []);

  const handleSelectAllCurrentPage = useCallback(() => {
    setSelectedIds(new Set(visibleCatalogItems.map((a) => a.id)));
    lastToggledIndexRef.current = null;
  }, [visibleCatalogItems]);

  const handleSelectUnownedOnly = useCallback(() => {
    setSelectedIds(new Set(catalogOwnershipStats.unownedIds));
    lastToggledIndexRef.current = null;
  }, [catalogOwnershipStats.unownedIds]);

  const handleSelectUpgradableOnly = useCallback(() => {
    setSelectedIds(new Set(catalogOwnershipStats.upgradableIds));
    lastToggledIndexRef.current = null;
  }, [catalogOwnershipStats.upgradableIds]);

  const handleInvertSelection = useCallback(() => {
    setSelectedIds((prev) => {
      const next = new Set<string>();
      for (const album of visibleCatalogItems) {
        if (!prev.has(album.id)) {
          next.add(album.id);
        }
      }
      return next;
    });
    lastToggledIndexRef.current = null;
  }, [visibleCatalogItems]);

  const handleClearSelection = useCallback(() => {
    setSelectedIds(new Set());
    lastToggledIndexRef.current = null;
  }, []);

  const handleExitBatchMode = useCallback(() => {
    setBatchMode(false);
    setSelectedIds(new Set());
    lastToggledIndexRef.current = null;
  }, []);

  // Press Escape while in batchMode (when no modal is open) to clear selection & exit batchMode cleanly
  useEffect(() => {
    if (!batchMode) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      if (!isCatalogActiveWithoutModals()) return;
      e.preventDefault();
      handleExitBatchMode();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [batchMode, handleExitBatchMode]);

  const handleBatchEnqueue = useCallback(() => {
    if (selectedIds.size === 0 || catalogBatchProgress?.running) return;
    void enqueueCatalogBatch?.(Array.from(selectedIds), batchSyncToDap);
  }, [selectedIds, catalogBatchProgress?.running, enqueueCatalogBatch, batchSyncToDap]);

  const cardActionContextRef = useRef({
    batchMode,
    visibleIndexById,
    handleBatchCardSelect,
  });
  cardActionContextRef.current = {
    batchMode,
    visibleIndexById,
    handleBatchCardSelect,
  };

  const handleOpenAlbumCard = useCallback(
    (card: AlbumCardDto) => {
      const ctx = cardActionContextRef.current;
      if (ctx.batchMode) {
        const idx = ctx.visibleIndexById.get(card.id) ?? -1;
        ctx.handleBatchCardSelect(card.id, idx, false);
        return;
      }
      void openAlbumDetail(card);
    },
    [openAlbumDetail],
  );

  const handleArtistSearch = useCallback(
    (artist: string) => {
      if (cardActionContextRef.current.batchMode) return;
      void searchCatalog(artist);
    },
    [searchCatalog],
  );

  const renderAlbumGridCard = (album: AlbumCardDto, cardKey: string, cardIndex: number) => {
    const isSelected = batchMode && selectedIds.has(album.id);
    const matchedTask = taskByAlbumId.get(album.id) ?? null;
    const ownership =
      catalogOwnershipStats.byId.get(album.id) ?? resolveAlbumOwnership(album);
    const { localMatch, isUpgradable: isUpgradeAvailable } = ownership;

    return (
      <div
        key={cardKey}
        onMouseDownCapture={(e) => {
          if (e.shiftKey) {
            e.preventDefault();
          }
        }}
        onClickCapture={(e) => {
          if (!batchMode && (e.shiftKey || e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            e.stopPropagation();
            handleDirectModifierEnterBatch(album.id, cardIndex, e.shiftKey);
          }
        }}
        className={`relative rounded-xl transition-all ${
          isSelected ? 'ring-2 ring-[#D4A853] ring-offset-1 ring-offset-[#0C0D10]' : ''
        }`}
      >
        <AlbumCard
          album={album}
          onSelect={handleOpenAlbumCard}
          onArtistClick={handleArtistSearch}
          activeTask={matchedTask}
          matchedLocalAlbum={localMatch?.album ?? null}
          localSpecBadge={localMatch?.badge ?? null}
          ownershipStatus={localMatch ? (isUpgradeAvailable ? 'upgradeable' : 'owned') : null}
        />

        {/* Batch Mode: Full-Card Toggle Surface & Crisp Top-Right Checkbox */}
        {batchMode && (
          <button
            type="button"
            onClick={(e) => handleBatchCardSelect(album.id, cardIndex, e.shiftKey)}
            aria-pressed={isSelected}
            aria-label={isSelected ? `取消选择 ${album.title}` : `选择 ${album.title}`}
            className={`absolute inset-0 z-10 rounded-xl transition-colors cursor-pointer focus:outline-none focus-visible:ring-2 focus-visible:ring-[#D4A853] ${
              isSelected ? 'bg-[#D4A853]/[0.08]' : 'bg-transparent hover:bg-white/[0.04]'
            }`}
          >
            <span
              className={`absolute top-2 right-2 w-5 h-5 rounded-md flex items-center justify-center border transition-colors ${
                isSelected
                  ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                  : 'bg-[#0C0D10]/90 border-white/25 text-transparent'
              }`}
            >
              <Check className="w-3.5 h-3.5 stroke-[2.8]" />
            </span>
          </button>
        )}
      </div>
    );
  };

  return (
    <div className="min-h-full flex flex-col">
      {/* Top Sticky Search & Sync Header */}
      <header className="sticky top-0 z-20 bg-[#0C0D10] shadow-[0_8px_24px_rgba(0,0,0,0.45)] border-b border-white/[0.07] px-6 py-3.5">
        <div className="flex flex-col lg:flex-row lg:items-center justify-between gap-3.5">
          {/* History Controls + Section Title / Label Breadcrumb */}
          <div className="flex items-center gap-2.5 min-w-0">
            <div className="inline-flex items-center rounded-lg bg-white/[0.04] border border-white/[0.08] p-0.5 shrink-0">
              <button
                type="button"
                onClick={handleHistoryBack}
                disabled={!canGoBack}
                title="后退 (Alt+←)"
                aria-label="后退"
                className="p-1.5 rounded-md text-[#ECEEF2] hover:bg-white/[0.08] transition-colors disabled:opacity-30 disabled:hover:bg-transparent disabled:cursor-not-allowed"
              >
                <ArrowLeft className="w-3.5 h-3.5" />
              </button>
              <button
                type="button"
                onClick={handleHistoryForward}
                disabled={!canGoForward}
                title="前进 (Alt+→)"
                aria-label="前进"
                className="p-1.5 rounded-md text-[#ECEEF2] hover:bg-white/[0.08] transition-colors disabled:opacity-30 disabled:hover:bg-transparent disabled:cursor-not-allowed"
              >
                <ArrowRight className="w-3.5 h-3.5" />
              </button>
            </div>

            <div className="min-w-0">
              {activeSection === 'Chanpai' && activeLabel ? (
                <div className="flex items-center gap-2.5 min-w-0">
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 text-[11px] text-[#636978]">
                      <button
                        type="button"
                        onClick={handleBackToChanpai}
                        className="hover:text-[#ECEEF2] transition-colors"
                        title="返回发烧厂牌列表"
                      >
                        发烧厂牌
                      </button>
                      <ChevronRight className="w-3 h-3 shrink-0" />
                      <span className="text-[#D4A853]">厂牌专辑</span>
                    </div>
                    <div className="flex items-center gap-2.5 flex-wrap">
                      <h2
                        title={activeLabel.name}
                        className="text-[18px] font-semibold text-[#ECEEF2] truncate max-w-[440px]"
                      >
                        {activeLabel.name}
                      </h2>
                      {catalogBatchProgress?.running && (
                        <span
                          title={`批量入队 ${catalogBatchProgress.done}/${catalogBatchProgress.total}${catalogBatchProgress.currentTitle ? ` · ${catalogBatchProgress.currentTitle}` : ''}`}
                          className="inline-flex items-center gap-1.5 max-w-[260px] px-2 py-0.5 rounded text-[11px] font-mono tabular-nums bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/30 shrink-0"
                        >
                          <Loader2 className="w-2.5 h-2.5 animate-spin shrink-0" />
                          <span className="truncate">
                            批量入队 {catalogBatchProgress.done}/{catalogBatchProgress.total}
                            {catalogBatchProgress.currentTitle
                              ? ` · ${catalogBatchProgress.currentTitle}`
                              : ''}
                          </span>
                        </span>
                      )}
                    </div>
                  </div>
                </div>
              ) : (
                <div className="flex items-baseline gap-2.5 flex-wrap min-w-0">
                  <h2
                    title={
                      activeSection === 'Search' && searchQuery
                        ? `搜索：${searchQuery}`
                        : sectionTitle
                    }
                    className="text-[18px] font-semibold tracking-tight text-[#ECEEF2] truncate max-w-[460px]"
                  >
                    {activeSection === 'Search' && searchQuery
                      ? `搜索：${searchQuery}`
                      : sectionTitle}
                  </h2>
                  {catalogPage && !catalogLoading && (
                    <span
                      title={formatSyncTimestampTooltip(catalogPage.fetchedAt)}
                      className="text-[12px] font-mono tabular-nums text-[#6E7482] shrink-0"
                    >
                      {catalogPage.fromCache ? '缓存' : '已同步'} ·{' '}
                      {formatRelativeTime(catalogPage.fetchedAt)}
                    </span>
                  )}
                  {catalogBatchProgress?.running && (
                    <span
                      title={`批量入队 ${catalogBatchProgress.done}/${catalogBatchProgress.total}${catalogBatchProgress.currentTitle ? ` · ${catalogBatchProgress.currentTitle}` : ''}`}
                      className="inline-flex items-center gap-1.5 max-w-[260px] px-2 py-0.5 rounded text-[11px] font-mono tabular-nums bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/30 shrink-0"
                    >
                      <Loader2 className="w-2.5 h-2.5 animate-spin shrink-0" />
                      <span className="truncate">
                        批量入队 {catalogBatchProgress.done}/{catalogBatchProgress.total}
                        {catalogBatchProgress.currentTitle
                          ? ` · ${catalogBatchProgress.currentTitle}`
                          : ''}
                      </span>
                    </span>
                  )}
                </div>
              )}
            </div>
          </div>

          {/* Search Form + Batch Toggle + Sync Button */}
          <div className="flex items-center gap-2 shrink-0">
            <form onSubmit={handleSearchSubmit} className="relative w-full sm:w-[280px] lg:w-[320px]">
              <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
              <input
                ref={searchInputRef}
                data-page-search-input="true"
                type="text"
                value={inputValue}
                onChange={(e) => setInputValue(e.target.value)}
                placeholder="搜索专辑、艺人、厂牌..."
                className="w-full pl-9 pr-9 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978] transition-colors"
              />
              {inputValue ? (
                <button
                  type="button"
                  onClick={() => {
                    setInputValue('');
                    if (activeSection === 'Search') {
                      void navigateCatalogSection('Home');
                    }
                  }}
                  className="absolute right-2 top-1/2 -translate-y-1/2 p-1 rounded text-[#636978] hover:text-[#ECEEF2]"
                  aria-label="清空搜索"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              ) : (
                <kbd
                  title="按 / 聚焦当前页搜索；Ctrl+K 打开全局跨库搜索"
                  className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 px-1.5 py-0.5 rounded bg-white/[0.04] border border-white/[0.07] text-[11px] font-mono text-[#636978]"
                >
                  /
                </kbd>
              )}
            </form>

            {isAlbumGridView && (
              <button
                type="button"
                onClick={handleToggleBatchMode}
                disabled={!batchMode && (catalogLoading || visibleCatalogItems.length === 0)}
                title="开启批量多选模式（也可按住 Shift 或 Ctrl 直接点击专辑卡片进入）"
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors disabled:opacity-50 ${
                  batchMode
                    ? 'bg-[#D4A853]/15 border-[#D4A853]/40 text-[#D4A853]'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-[#ECEEF2]'
                }`}
              >
                <CheckSquare className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>批量下载</span>
              </button>
            )}

            <button
              type="button"
              onClick={handleRefresh}
              disabled={catalogLoading}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors disabled:opacity-50"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 text-[#D4A853] ${catalogLoading ? 'animate-spin' : ''}`}
              />
              <span>刷新</span>
            </button>
          </div>
        </div>

        {/* Batch Multi-Album Queue Action Strip */}
        {batchMode && isAlbumGridView && (
          <div className="mt-2.5 bg-[#121419] border border-white/[0.08] rounded-lg px-3.5 py-2 flex items-center justify-between gap-3 flex-wrap">
            <div className="flex items-center gap-1.5 flex-wrap">
              <button
                type="button"
                onClick={handleSelectAllCurrentPage}
                disabled={visibleCatalogItems.length === 0}
                className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                全选当前页
              </button>
              <button
                type="button"
                onClick={handleSelectUnownedOnly}
                disabled={catalogOwnershipStats.unownedCount === 0}
                title={
                  catalogOwnershipStats.unownedCount > 0
                    ? '仅勾选尚未收入本地曲库的专辑，自动排除已入库专辑'
                    : '当前已加载专辑均已在本地曲库中'
                }
                className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium tabular-nums transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                仅选未入库 ({catalogOwnershipStats.unownedCount})
              </button>
              <button
                type="button"
                onClick={handleSelectUpgradableOnly}
                disabled={catalogOwnershipStats.upgradableCount === 0}
                title={
                  catalogOwnershipStats.upgradableCount > 0
                    ? '仅勾选在线规格高于本地已收藏版本的专辑（如 24-bit / DSD 升级本地 16/44.1）'
                    : '当前已加载列表中暂无高于本地规格的可升级专辑'
                }
                className="px-2.5 py-1 rounded-md bg-[#D4A853]/10 hover:bg-[#D4A853]/18 border border-[#D4A853]/30 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1 tabular-nums transition-colors disabled:opacity-35 disabled:hover:bg-[#D4A853]/10 disabled:cursor-not-allowed"
              >
                <ArrowUp className="w-3 h-3 stroke-[2.4]" />
                <span>仅选可升级 ({catalogOwnershipStats.upgradableCount})</span>
              </button>
              <button
                type="button"
                onClick={handleInvertSelection}
                disabled={visibleCatalogItems.length === 0}
                title="反选当前已加载的专辑列表"
                className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                反选
              </button>
              <button
                type="button"
                onClick={handleClearSelection}
                disabled={selectedIds.size === 0}
                className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                清空勾选
              </button>
              <span className="text-[12px] text-[#9BA1AE] pl-1.5 tabular-nums">
                已选{' '}
                <span className="font-mono font-semibold text-[#ECEEF2]">
                  {selectedIds.size}
                </span>{' '}
                张
              </span>
              <span className="hidden 2xl:inline text-[11px] text-[#636978] pl-1">
                Shift 连选 · Esc 退出
              </span>
            </div>

            <div className="flex items-center gap-2 flex-wrap shrink-0">
              <label
                title="下载入库完成后自动同步至已连接的随身播放器"
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md bg-[#161920] hover:bg-white/[0.06] border border-white/[0.08] cursor-pointer select-none text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
              >
                <input
                  type="checkbox"
                  checked={batchSyncToDap}
                  onChange={(e) => setBatchSyncToDap(e.target.checked)}
                  className="sr-only"
                />
                <span
                  className={`w-3.5 h-3.5 rounded flex items-center justify-center border transition-colors ${
                    batchSyncToDap
                      ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                      : 'bg-[#0C0D10] border-white/25 text-transparent'
                  }`}
                >
                  <Check className="w-2.5 h-2.5 stroke-[3]" />
                </span>
                <span className={batchSyncToDap ? 'text-[#ECEEF2] font-medium' : ''}>
                  完成后同步播放器
                </span>
              </label>

              <button
                type="button"
                onClick={handleBatchEnqueue}
                disabled={selectedIds.size === 0 || Boolean(catalogBatchProgress?.running)}
                className="px-3.5 py-1 rounded-md bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
              >
                {catalogBatchProgress?.running ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Download className="w-3.5 h-3.5 stroke-[2.2]" />
                )}
                <span>批量转存下载</span>
              </button>
              <button
                type="button"
                onClick={handleExitBatchMode}
                title="清空勾选并退出批量模式 (Esc)"
                className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium transition-colors"
              >
                退出批量
              </button>
            </div>
          </div>
        )}

        {/* Dynamic Site Filter Pills (`Hires` & `Class`) */}
        {showFilterBar && (
          <div className="mt-3 pt-2.5 border-t border-white/[0.06]">
            {filtersCollapsed ? (
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-2 min-w-0 text-[12px]">
                  <span className="inline-flex items-center gap-1 text-[#636978] shrink-0">
                    <Filter className="w-3 h-3" />
                    筛选
                  </span>
                  {activeFilterSummary ? (
                    <span
                      title={activeFilterSummary}
                      className="text-[#D4A853] font-medium truncate"
                    >
                      {activeFilterSummary}
                    </span>
                  ) : (
                    <span className="text-[#636978]">全部专辑</span>
                  )}
                </div>
                <div className="flex items-center gap-3 shrink-0">
                  {(activeFilterParamName || activeFilterParamValue) && (
                    <button
                      type="button"
                      onClick={() => void applyCatalogFilter(null, null)}
                      className="text-[12px] text-[#D4A853] hover:underline inline-flex items-center gap-1"
                    >
                      <X className="w-3 h-3" />
                      清除筛选
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => setFiltersCollapsed(false)}
                    className="text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                  >
                    <span>展开筛选</span>
                    <ChevronDown className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            ) : (
              <div className="space-y-2">
                {catalogPage.filterGroups.map((group) => (
                  <div
                    key={group.title}
                    className="flex items-start sm:items-center gap-2.5 flex-wrap"
                  >
                    <span className="inline-flex items-center gap-1 text-[11px] font-medium text-[#636978] w-[48px] shrink-0">
                      <Filter className="w-3 h-3 shrink-0" />
                      <span className="truncate">{group.title}</span>
                    </span>
                    <div className="flex items-center gap-1.5 flex-wrap flex-1">
                      {group.options.map((opt) => {
                        const isActive =
                          opt.active ||
                          (activeFilterParamName === opt.paramName &&
                            activeFilterParamValue === opt.paramValue);
                        const { name, count } = splitFilterOptionLabel(opt.label);
                        return (
                          <button
                            key={`${opt.paramName}-${opt.paramValue}-${opt.label}`}
                            type="button"
                            onClick={() =>
                              void applyCatalogFilter(opt.paramName, opt.paramValue)
                            }
                            className={`px-2.5 py-1 rounded-md text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                              isActive
                                ? 'bg-[#D4A853] text-[#111215]'
                                : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.07]'
                            }`}
                          >
                            <span>{name}</span>
                            {count && (
                              <span
                                className={`text-[11px] font-mono tabular-nums ${
                                  isActive ? 'text-[#111215]/70' : 'text-[#636978]'
                                }`}
                              >
                                {count}
                              </span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                ))}
                <div className="flex items-center justify-end gap-3 pt-0.5">
                  {(activeFilterParamName || activeFilterParamValue) && (
                    <button
                      type="button"
                      onClick={() => void applyCatalogFilter(null, null)}
                      className="text-[12px] text-[#D4A853] hover:underline inline-flex items-center gap-1"
                    >
                      <X className="w-3 h-3" />
                      清除筛选
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => setFiltersCollapsed(true)}
                    className="text-[12px] text-[#636978] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                  >
                    <span>收起筛选</span>
                    <ChevronUp className="w-3.5 h-3.5" />
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </header>

      {/* Main Content Area */}
      <div className={`flex-1 p-6 space-y-6 ${abCompareActive ? 'pb-36' : 'pb-24'}`}>
        {/* SiteAuthRequired Prompt */}
        {catalogNeedsLogin && !catalogLoading && (
          <div className="max-w-[420px] mx-auto my-14 rounded-xl bg-[#121419] border border-white/[0.06] p-8 text-center space-y-3.5">
            <Lock className="w-7 h-7 mx-auto text-[#6E7482]" />
            <div className="space-y-1">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                请先登录账号
              </h3>
              <p className="text-[12px] text-[#9BA1AE]">
                登录后可浏览与下载在线专辑
              </p>
            </div>
            <div className="flex items-center justify-center gap-2.5 pt-1">
              <button
                type="button"
                onClick={() => setLoginModalOpen(true)}
                className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] transition-colors"
              >
                登录账号
              </button>
              <button
                type="button"
                onClick={handleRefresh}
                className="px-4 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors"
              >
                重新检测
              </button>
            </div>
          </div>
        )}

        {/* Initial Unloaded State */}
        {!catalogLoading && !catalogNeedsLogin && !catalogError && !catalogPage && (
          <div className="max-w-[420px] mx-auto my-14 rounded-xl bg-[#121419] border border-white/[0.06] p-8 text-center space-y-3.5">
            <Disc3 className="w-7 h-7 mx-auto text-[#6E7482]" />
            <div className="space-y-1">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2]">目录尚未加载</h3>
              <p className="text-[12px] text-[#9BA1AE]">
                登录账号或点击刷新加载专辑
              </p>
            </div>
            <div className="flex items-center justify-center flex-wrap gap-2.5 pt-1">
              <button
                type="button"
                onClick={() => setLoginModalOpen(true)}
                className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] transition-colors"
              >
                登录账号
              </button>
              <button
                type="button"
                onClick={handleRefresh}
                className="px-4 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors"
              >
                刷新目录
              </button>
            </div>
          </div>
        )}

        {/* Generic Fetch Error */}
        {catalogError && !catalogNeedsLogin && !catalogLoading && (
          <div className="rounded-xl bg-rose-500/10 border border-rose-500/30 p-4 flex flex-wrap items-center justify-between gap-4">
            <div className="flex items-start gap-3 text-rose-200 text-[13px] min-w-0 flex-1">
              <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
              <div className="min-w-0">
                <p className="font-medium">同步目录失败</p>
                <p className="text-[12px] text-rose-200/80 mt-0.5 break-words">{catalogError}</p>
              </div>
            </div>
            <div className="flex items-center gap-2 shrink-0">
              {!siteLoggedIn ? (
                <button
                  type="button"
                  onClick={() => setLoginModalOpen(true)}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  登录官网账号
                </button>
              ) : (
                <button
                  type="button"
                  onClick={() => setWorkspace('settings')}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  通道与规则设置
                </button>
              )}
              <button
                type="button"
                onClick={handleRefresh}
                className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold transition-colors"
              >
                重试
              </button>
            </div>
          </div>
        )}

        {/* Loading Skeleton */}
        {catalogLoading && (
          <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4">
            {Array.from({ length: 12 }).map((_, i) => (
              <AlbumCardSkeleton key={i} />
            ))}
          </div>
        )}

        {/* Search Artist Summary Header */}
        {!catalogLoading &&
          !catalogNeedsLogin &&
          activeSection === 'Search' &&
          catalogPage?.artistSummary && (
            <div className="rounded-xl bg-[#121419] border border-white/[0.06] p-4 flex flex-col sm:flex-row items-start sm:items-center gap-4">
              <div className="w-14 h-14 rounded-full bg-[#161920] overflow-hidden shrink-0 flex items-center justify-center">
                {resolveCoverSrc(catalogPage.artistSummary.avatarUrl) ? (
                  <img
                    src={resolveCoverSrc(catalogPage.artistSummary.avatarUrl)!}
                    alt={catalogPage.artistSummary.name}
                    className="w-full h-full object-cover"
                  />
                ) : (
                  <User className="w-6 h-6 text-[#D4A853]" />
                )}
              </div>
              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex items-center gap-2 flex-wrap min-w-0">
                  <span className="px-1.5 py-0.5 rounded bg-[#D4A853]/12 text-[#D4A853] text-[11px] font-medium shrink-0">
                    艺人
                  </span>
                  <h3
                    title={catalogPage.artistSummary.name}
                    className="text-[15px] font-semibold text-[#ECEEF2] truncate max-w-full"
                  >
                    {catalogPage.artistSummary.name}
                  </h3>
                  {catalogPage.artistSummary.albumCount != null &&
                    catalogPage.artistSummary.albumCount > 0 && (
                      <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                        · {catalogPage.artistSummary.albumCount} 张专辑
                      </span>
                    )}
                </div>
                {catalogPage.artistSummary.bio && (
                  <p
                    title={catalogPage.artistSummary.bio}
                    className="text-[12px] text-[#9BA1AE] line-clamp-2 leading-relaxed"
                  >
                    {catalogPage.artistSummary.bio}
                  </p>
                )}
              </div>
            </div>
          )}

        {/* Chanpai Audiophile Labels Grid */}
        {!catalogLoading && !catalogNeedsLogin && isChanpaiOverview && catalogPage && (
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3.5">
            {catalogPage.labels.map((label) => {
              const logoSrc = resolveCoverSrc(label.coverUrl);
              return (
                <button
                  key={label.id}
                  type="button"
                  onClick={() =>
                    handleOpenLabel({
                      id: label.id,
                      name: label.name,
                      url: label.url,
                    })
                  }
                  className="group text-left rounded-xl bg-[#121419] hover:bg-[#161920] border border-white/[0.06] hover:border-white/[0.14] p-3.5 flex items-center gap-3.5 transition-colors duration-150"
                >
                  <div className="w-14 h-14 rounded-lg bg-[#0C0D10] overflow-hidden shrink-0 flex items-center justify-center">
                    {logoSrc ? (
                      <img
                        src={logoSrc}
                        alt={label.name}
                        loading="lazy"
                        className="w-full h-full object-cover"
                      />
                    ) : (
                      <Award className="w-6 h-6 text-[#D4A853]/75" />
                    )}
                  </div>
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex items-center justify-between gap-2">
                      <h3
                        title={label.name}
                        className="text-[13px] font-semibold text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors truncate"
                      >
                        {label.name}
                      </h3>
                      <ChevronRight className="w-4 h-4 text-[#636978] group-hover:text-[#D4A853] shrink-0" />
                    </div>
                    <p
                      title={label.description || '浏览该厂牌收录专辑'}
                      className="text-[12px] text-[#9BA1AE] line-clamp-2 leading-relaxed"
                    >
                      {label.description || '浏览该厂牌收录专辑'}
                    </p>
                  </div>
                </button>
              );
            })}
          </div>
        )}

        {/* Latest Chronological Day-Grouped Timeline */}
        {!catalogLoading && !catalogNeedsLogin && isLatestTimeline && catalogPage && (
          <div className="space-y-8">
            {catalogPage.latestGroups.map((group) => (
              <section key={group.date} className="relative pl-5 border-l border-white/[0.08]">
                <span className="absolute -left-[4.5px] top-1.5 w-2 h-2 rounded-full bg-[#D4A853]" />
                <div className="flex items-baseline flex-wrap gap-2 mb-4">
                  <span className="text-[15px] font-mono font-semibold tabular-nums text-[#ECEEF2]">
                    {group.date}
                  </span>
                  <span className="text-[12px] text-[#6E7482]">·</span>
                  <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                    {group.items.length} 张专辑
                  </span>
                  {group.summary && (
                    <>
                      <span className="text-[12px] text-[#6E7482]">·</span>
                      <span
                        title={group.summary}
                        className="text-[12px] text-[#9BA1AE] truncate max-w-[420px]"
                      >
                        {group.summary}
                      </span>
                    </>
                  )}
                </div>
                <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4">
                  {group.items.map((album) =>
                    renderAlbumGridCard(
                      album,
                      `${group.date}-${album.id}`,
                      visibleIndexById.get(album.id) ?? -1,
                    ),
                  )}
                </div>
              </section>
            ))}
          </div>
        )}

        {/* Standard Album Grid */}
        {!catalogLoading &&
          !catalogNeedsLogin &&
          !isChanpaiOverview &&
          !isLatestTimeline &&
          catalogPage && (
            <>
              {catalogPage.items.length === 0 ? (
                <div className="py-20 text-center space-y-3">
                  <Disc3 className="w-8 h-8 text-[#6E7482] mx-auto" />
                  <div className="space-y-1">
                    <p className="text-[15px] font-semibold text-[#ECEEF2]">未找到相关专辑</p>
                    <p className="text-[12px] text-[#9BA1AE]">请尝试调整筛选条件或搜索词</p>
                  </div>
                  <div className="flex items-center justify-center gap-2.5 pt-1">
                    {(activeFilterParamName || activeFilterParamValue) && (
                      <button
                        type="button"
                        onClick={() => void applyCatalogFilter(null, null)}
                        className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors"
                      >
                        清除筛选
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={handleRefresh}
                      className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-medium transition-colors"
                    >
                      刷新目录
                    </button>
                  </div>
                </div>
              ) : (
                <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4">
                  {catalogPage.items.map((album, idx) =>
                    renderAlbumGridCard(album, album.id, idx),
                  )}
                </div>
              )}
            </>
          )}

        {/* Auto-Infinite-Scroll Sentinel + Load More Button */}
        {!catalogLoading && !catalogNeedsLogin && catalogPage?.nextCursorUrl && (
          <div ref={loadMoreSentinelRef} className="pt-4 pb-8 flex flex-col items-center gap-2">
            <button
              type="button"
              onClick={() => void loadNextCatalogPage()}
              disabled={catalogLoadingMore}
              className="px-5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] font-medium text-[13px] inline-flex items-center gap-2 transition-colors disabled:opacity-60"
            >
              {catalogLoadingMore ? (
                <>
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                  <span>正在加载下一页...</span>
                </>
              ) : (
                <>
                  <ChevronDown className="w-4 h-4 text-[#D4A853]" />
                  <span>加载下一页</span>
                </>
              )}
            </button>
            <p className="text-[11px] font-mono tabular-nums text-[#636978]">
              已加载 {catalogPage.items.length} 张专辑 · 下滑自动加载下一页
            </p>
          </div>
        )}
      </div>

      {/* Floating Back-to-Top Pill */}
      {showBackTop && (
        <button
          type="button"
          onClick={scrollToTop}
          title="回到顶部"
          className={`fixed right-6 ${
            abCompareActive ? 'bottom-[156px]' : 'bottom-[100px]'
          } z-30 px-3 py-1.5 rounded-full bg-[#161920] hover:bg-[#1C2029] border border-white/[0.09] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 shadow-panel transition-all`}
        >
          <ArrowUp className="w-3.5 h-3.5 text-[#D4A853]" />
          <span>顶部</span>
        </button>
      )}
    </div>
  );
};
