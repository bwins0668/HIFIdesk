import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowRight,
  ArrowUpRight,
  AudioLines,
  BookOpen,
  Check,
  CheckCircle2,
  CheckSquare,
  ChevronDown,
  ChevronUp,
  Cloud,
  Copy,
  Download,
  ExternalLink,
  FileArchive,
  FileAudio,
  FileText,
  FolderCog,
  FolderOpen,
  Headphones,
  KeyRound,
  ListChecks,
  Loader2,
  Music2,
  Pause,
  Play,
  RefreshCw,
  Settings2,
  ShieldAlert,
  Smartphone,
  Square,
  User,
  X,
} from 'lucide-react';
import type {
  AlbumBookletAssets,
  AlbumDetail,
  BaiduShareFileEntry,
  BaiduSharePreview,
  CloudStreamQueueItem,
  DownloadLink,
  LocalAlbum,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatSpeed,
  normalizeCardFormatSpec,
  openExternalUrl,
  parseIpcError,
  pickFolder,
  renderFolderTemplate,
  resolveCoverSrc,
  sanitizeWindowsName,
  tauriApi,
} from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import { VinylCoverPlaceholder } from './AlbumCard';

function isTopMostModal(selfEl: HTMLElement | null): boolean {
  if (!selfEl) return true;
  const selector = '[data-top-modal="true"], [role="dialog"][aria-modal="true"]';
  const modals = Array.from(document.querySelectorAll<HTMLElement>(selector));
  if (modals.length <= 1) return true;
  if (
    typeof document.elementsFromPoint === 'function' &&
    window.innerWidth > 0 &&
    window.innerHeight > 0
  ) {
    const hitStack = document.elementsFromPoint(
      Math.floor(window.innerWidth / 2),
      Math.floor(window.innerHeight / 2),
    );
    for (const node of hitStack) {
      if (node instanceof HTMLElement && node.matches(selector)) {
        return node === selfEl || selfEl.contains(node);
      }
    }
  }
  let topEl = modals[0];
  let topZ = Number.parseInt(window.getComputedStyle(topEl).zIndex, 10) || 0;
  for (let i = 1; i < modals.length; i += 1) {
    const candidate = modals[i];
    const z = Number.parseInt(window.getComputedStyle(candidate).zIndex, 10) || 0;
    if (z >= topZ) {
      topEl = candidate;
      topZ = z;
    }
  }
  return topEl === selfEl || selfEl.contains(topEl);
}

// In-memory cache keyed by `${shareUrl}::${sharePwd ?? ''}` to avoid redundant API hits when switching tabs/modals
const sharePreviewCache = new Map<string, BaiduSharePreview>();

function stripAudioExtension(filename: string): string {
  return filename
    .replace(/\.(flac|dsf|dff|wav|ape|alac|m4a|aiff|aif|wv|mp3|ogg|opus|iso)$/i, '')
    .trim();
}

function inferFormatLabel(file: BaiduShareFileEntry): string {
  if (file.formatLabel && file.formatLabel.trim()) {
    return file.formatLabel.trim().toUpperCase();
  }
  const idx = file.filename.lastIndexOf('.');
  if (idx >= 0 && idx < file.filename.length - 1) {
    return file.filename.slice(idx + 1).toUpperCase();
  }
  return file.isArchive ? 'ARCHIVE' : file.isAudio ? 'AUDIO' : 'FILE';
}

function extractTracklistFromDetail(detail: AlbumDetail | null): string[] {
  if (!detail) return [];
  if (Array.isArray(detail.tracklist) && detail.tracklist.length > 0) {
    return detail.tracklist.map((t) => t.trim()).filter(Boolean);
  }
  const text = detail.descriptionText || '';
  if (!text.trim()) return [];

  const lines = text.split(/\r?\n/);
  const parsed: string[] = [];
  const seen = new Set<string>();
  const numberedLineRe =
    /^\s*(?:(?:CD\s*\d+|Disc\s*\d+)\s*[-–—:：.]\s*)?(?:Track\s*)?(?:\d{3,}01|0?[1-9]|[1-9]\d)\s*(?:[.、)\]-]|(?:\s{2,}))\s*(.+)$/i;

  for (const raw of lines) {
    const line = raw.trim();
    if (!line || line.length > 140) continue;
    const match = line.match(numberedLineRe);
    if (!match) continue;
    let name = match[1].trim();
    name = name.replace(/\s*[\[(（]?\d{1,2}:\d{2}(?::\d{2})?[\])）]?\s*$/, '').trim();
    if (!name || name.length < 2) continue;
    if (/^(格式|大小|码率|采样|解压|密码|网盘|提取码|专辑|艺人|发行|厂牌)\s*[:：]/.test(name)) {
      continue;
    }
    const key = name.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      parsed.push(name);
    }
  }
  return parsed.length >= 2 ? parsed : [];
}

const BRACKETED_SPEC_RE =
  /[\[(（【][^\])）】]*?(?:(?:16|24|32)\s*(?:bit)?\s*[-/_]\s*(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)\s*(?:khz)?|(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)\s*khz|(?:16|24|32)\s*bit|sacd|dsd(?:\s*(?:64|128|256|512))?|dsf|dff|flac|alac|wav|ape|aiff|mqa|dxd|xrcd24?|k2hd|shm[\s-]*cd|remaster(?:ed)?|hi[\s-]*res|lossless|母带|无损|高解析)[^\])）】]*?[\])）】]/gi;

const STANDALONE_SPEC_RE =
  /(?<![a-z0-9])(?:(?:16|24|32)\s*(?:bit)?\s*[-/_]\s*(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)(?:\s*khz)?|(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)\s*khz|(?:16|24|32)\s*bit|shm[\s-]*sacd|sacd|dsd(?:\s*(?:64|128|256|512))?|flac|alac|wav|aiff|mqa|dxd|xrcd24?|k2hd|hi[\s-]*res|remaster(?:ed)?)(?![a-z0-9])/gi;

const ARTIST_STOP_TOKENS = new Set([
  'various',
  'artists',
  'va',
  'unknown',
  'artist',
  'feat',
  'ft',
  'the',
  'and',
  '群星',
  '未知',
  '未知艺人',
]);

function normalizeAlbumTitleForMatch(raw: string): string {
  if (!raw) return '';
  return raw
    .toLowerCase()
    .replace(BRACKETED_SPEC_RE, ' ')
    .replace(STANDALONE_SPEC_RE, ' ')
    .replace(
      /[\[\]()【】（）「」『』《》<>.,!?;:'"`~·•\-–—_/\\|@#$%^&*+=，。！？；：、‘’“”]+/g,
      ' ',
    )
    .replace(/\s+/g, ' ')
    .trim();
}

function parseSampleRateHzFromKhz(raw: string): number {
  const n = Number.parseFloat(raw);
  if (!Number.isFinite(n) || n <= 0) return 0;
  if (n >= 1000) return Math.round(n);
  if (Math.abs(n - 44) < 0.05 || Math.abs(n - 44.1) < 0.15) return 44100;
  if (Math.abs(n - 88) < 0.05 || Math.abs(n - 88.2) < 0.25) return 88200;
  if (Math.abs(n - 176) < 0.05 || Math.abs(n - 176.4) < 0.45) return 176400;
  if (Math.abs(n - 352) < 0.05 || Math.abs(n - 352.8) < 0.85) return 352800;
  return Math.round(n * 1000);
}

function computeSpecTierScore(badge: string, sampleRate?: number, bitDepth?: number): number {
  const text = (badge || '').trim();
  const upper = text.toUpperCase();
  const explicitSr =
    typeof sampleRate === 'number' && Number.isFinite(sampleRate) && sampleRate > 0
      ? sampleRate
      : 0;
  const explicitBd =
    typeof bitDepth === 'number' && Number.isFinite(bitDepth) && bitDepth > 0 ? bitDepth : 0;

  if (explicitSr >= 22_000_000 || /DSD\s*512|22\.[56]\s*MHZ/.test(upper)) return 950;
  if (explicitSr >= 11_000_000 || /DSD\s*256|11\.[23]\s*MHZ/.test(upper)) return 900;
  if (explicitSr >= 5_600_000 || /DSD\s*128|5\.6\s*MHZ/.test(upper)) return 850;
  if (explicitSr >= 2_800_000 || /DSD\s*64|2\.8\s*MHZ/.test(upper)) return 800;

  let sr = explicitSr;
  let bd = explicitBd;

  if (text && (sr <= 0 || bd <= 0)) {
    const pairMatch = text.match(
      /(?<![0-9])(16|24|32)\s*(?:bit)?(?:\s*[/_·-]\s*|\s+)(384|352\.8|352|192|176\.4|176|96|88\.2|88|48|44\.1|44)(?:\s*k(?:hz)?)?(?![0-9])/i,
    );
    if (pairMatch) {
      if (bd <= 0) bd = Number.parseInt(pairMatch[1], 10);
      if (sr <= 0) sr = parseSampleRateHzFromKhz(pairMatch[2]);
    }
  }
  if (text && bd <= 0) {
    const bitMatch = text.match(/(?<![0-9])(16|24|32)\s*bit\b/i);
    if (bitMatch) bd = Number.parseInt(bitMatch[1], 10);
  }
  if (text && sr <= 0) {
    const khzMatch = text.match(
      /(?<![0-9])(384|352\.8|352|192|176\.4|176|96|88\.2|88|48|44\.1)\s*k(?:hz)?\b/i,
    );
    if (khzMatch) sr = parseSampleRateHzFromKhz(khzMatch[1]);
  }

  const hasExplicitPcmPair = bd >= 16 && sr >= 44000 && sr < 2_800_000;
  if (!hasExplicitPcmPair && /(?<![A-Z0-9])(?:DSD|DSF|DFF|SACD)(?![A-Z0-9])/.test(upper)) {
    return 800;
  }

  if (bd > 0 || sr > 0) {
    const effectiveBd = bd > 0 ? bd : sr >= 88000 ? 24 : 16;
    if (effectiveBd >= 24) {
      if (sr >= 380_000) return 760;
      if (sr >= 350_000) return 750;
      if (sr >= 190_000) return 720;
      if (sr >= 170_000) return 700;
      if (sr >= 95_000) return 680;
      if (sr >= 88_000) return 660;
      if (sr >= 48_000) return 620;
      if (sr >= 44_000) return 600;
      return 600;
    }
    if (effectiveBd >= 16) {
      if (sr >= 48_000) return 420;
      if (sr >= 44_000) return 400;
      return 400;
    }
    if (effectiveBd === 1) return 800;
  }

  if (/(?<![A-Z0-9])DXD(?![A-Z0-9])/.test(upper)) return 750;
  if (/HI[\s-]*RES/.test(upper)) return 640;
  if (/(?<![A-Z0-9])MQA(?![A-Z0-9])/.test(upper)) return 620;
  if (/(?<![A-Z0-9])(?:FLAC|WAV|ALAC|APE|AIFF|AIF|WV|CD)(?![A-Z0-9])/.test(upper)) return 400;
  if (/(?<![A-Z0-9])(?:MP3|AAC|OGG|OPUS|M4A|WMA)(?![A-Z0-9])/.test(upper)) return 200;
  return 0;
}

function formatLocalAlbumSpecSummary(la: LocalAlbum): string {
  const formatted = formatAudioSpec(la.sampleRate, la.bitDepth, la.formatBadge);
  if (formatted && formatted !== 'Hi-Res') {
    return formatted;
  }
  const normalized = normalizeCardFormatSpec(la.formatBadge);
  if (normalized) {
    return normalized;
  }
  return la.formatBadge?.trim() || '未知规格';
}

function extractArtistTokens(raw: string): string[] {
  if (!raw) return [];
  const lower = raw.toLowerCase();
  const matches = lower.match(/[a-z0-9]{2,}|[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]+/g);
  if (!matches) return [];
  const tokens: string[] = [];
  for (const tok of matches) {
    if (ARTIST_STOP_TOKENS.has(tok)) continue;
    tokens.push(tok);
  }
  return tokens;
}

function hasArtistTokenOverlap(a: string, b: string): boolean {
  const tokensA = extractArtistTokens(a);
  const tokensB = extractArtistTokens(b);
  if (tokensA.length === 0 || tokensB.length === 0) return false;
  for (const ta of tokensA) {
    for (const tb of tokensB) {
      if (ta === tb) return true;
      if (ta.length >= 2 && tb.length >= 2 && (ta.includes(tb) || tb.includes(ta))) {
        return true;
      }
    }
  }
  return false;
}

function normalizePathForCompare(p?: string | null): string {
  return (p || '').trim().replace(/[\\/]+$/, '').toLowerCase();
}

function buildVersionedUpgradeDir(
  defaultDownloadDir: string,
  fallbackLocalFolderPath: string,
  artistName: string,
  albumTitle: string,
  formatSpecText: string,
): string | null {
  const trimmedDefault = (defaultDownloadDir || '').trim().replace(/[\\/]+$/, '');
  let baseDir = trimmedDefault;
  if (!baseDir && fallbackLocalFolderPath) {
    const cleanedFallback = fallbackLocalFolderPath.trim().replace(/[\\/]+$/, '');
    const lastSep = Math.max(cleanedFallback.lastIndexOf('\\'), cleanedFallback.lastIndexOf('/'));
    if (lastSep > 0) {
      baseDir = cleanedFallback.slice(0, lastSep);
    }
  }
  if (!baseDir) return null;

  const sep = baseDir.includes('/') && !baseDir.includes('\\') ? '/' : '\\';
  const cleanArtist = sanitizeWindowsName(artistName || 'Unknown Artist') || 'Unknown Artist';
  const cleanAlbum = sanitizeWindowsName(albumTitle || 'Album') || 'Album';
  const cleanSpecTag =
    sanitizeWindowsName((formatSpecText || 'Hi-Res').replace(/[/\\]+/g, '-')) || 'Hi-Res';
  const folderName =
    sanitizeWindowsName(`${cleanArtist} - ${cleanAlbum} [${cleanSpecTag}]`) ||
    `${cleanAlbum} [${cleanSpecTag}]`;

  let candidate = `${baseDir}${sep}${folderName}`;
  if (
    fallbackLocalFolderPath &&
    normalizePathForCompare(candidate) === normalizePathForCompare(fallbackLocalFolderPath)
  ) {
    candidate = `${baseDir}${sep}${folderName} (Hi-Res)`;
  }
  return candidate;
}

export const AlbumDetailModal: React.FC = () => {
  const detailOpen = useAppStore((s) => s.detailOpen);
  const detailLoading = useAppStore((s) => s.detailLoading);
  const detailError = useAppStore((s) => s.detailError);
  const preview = useAppStore((s) => s.selectedAlbumPreview);
  const detail = useAppStore((s) => s.albumDetail);
  const settings = useAppStore((s) => s.settings);
  const siteLoggedIn = useAppStore((s) => s.siteAuth.loggedIn);
  const baiduAuth = useAppStore((s) => s.baiduAuth);
  const isAudition = useAppStore((s) => s.playback.isAudition);
  const auditionIsCloudStream = useAppStore((s) => Boolean(s.playback.auditionTrack?.isCloudStream));
  const auditionFsId = useAppStore((s) => s.playback.auditionTrack?.fsId ?? null);
  const auditionUrl = useAppStore((s) => s.playback.auditionTrack?.url ?? null);
  const isPlaying = useAppStore((s) => s.playback.isPlaying);
  const dapDeviceName = useAppStore((s) => s.dapSnapshot.device?.name ?? null);
  const cloudStreamLoadingFsId = useAppStore((s) => s.cloudStreamLoadingFsId);
  const tasks = useAppStore((s) => s.tasks);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const dapSyncingKeys = useAppStore((s) => s.dapSyncingKeys);

  const closeAlbumDetail = useAppStore((s) => s.closeAlbumDetail);
  const openAlbumDetail = useAppStore((s) => s.openAlbumDetail);
  const searchCatalog = useAppStore((s) => s.searchCatalog);
  const playAudition = useAppStore((s) => s.playAudition);
  const playCloudTrack = useAppStore((s) => s.playCloudTrack);
  const playAlbum = useAppStore((s) => s.playAlbum);
  const togglePlay = useAppStore((s) => s.togglePlay);
  const enqueueDownload = useAppStore((s) => s.enqueueDownload);
  const syncAlbumToDap = useAppStore((s) => s.syncAlbumToDap);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const setFocusLibraryAlbumId = useAppStore((s) => s.setFocusLibraryAlbumId);
  const setLoginModalOpen = useAppStore((s) => s.setLoginModalOpen);
  const setBaiduWizardModalOpen = useAppStore((s) => s.setBaiduWizardModalOpen);
  const pushToast = useAppStore((s) => s.pushToast);

  const modalRef = useRef<HTMLDivElement | null>(null);

  const [selectedLinkIndex, setSelectedLinkIndex] = useState(0);
  const [unzipPassword, setUnzipPassword] = useState('');
  const [sharePwdOverride, setSharePwdOverride] = useState<string | null>(null);
  const [targetDirOverride, setTargetDirOverride] = useState<string | null>(null);
  const [customOptionsOpen, setCustomOptionsOpen] = useState(false);
  const [descExpanded, setDescExpanded] = useState(false);
  const [enqueuing, setEnqueuing] = useState(false);
  const [singleDownloadingFsId, setSingleDownloadingFsId] = useState<number | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);
  const [coverFailed, setCoverFailed] = useState(false);
  const [localBooklets, setLocalBooklets] = useState<AlbumBookletAssets | null>(null);

  // Share file tree state (Scenario A)
  const [sharePreview, setSharePreview] = useState<BaiduSharePreview | null>(null);
  const [shareLoading, setShareLoading] = useState(false);
  const [shareError, setShareError] = useState<string | null>(null);
  const [selectedFsIds, setSelectedFsIds] = useState<number[]>([]);

  // Archive tracklist filter state (Scenario B)
  const [selectedTrackNames, setSelectedTrackNames] = useState<string[]>([]);

  useEffect(() => {
    setSelectedLinkIndex(0);
    setTargetDirOverride(null);
    setSharePwdOverride(null);
    setCustomOptionsOpen(false);
    setDescExpanded(false);
    setCoverFailed(false);
    setUnzipPassword(detail?.unzipPassword || '');
    setSelectedFsIds([]);
    setSelectedTrackNames([]);
  }, [detail?.id, preview?.id]);

  useEffect(() => {
    setSharePwdOverride(null);
  }, [selectedLinkIndex]);

  const currentAlbumId = detail?.id || preview?.id || '';
  const title = detail?.title || preview?.title || '专辑详情';
  const artist = detail?.artist || preview?.artist || '';
  const formatSpec = detail?.formatSpec || preview?.formatBadge || '';
  const displayFormatSpec = useMemo(
    () => normalizeCardFormatSpec(formatSpec) || formatSpec,
    [formatSpec],
  );
  const activeLink: DownloadLink | null = detail?.downloadLinks?.[selectedLinkIndex] || null;
  const effectiveSharePwd =
    (sharePwdOverride !== null ? sharePwdOverride : activeLink?.pwd || '').trim() || null;

  const baiduReady =
    baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;

  const albumTasks = useMemo(
    () => (currentAlbumId ? tasks.filter((t) => t.albumId === currentAlbumId) : []),
    [tasks, currentAlbumId],
  );
  const primaryTask = albumTasks[0] || null;

  const matchedLocalAlbum = useMemo(() => {
    if (localAlbums.length === 0) return null;

    for (const task of albumTasks) {
      if (task.stage !== 'Completed' || !task.outputDir) continue;
      const taskDir = normalizePathForCompare(task.outputDir);
      if (!taskDir) continue;
      const byOutputDir = localAlbums.find(
        (la) => normalizePathForCompare(la.folderPath) === taskDir,
      );
      if (byOutputDir) return byOutputDir;
    }

    const rawTitleSource = detail?.title || preview?.title || '';
    const rawTitle = rawTitleSource.trim().toLowerCase();
    const normOnlineTitle = normalizeAlbumTitleForMatch(rawTitleSource);
    const onlineArtist = (detail?.artist || preview?.artist || '').trim();
    const isShortNormTitle = normOnlineTitle.length <= 5;

    const candidates: Array<{ album: LocalAlbum; artistMatch: boolean; score: number }> = [];

    for (const la of localAlbums) {
      const laTitleLower = la.title.trim().toLowerCase();
      const exactTitleMatch = rawTitle.length > 0 && laTitleLower === rawTitle;
      const artistOverlap = hasArtistTokenOverlap(onlineArtist, la.artist);

      let matched = exactTitleMatch;
      if (!matched && normOnlineTitle.length > 0) {
        const normLocalTitle = normalizeAlbumTitleForMatch(la.title);
        if (normLocalTitle.length > 0 && normLocalTitle === normOnlineTitle) {
          matched = isShortNormTitle ? artistOverlap : true;
        }
      }

      if (matched) {
        candidates.push({
          album: la,
          artistMatch: artistOverlap,
          score: computeSpecTierScore(la.formatBadge || '', la.sampleRate, la.bitDepth),
        });
      }
    }

    if (candidates.length === 0) return null;

    candidates.sort((a, b) => {
      if (a.artistMatch !== b.artistMatch) return a.artistMatch ? -1 : 1;
      if (a.score !== b.score) return b.score - a.score;
      return (b.album.addedAt || 0) - (a.album.addedAt || 0);
    });

    return candidates[0].album;
  }, [localAlbums, albumTasks, detail?.title, preview?.title, detail?.artist, preview?.artist]);

  useEffect(() => {
    const folderPath = detailOpen ? matchedLocalAlbum?.folderPath : null;
    if (!folderPath) {
      setLocalBooklets(null);
      return;
    }
    let cancelled = false;
    setLocalBooklets(null);
    tauriApi
      .libraryScanAlbumBooklets(folderPath)
      .then((assets) => {
        if (!cancelled) setLocalBooklets(assets);
      })
      .catch(() => {
        if (!cancelled) setLocalBooklets(null);
      });
    return () => {
      cancelled = true;
    };
  }, [detailOpen, matchedLocalAlbum?.folderPath]);

  const localUpgradeComparison = useMemo(() => {
    if (!matchedLocalAlbum) return null;
    const localSpecText = formatLocalAlbumSpecSummary(matchedLocalAlbum);
    const localScore = computeSpecTierScore(
      matchedLocalAlbum.formatBadge || '',
      matchedLocalAlbum.sampleRate,
      matchedLocalAlbum.bitDepth,
    );

    let onlineScore = computeSpecTierScore(formatSpec);
    if (onlineScore <= 400 && detail?.specs && detail.specs.length > 0) {
      const specHints = detail.specs
        .filter(([label]) => /格式|规格|采样|码率|音质|format|spec|sample|bit|dsd/i.test(label))
        .map(([, val]) => val)
        .filter(Boolean)
        .join(' ');
      if (specHints) {
        const combinedScore = computeSpecTierScore(`${formatSpec} ${specHints}`);
        if (combinedScore > onlineScore) {
          onlineScore = combinedScore;
        }
      }
    }

    const isUpgradeAvailable = onlineScore > localScore + 40;
    const isSameOrLower = onlineScore <= localScore + 40;
    return {
      localAlbum: matchedLocalAlbum,
      localSpecText,
      onlineScore,
      localScore,
      isUpgradeAvailable,
      isSameOrLower,
    };
  }, [matchedLocalAlbum, formatSpec, detail?.specs]);

  const loadShareFiles = useCallback(
    async (link: DownloadLink, force = false, pwdOverride?: string | null) => {
      const resolvedPwd = pwdOverride !== undefined ? pwdOverride : (link.pwd ?? null);
      const cacheKey = `${link.url}::${resolvedPwd ?? ''}`;
      if (force) {
        sharePreviewCache.delete(cacheKey);
      } else if (sharePreviewCache.has(cacheKey)) {
        setSharePreview(sharePreviewCache.get(cacheKey)!);
        setShareError(null);
        setShareLoading(false);
        return;
      }
      setShareLoading(true);
      setShareError(null);
      try {
        const res = await tauriApi.baiduListShareFiles(link.url, resolvedPwd);
        sharePreviewCache.set(cacheKey, res);
        setSharePreview(res);
        setShareError(null);
      } catch (err) {
        const parsed = parseIpcError(err);
        setSharePreview(null);
        setShareError(parsed.message);
      } finally {
        setShareLoading(false);
      }
    },
    [],
  );

  useEffect(() => {
    if (!detailOpen || detailLoading || !activeLink || !baiduReady) {
      setSharePreview(null);
      setShareError(null);
      setShareLoading(false);
      return;
    }

    const cacheKey = `${activeLink.url}::${activeLink.pwd ?? ''}`;
    setSelectedFsIds([]);

    if (sharePreviewCache.has(cacheKey)) {
      setSharePreview(sharePreviewCache.get(cacheKey)!);
      setShareError(null);
      setShareLoading(false);
      return;
    }

    let cancelled = false;
    setShareLoading(true);
    setShareError(null);
    setSharePreview(null);

    tauriApi
      .baiduListShareFiles(activeLink.url, activeLink.pwd ?? null)
      .then((res) => {
        if (cancelled) return;
        sharePreviewCache.set(cacheKey, res);
        setSharePreview(res);
        setShareError(null);
      })
      .catch((err) => {
        if (cancelled) return;
        setSharePreview(null);
        setShareError(parseIpcError(err).message);
      })
      .finally(() => {
        if (!cancelled) setShareLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [detailOpen, detailLoading, activeLink?.url, activeLink?.pwd, baiduReady]);

  const selectableFiles = useMemo(() => {
    if (!sharePreview || sharePreview.files.length === 0) return [];
    const nonDirs = sharePreview.files.filter((f) => !f.isDir);
    return nonDirs.length > 0 ? nonDirs : sharePreview.files;
  }, [sharePreview]);

  const audioFiles = useMemo(
    () => selectableFiles.filter((f) => f.isAudio && !f.isDir),
    [selectableFiles],
  );

  const isScenarioA = Boolean(
    sharePreview &&
      selectableFiles.length > 0 &&
      (sharePreview.hasDirectAudio || selectableFiles.length > 1),
  );

  const parsedTracklist = useMemo(() => extractTracklistFromDetail(detail), [detail]);

  const isScenarioB = Boolean(
    !shareLoading && !isScenarioA && activeLink && parsedTracklist.length > 0,
  );

  const selectedFsIdSet = useMemo(() => new Set(selectedFsIds), [selectedFsIds]);
  const selectedTrackNameSet = useMemo(() => new Set(selectedTrackNames), [selectedTrackNames]);

  const selectedFsBytes = useMemo(() => {
    if (selectedFsIdSet.size === 0) return 0;
    return selectableFiles.reduce(
      (sum, file) => (selectedFsIdSet.has(file.fsId) ? sum + (file.size || 0) : sum),
      0,
    );
  }, [selectableFiles, selectedFsIdSet]);

  const isPartialFsSelection =
    isScenarioA && selectedFsIdSet.size > 0 && selectedFsIdSet.size < selectableFiles.length;

  const isPartialTracklistSelection =
    isScenarioB &&
    selectedTrackNameSet.size > 0 &&
    selectedTrackNameSet.size < parsedTracklist.length;

  const cloudQueueItems = useMemo<CloudStreamQueueItem[]>(
    () =>
      audioFiles.map((f) => ({
        fsId: f.fsId,
        title: stripAudioExtension(f.filename) || f.filename,
        artist: artist || '',
        size: f.size,
      })),
    [audioFiles, artist],
  );

  const isModalBusy = enqueuing || singleDownloadingFsId !== null;

  useEffect(() => {
    if (!detailOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isModalBusy) {
          closeAlbumDetail();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [detailOpen, isModalBusy, closeAlbumDetail]);

  if (!detailOpen) return null;

  const coverSrc = resolveCoverSrc(detail?.coverUrl || preview?.coverUrl);
  const effectiveTargetDir = targetDirOverride || settings.defaultDownloadDir;
  const previewFolderName = renderFolderTemplate(settings.folderTemplate, {
    artist: artist || 'Unknown Artist',
    album: title,
    format: formatSpec || 'Hi-Res',
  });
  const autoUnzipPwd = (detail?.unzipPassword || '').trim();
  const trimmedUnzipPwd = unzipPassword.trim();
  const unzipStatusLabel = !trimmedUnzipPwd
    ? '无'
    : autoUnzipPwd && trimmedUnzipPwd === autoUnzipPwd
      ? '自动'
      : '已填';

  const isTaskRunning =
    primaryTask &&
    primaryTask.stage !== 'Completed' &&
    primaryTask.stage !== 'Failed' &&
    primaryTask.stage !== ('Cancelled' as string);
  const isAnyAlbumTaskRunning = albumTasks.some(
    (t) =>
      t.stage !== 'Completed' &&
      t.stage !== 'Failed' &&
      t.stage !== ('Cancelled' as string),
  );

  const firstCloudAudio = audioFiles[0] || null;
  const firstAudition = detail?.auditionTracks?.[0] || null;
  const hasAnyOnlinePlayback = Boolean(firstCloudAudio || firstAudition);

  const isPlayingFirstCloud = Boolean(
    firstCloudAudio &&
      isAudition &&
      auditionIsCloudStream &&
      auditionFsId === firstCloudAudio.fsId &&
      isPlaying,
  );
  const isCurrentFirstCloud = Boolean(
    firstCloudAudio &&
      isAudition &&
      auditionIsCloudStream &&
      auditionFsId === firstCloudAudio.fsId,
  );
  const isLoadingFirstCloud = Boolean(
    firstCloudAudio && cloudStreamLoadingFsId === firstCloudAudio.fsId,
  );

  const isCurrentFirstAudition = Boolean(
    !firstCloudAudio &&
      firstAudition &&
      isAudition &&
      !auditionIsCloudStream &&
      auditionUrl === firstAudition.url,
  );
  const isPlayingFirstAudition = isCurrentFirstAudition && isPlaying;
  const isPlayingHeroOnline = firstCloudAudio ? isPlayingFirstCloud : isPlayingFirstAudition;

  const handleCopy = async (value: string, fieldName: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(fieldName);
      pushToast({ tone: 'success', title: `已复制${fieldName}` });
      window.setTimeout(() => setCopiedField(null), 1600);
    } catch {
      pushToast({ tone: 'error', title: '复制失败' });
    }
  };

  const handleChooseFolder = async () => {
    const picked = await pickFolder('选择本张专辑下载与解压目录', effectiveTargetDir || undefined);
    if (picked) {
      setTargetDirOverride(picked);
    }
  };

  const handleOpenLocalBooklet = async () => {
    const firstPdf = localBooklets?.bookletPdfs?.[0];
    if (!firstPdf) return;
    try {
      await tauriApi.systemOpenFile(firstPdf.path);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '无法打开内页画册',
        description: parseIpcError(err).message,
      });
    }
  };

  const handleOpenTargetFolder = async (folderPath?: string | null) => {
    const target = (folderPath || effectiveTargetDir || '').trim();
    if (!target) {
      pushToast({
        tone: 'warning',
        title: '尚未设置保存目录',
        description: '请先点击「更改目录」选择一个本地输出文件夹',
      });
      return;
    }
    try {
      await tauriApi.systemOpenFolder(target);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '无法打开目录',
        description: parseIpcError(err).message,
      });
    }
  };

  const toggleFsSelection = (fsId: number) => {
    setSelectedFsIds((prev) =>
      prev.includes(fsId) ? prev.filter((id) => id !== fsId) : [...prev, fsId],
    );
  };

  const toggleTrackNameSelection = (trackName: string) => {
    setSelectedTrackNames((prev) =>
      prev.includes(trackName) ? prev.filter((t) => t !== trackName) : [...prev, trackName],
    );
  };

  const handlePlayCloudFile = async (file: BaiduShareFileEntry) => {
    if (!activeLink || !detail) return;
    const isSameCloud = isAudition && auditionIsCloudStream && auditionFsId === file.fsId;
    if (isSameCloud) {
      await togglePlay();
      return;
    }
    await playCloudTrack(
      {
        shareUrl: activeLink.url,
        sharePwd: effectiveSharePwd,
        fsId: file.fsId,
        title: stripAudioExtension(file.filename) || file.filename,
        artist: detail.artist || artist,
        albumTitle: detail.title || title,
        coverUrl: detail.coverUrl || preview?.coverUrl || null,
        queue: cloudQueueItems,
      },
      {
        albumId: detail.id,
        formatBadge: detail.formatSpec || preview?.formatBadge || 'Hi-Res',
        unzipPassword: unzipPassword.trim() || null,
      },
    );
  };

  const handleHeroOnlinePlay = async () => {
    if (firstCloudAudio && activeLink && detail) {
      if (isCurrentFirstCloud) {
        await togglePlay();
      } else {
        await handlePlayCloudFile(firstCloudAudio);
      }
      return;
    }
    if (firstAudition && detail) {
      if (isCurrentFirstAudition) {
        await togglePlay();
      } else {
        await playAudition({
          ...firstAudition,
          coverUrl: firstAudition.coverUrl || detail.coverUrl,
          artist: firstAudition.artist || detail.artist,
        });
      }
    }
  };

  const handleDownloadSingleFile = async (file: BaiduShareFileEntry) => {
    if (!detail || !activeLink) return;
    if (!baiduReady) {
      pushToast({
        tone: 'warning',
        title: '请先授权百度网盘',
        description: '完成授权后即可单曲直链下载',
      });
      setBaiduWizardModalOpen(true);
      return;
    }
    setSingleDownloadingFsId(file.fsId);
    try {
      const cleanName = stripAudioExtension(file.filename) || file.filename;
      await enqueueDownload({
        albumId: detail.id,
        albumTitle: `${detail.title} · ${cleanName}`,
        artist: detail.artist,
        coverUrl: detail.coverUrl,
        formatBadge: inferFormatLabel(file) || detail.formatSpec || preview?.formatBadge || 'Hi-Res',
        shareUrl: activeLink.url,
        sharePwd: effectiveSharePwd,
        unzipPassword: unzipPassword.trim() || null,
        targetDir: targetDirOverride,
        selectedFsIds: [file.fsId],
        selectedTrackNames: null,
      });
    } finally {
      setSingleDownloadingFsId(null);
    }
  };

  const handleDownloadLinks = async (
    linksToQueue: DownloadLink[],
    opts?: { applySelection?: boolean; syncToDap?: boolean; targetDirOverride?: string | null },
  ): Promise<boolean> => {
    if (!detail || linksToQueue.length === 0) return false;
    if (!baiduReady) {
      pushToast({
        tone: 'warning',
        title: '请先授权百度网盘',
        description: '完成授权后即可转存并下载',
      });
      setBaiduWizardModalOpen(true);
      return false;
    }

    const useSelection = opts?.applySelection !== false && linksToQueue.length === 1;
    const reqSelectedFsIds =
      useSelection && isPartialFsSelection ? Array.from(selectedFsIdSet) : null;
    const reqSelectedTrackNames =
      useSelection && !reqSelectedFsIds && isPartialTracklistSelection
        ? parsedTracklist.filter((name) => selectedTrackNameSet.has(name))
        : null;
    const resolvedTargetDir =
      opts && opts.targetDirOverride !== undefined ? opts.targetDirOverride : targetDirOverride;

    let anyQueued = false;
    setEnqueuing(true);
    try {
      for (const link of linksToQueue) {
        const resolvedSharePwd =
          activeLink && link.url === activeLink.url && link.label === activeLink.label
            ? effectiveSharePwd
            : (link.pwd ?? null);
        const queuedTask = await enqueueDownload({
          albumId: detail.id,
          albumTitle:
            linksToQueue.length > 1 && link.label
              ? `${detail.title} (${link.label})`
              : detail.title,
          artist: detail.artist,
          coverUrl: detail.coverUrl,
          formatBadge: detail.formatSpec || preview?.formatBadge || 'Hi-Res',
          shareUrl: link.url,
          sharePwd: resolvedSharePwd,
          unzipPassword: unzipPassword.trim() || null,
          targetDir: resolvedTargetDir,
          selectedFsIds: reqSelectedFsIds,
          selectedTrackNames: reqSelectedTrackNames,
          syncToDap: opts?.syncToDap ?? false,
        });
        if (queuedTask) anyQueued = true;
      }
    } finally {
      setEnqueuing(false);
    }
    return anyQueued;
  };

  const handleVersionedUpgradeDownload = async () => {
    if (!detail || !activeLink || !localUpgradeComparison) return;
    const versionedDir = buildVersionedUpgradeDir(
      settings.defaultDownloadDir,
      localUpgradeComparison.localAlbum.folderPath,
      artist,
      title,
      formatSpec,
    );
    if (!versionedDir) {
      setCustomOptionsOpen(true);
      pushToast({
        tone: 'warning',
        title: '请先设置保存目录',
        description: '请在下方自定义面板中选择保存目录后再下载高规格版',
      });
      return;
    }

    setTargetDirOverride(versionedDir);

    if (!baiduReady) {
      pushToast({
        tone: 'warning',
        title: '已预设独立版本目录，请先授权百度网盘',
        description: versionedDir,
      });
      setBaiduWizardModalOpen(true);
      return;
    }

    const queued = await handleDownloadLinks([activeLink], {
      targetDirOverride: versionedDir,
    });
    if (queued) {
      pushToast({
        tone: 'info',
        title: '已按独立目录开始下载高规格版',
        description: `不覆盖旧版，保存至：${versionedDir}`,
      });
    }
  };

  const handleArtistJump = () => {
    if (!artist) return;
    closeAlbumDetail();
    void searchCatalog(artist);
  };

  const primaryDownloadButtonText = enqueuing
    ? '正在提交任务...'
    : isPartialFsSelection
      ? `下载已选 ${selectedFsIdSet.size} 首 (${formatBytes(selectedFsBytes)})`
      : isPartialTracklistSelection
        ? `下载已选 ${selectedTrackNameSet.size} 首（解压筛选）`
        : detail && detail.downloadLinks.length > 1
          ? '下载当前版本'
          : '下载专辑';

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label={title}
      className="fixed inset-0 z-40 flex items-center justify-center p-4 sm:p-6 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isModalBusy) closeAlbumDetail();
      }}
    >
      <div className="relative w-full max-w-[940px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-popover overflow-hidden">
        {/* Crisp Modal Top Bar */}
        <div className="px-5 py-3 border-b border-white/[0.07] flex items-center justify-between gap-4 bg-[#121419] shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <h3 className="text-[13px] font-semibold text-[#ECEEF2] shrink-0">专辑详情</h3>
            {displayFormatSpec && (
              <span
                title={displayFormatSpec}
                className="text-[11px] text-[#9BA1AE] truncate font-mono tabular-nums"
              >
                {displayFormatSpec}
              </span>
            )}
          </div>
          <div className="flex items-center gap-2 shrink-0">
            {(detail?.detailUrl || preview?.detailUrl) && (
              <button
                type="button"
                onClick={() => void openExternalUrl(detail?.detailUrl || preview!.detailUrl)}
                className="px-2.5 py-1 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] inline-flex items-center gap-1 transition-colors"
              >
                <span>官网原页</span>
                <ExternalLink className="w-3 h-3" />
              </button>
            )}
            <button
              type="button"
              disabled={isModalBusy}
              onClick={closeAlbumDetail}
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40"
              aria-label="关闭专辑详情"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* Scrollable Content */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 sm:p-6 space-y-5">
          {/* Album Header + Primary Actions */}
          <div className="flex flex-col sm:flex-row gap-6">
            {/* Pure Square Cover Art (zero stamps over cover) */}
            <div className="relative w-44 h-44 sm:w-48 sm:h-48 rounded-xl bg-[#0C0D10] border border-white/[0.08] overflow-hidden shrink-0">
              {coverSrc && !coverFailed ? (
                <img
                  src={coverSrc}
                  alt={title}
                  onError={() => setCoverFailed(true)}
                  className="w-full h-full object-cover"
                />
              ) : (
                <VinylCoverPlaceholder className="w-full h-full" iconSize="lg" />
              )}
            </div>

            <div className="flex-1 min-w-0 flex flex-col justify-between space-y-3.5">
              <div className="space-y-2.5 min-w-0">
                <h2
                  title={title}
                  className="text-[18px] sm:text-[20px] font-semibold text-[#ECEEF2] leading-snug break-words"
                >
                  {title}
                </h2>

                <div className="flex items-center flex-wrap gap-x-2.5 gap-y-1.5 min-w-0">
                  {artist && (
                    <button
                      type="button"
                      onClick={handleArtistJump}
                      className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] text-[#ECEEF2] hover:text-[#D4A853] transition-colors max-w-full min-w-0"
                      title={`搜索「${artist}」的全部专辑`}
                    >
                      <User className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                      <span className="truncate">{artist}</span>
                    </button>
                  )}

                  {displayFormatSpec && (
                    <span className="text-[12px] font-mono font-medium tabular-nums text-[#D4A853] shrink-0">
                      {displayFormatSpec}
                    </span>
                  )}

                  {detail?.priceText && (
                    <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                      {displayFormatSpec ? `· ${detail.priceText}` : detail.priceText}
                    </span>
                  )}

                  {matchedLocalAlbum && (
                    <button
                      type="button"
                      onClick={() => {
                        void playAlbum(matchedLocalAlbum.id);
                        closeAlbumDetail();
                      }}
                      title={`本地曲库已有（${matchedLocalAlbum.trackCount} 首）· ${matchedLocalAlbum.folderPath}`}
                      className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-emerald-500/15 hover:bg-emerald-500/25 border border-emerald-500/35 text-emerald-300 text-[12px] font-medium tabular-nums transition-colors shrink-0"
                    >
                      <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                      <span>已在本地曲库 · 直接播放</span>
                    </button>
                  )}
                </div>
              </div>

              {/* Primary Action Zone */}
              {detailLoading ? (
                <div className="h-11 rounded-xl bg-[#161920] border border-white/[0.07] animate-pulse flex items-center px-4 gap-2.5 text-[13px] text-[#9BA1AE]">
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                  <span>正在获取专辑资源信息...</span>
                </div>
              ) : detail ? (
                <div className="space-y-3">
                  {/* Live inline task status if downloading */}
                  {isTaskRunning && primaryTask ? (
                    <div className="p-3.5 rounded-xl bg-[#161920] border border-[#D4A853]/30 space-y-2">
                      <div className="flex items-center justify-between gap-2 text-[12px]">
                        <span className="inline-flex items-center gap-2 text-[#D4A853] font-medium min-w-0 truncate">
                          <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                          <span
                            title={primaryTask.message || '正在处理...'}
                            className="truncate"
                          >
                            {primaryTask.message || '正在处理...'}
                          </span>
                        </span>
                        <div className="flex items-center gap-2.5 shrink-0 font-mono tabular-nums">
                          {primaryTask.speedBytesPerSec > 0 && (
                            <span className="text-[#ECEEF2] font-medium">
                              {formatSpeed(primaryTask.speedBytesPerSec)}
                            </span>
                          )}
                          <span className="text-[#D4A853] font-medium">
                            {Math.round(primaryTask.progress)}%
                          </span>
                          <button
                            type="button"
                            onClick={() => {
                              closeAlbumDetail();
                              setWorkspace('downloads');
                            }}
                            className="inline-flex items-center gap-1 text-[12px] text-[#D4A853] hover:underline font-sans"
                          >
                            <span>查看队列</span>
                            <ArrowRight className="w-3 h-3" />
                          </button>
                        </div>
                      </div>
                      <div className="h-1.5 w-full rounded-full bg-white/[0.08] overflow-hidden">
                        <div
                          className="h-full rounded-full bg-[#D4A853] transition-all duration-300"
                          style={{ width: `${Math.max(4, Math.round(primaryTask.progress))}%` }}
                        />
                      </div>
                    </div>
                  ) : null}

                  {/* Local Library Edition Comparison Banner */}
                  {!isAnyAlbumTaskRunning && localUpgradeComparison ? (
                    localUpgradeComparison.isUpgradeAvailable ? (
                      <div className="rounded-xl border border-[#D4A853]/30 bg-[#D4A853]/[0.07] px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
                        <div className="flex items-start gap-2 min-w-0">
                          <ArrowUpRight className="w-4 h-4 text-[#D4A853] shrink-0 mt-0.5" />
                          <p className="text-[12px] text-[#ECEEF2] leading-relaxed min-w-0">
                            本地已有版本：
                            <span className="font-mono tabular-nums text-[#D4D8E0]">
                              {localUpgradeComparison.localSpecText}
                            </span>
                            {' · '}
                            在线规格：
                            <span className="font-mono tabular-nums font-medium text-[#D4A853]">
                              {displayFormatSpec || '高规格版本'}
                            </span>
                            <span className="text-[#9BA1AE]">
                              （独立目录保存，不覆盖现有版本）
                            </span>
                          </p>
                        </div>
                        {activeLink && (
                          <button
                            type="button"
                            onClick={() => void handleVersionedUpgradeDownload()}
                            disabled={enqueuing}
                            className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 whitespace-nowrap transition-colors disabled:opacity-50"
                          >
                            {enqueuing ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                              <Download className="w-3.5 h-3.5 stroke-[2.2]" />
                            )}
                            <span>{enqueuing ? '提交中...' : '下载高规格版'}</span>
                          </button>
                        )}
                      </div>
                    ) : localUpgradeComparison.isSameOrLower ? (
                      <div className="rounded-xl border border-emerald-500/25 bg-emerald-500/[0.06] px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
                        <div className="flex items-center gap-2 min-w-0">
                          <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0" />
                          <p className="text-[12px] text-emerald-200/95 leading-relaxed min-w-0">
                            本地曲库已收录同规格或更高规格版本（
                            <span className="font-mono tabular-nums text-emerald-300 font-medium">
                              {localUpgradeComparison.localSpecText}
                            </span>
                            ）
                          </p>
                        </div>
                        <button
                          type="button"
                          onClick={() => {
                            setFocusLibraryAlbumId(localUpgradeComparison.localAlbum.id);
                            setWorkspace('library');
                            closeAlbumDetail();
                          }}
                          className="px-3 py-1.5 rounded-lg bg-emerald-500/15 hover:bg-emerald-500/25 border border-emerald-500/30 text-emerald-300 text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 whitespace-nowrap transition-colors"
                        >
                          <FolderOpen className="w-3.5 h-3.5" />
                          <span>定位本地专辑</span>
                        </button>
                      </div>
                    ) : null
                  ) : null}

                  {/* Multi-volume / version switcher pills */}
                  {detail.downloadLinks.length > 1 && (
                    <div className="flex items-center gap-1.5 flex-wrap">
                      {detail.downloadLinks.map((link, idx) => (
                        <button
                          key={`${link.url}-${idx}`}
                          type="button"
                          title={link.label || `资源 ${idx + 1}`}
                          onClick={() => setSelectedLinkIndex(idx)}
                          className={`px-2.5 py-1 rounded-lg text-[12px] font-medium tabular-nums border transition-colors max-w-[220px] truncate ${
                            idx === selectedLinkIndex
                              ? 'bg-[#D4A853]/12 border-[#D4A853]/30 text-[#D4A853]'
                              : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          {link.label || `资源 ${idx + 1}`}
                        </button>
                      ))}
                    </div>
                  )}

                  {/* Primary Action Buttons */}
                  {matchedLocalAlbum ? (
                    <div className="flex items-center flex-wrap gap-2">
                      <button
                        type="button"
                        onClick={() => {
                          void playAlbum(matchedLocalAlbum.id);
                          closeAlbumDetail();
                        }}
                        className="px-4 py-2 rounded-lg bg-emerald-500 hover:bg-emerald-400 text-[#0B120E] font-medium text-[13px] inline-flex items-center gap-2 transition-colors"
                      >
                        <Play className="w-3.5 h-3.5 fill-current" />
                        <span>立即播放</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => void syncAlbumToDap(matchedLocalAlbum.id)}
                        disabled={Boolean(dapSyncingKeys[`album:${matchedLocalAlbum.id}`])}
                        title={
                          dapDeviceName ? `同步本专辑到 ${dapDeviceName}` : '同步本专辑到随身播放器'
                        }
                        className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-60"
                      >
                        {dapSyncingKeys[`album:${matchedLocalAlbum.id}`] ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                        ) : (
                          <Smartphone className="w-3.5 h-3.5 text-emerald-400" />
                        )}
                        <span className="truncate max-w-[160px]">
                          {dapSyncingKeys[`album:${matchedLocalAlbum.id}`]
                            ? '同步中...'
                            : dapDeviceName
                              ? `同步到 ${dapDeviceName}`
                              : '同步到播放器'}
                        </span>
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleOpenTargetFolder(matchedLocalAlbum.folderPath)}
                        className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                      >
                        <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>打开目录</span>
                      </button>
                      {(localBooklets?.bookletPdfs.length ?? 0) > 0 && (
                        <button
                          type="button"
                          onClick={() => void handleOpenLocalBooklet()}
                          title={localBooklets?.bookletPdfs[0]?.fileName || '打开内页画册'}
                          className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                        >
                          <BookOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                          <span>打开内页画册</span>
                        </button>
                      )}
                      {activeLink && (
                        <button
                          type="button"
                          onClick={() => void handleDownloadLinks([activeLink])}
                          disabled={enqueuing}
                          className="px-3.5 py-2 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/25 text-[#D4A853] text-[12px] font-medium tabular-nums inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                        >
                          {enqueuing ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin" />
                          ) : (
                            <Download className="w-3.5 h-3.5" />
                          )}
                          <span>
                            {enqueuing
                              ? '提交中...'
                              : isPartialFsSelection
                                ? `下载已选 ${selectedFsIdSet.size} 首`
                                : isPartialTracklistSelection
                                  ? `下载已选 ${selectedTrackNameSet.size} 首`
                                  : '重新下载'}
                          </span>
                        </button>
                      )}
                      {hasAnyOnlinePlayback && (
                        <button
                          type="button"
                          onClick={() => void handleHeroOnlinePlay()}
                          disabled={isLoadingFirstCloud}
                          className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-60"
                        >
                          {isLoadingFirstCloud ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : isPlayingHeroOnline ? (
                            <Pause className="w-3.5 h-3.5 text-[#D4A853] fill-current" />
                          ) : (
                            <Play className="w-3.5 h-3.5 text-[#D4A853] fill-current" />
                          )}
                          <span>
                            {isLoadingFirstCloud
                              ? '缓冲中...'
                              : isPlayingHeroOnline
                                ? '暂停播放'
                                : '在线播放'}
                          </span>
                        </button>
                      )}
                    </div>
                  ) : detail.downloadLinks.length > 0 && activeLink ? (
                    <div className="flex items-center flex-wrap gap-2">
                      <button
                        type="button"
                        onClick={() => void handleDownloadLinks([activeLink])}
                        disabled={enqueuing}
                        className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium tabular-nums text-[13px] inline-flex items-center gap-2 transition-colors disabled:opacity-50"
                      >
                        {enqueuing ? (
                          <Loader2 className="w-4 h-4 animate-spin" />
                        ) : (
                          <Download className="w-4 h-4 stroke-[2.2]" />
                        )}
                        <span>{primaryDownloadButtonText}</span>
                      </button>

                      {/* Companion Download & Sync to Portable Player */}
                      <button
                        type="button"
                        onClick={() => void handleDownloadLinks([activeLink], { syncToDap: true })}
                        disabled={enqueuing}
                        title={`下载解压完成后自动同步到${dapDeviceName || '播放器'}`}
                        className="px-3.5 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                      >
                        {enqueuing ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin text-emerald-400" />
                        ) : (
                          <Smartphone className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                        )}
                        <span className="truncate max-w-[180px]">
                          {dapDeviceName
                            ? `下载并同步到 ${dapDeviceName}`
                            : '下载并同步到播放器'}
                        </span>
                      </button>

                      {/* Online Play Button */}
                      {(hasAnyOnlinePlayback || (shareLoading && baiduReady)) && (
                        <button
                          type="button"
                          onClick={() => void handleHeroOnlinePlay()}
                          disabled={isLoadingFirstCloud || (!hasAnyOnlinePlayback && shareLoading)}
                          title={
                            firstCloudAudio
                              ? `云端在线播放：${stripAudioExtension(firstCloudAudio.filename)}`
                              : '在线播放试听音源'
                          }
                          className={`px-3.5 py-2 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-60 ${
                            isPlayingHeroOnline
                              ? 'bg-[#D4A853]/12 border-[#D4A853]/30 text-[#D4A853]'
                              : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-[#ECEEF2]'
                          }`}
                        >
                          {isLoadingFirstCloud || (!hasAnyOnlinePlayback && shareLoading) ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : isPlayingHeroOnline ? (
                            <Pause className="w-3.5 h-3.5 fill-current text-[#D4A853]" />
                          ) : (
                            <Play className="w-3.5 h-3.5 fill-current text-[#D4A853]" />
                          )}
                          <span>
                            {isLoadingFirstCloud
                              ? '加载流中...'
                              : !hasAnyOnlinePlayback && shareLoading
                                ? '探测音源...'
                                : isPlayingHeroOnline
                                  ? '暂停播放'
                                  : firstCloudAudio
                                    ? '在线播放'
                                    : '在线试听'}
                          </span>
                        </button>
                      )}

                      {detail.downloadLinks.length > 1 && (
                        <button
                          type="button"
                          onClick={() =>
                            void handleDownloadLinks(detail.downloadLinks, {
                              applySelection: false,
                            })
                          }
                          disabled={enqueuing}
                          className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                        >
                          <Download className="w-3.5 h-3.5 text-[#D4A853]" />
                          <span className="tabular-nums">下载全部 ({detail.downloadLinks.length})</span>
                        </button>
                      )}
                    </div>
                  ) : (
                    <div className="space-y-2.5">
                      <div className="p-3 rounded-lg bg-[#161920] border border-white/[0.07] text-[12px] text-[#9BA1AE] flex items-center gap-2.5">
                        <ShieldAlert className="w-4 h-4 text-amber-400 shrink-0" />
                        <span>当前页面未检测到百度网盘链接（可能需对应会员权限或仅供在线试听）</span>
                      </div>
                      {firstAudition && (
                        <button
                          type="button"
                          onClick={() => void handleHeroOnlinePlay()}
                          className="px-4 py-2 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/25 text-[#D4A853] text-[13px] font-medium inline-flex items-center gap-2 transition-colors"
                        >
                          {isPlayingFirstAudition ? (
                            <Pause className="w-3.5 h-3.5 fill-current" />
                          ) : (
                            <Play className="w-3.5 h-3.5 fill-current" />
                          )}
                          <span>{isPlayingFirstAudition ? '暂停试听' : '在线试听'}</span>
                        </button>
                      )}
                    </div>
                  )}

                  {/* Single-Line Compact Path / Extraction Code / Unzip Password Summary Bar */}
                  {detail.downloadLinks.length > 0 && (
                    <div className="rounded-lg bg-[#161920] border border-white/[0.07] px-3 py-1.5 flex items-center justify-between gap-2.5 text-[12px] text-[#9BA1AE]">
                      <div className="min-w-0 flex-1 flex items-center gap-1.5 overflow-hidden">
                        <FolderOpen className="w-3.5 h-3.5 text-[#636978] shrink-0" />
                        <span className="shrink-0 whitespace-nowrap text-[#636978]">保存至:</span>
                        <span
                          title={`${effectiveTargetDir || '默认曲库目录'}\\${previewFolderName}`}
                          className={`font-mono truncate min-w-0 ${
                            targetDirOverride ? 'text-[#D4A853]' : 'text-[#D4D8E0]'
                          }`}
                        >
                          {effectiveTargetDir || '默认曲库目录'}
                        </span>
                        <span className="text-[#4B5160] shrink-0">·</span>
                        <span className="shrink-0 whitespace-nowrap text-[#636978]">
                          提取码:{' '}
                          <span className="font-mono text-[#D4A853]">
                            {effectiveSharePwd || '免提取码'}
                          </span>
                        </span>
                        <span className="text-[#4B5160] shrink-0">·</span>
                        <span className="shrink-0 whitespace-nowrap text-[#636978]">
                          解压密码:{' '}
                          <span
                            title={trimmedUnzipPwd ? `当前密码: ${trimmedUnzipPwd}` : '无解压密码'}
                            className={
                              unzipStatusLabel === '无'
                                ? 'text-[#636978]'
                                : unzipStatusLabel === '自动'
                                  ? 'text-emerald-400'
                                  : 'text-[#D4A853]'
                            }
                          >
                            {unzipStatusLabel}
                          </span>
                        </span>
                      </div>

                      <button
                        type="button"
                        onClick={() => setCustomOptionsOpen((v) => !v)}
                        className={`px-2 py-0.5 rounded-md text-[11px] font-medium inline-flex items-center gap-1 shrink-0 whitespace-nowrap transition-colors ${
                          customOptionsOpen
                            ? 'bg-[#D4A853]/15 border border-[#D4A853]/30 text-[#D4A853]'
                            : 'bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2]'
                        }`}
                      >
                        <Settings2 className="w-3 h-3 text-[#D4A853]" />
                        <span>{customOptionsOpen ? '收起' : '自定义'}</span>
                      </button>
                    </div>
                  )}
                </div>
              ) : null}
            </div>
          </div>

          {/* Collapsible Target Directory, Extraction Code & Unzip Password Override Panel */}
          {!detailLoading && detail && detail.downloadLinks.length > 0 && customOptionsOpen && (
            <section className="rounded-xl bg-[#161920] border border-white/[0.07] divide-y divide-white/[0.06] overflow-hidden">
              <div className="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
                <div className="min-w-0 flex items-start gap-2.5">
                  <FolderOpen className="w-4 h-4 text-[#D4A853] shrink-0 mt-0.5" />
                  <div className="min-w-0 space-y-0.5">
                    <span className="block text-[11px] text-[#636978]">
                      保存目录{targetDirOverride ? '（本次自定义）' : '（默认曲库目录）'}
                    </span>
                    <p
                      title={`${effectiveTargetDir || '默认曲库目录'}\\${previewFolderName}`}
                      className="text-[12px] font-mono text-[#ECEEF2] truncate"
                    >
                      {effectiveTargetDir || '默认曲库目录'}
                    </p>
                    <p
                      title={previewFolderName}
                      className="text-[11px] text-[#636978] truncate"
                    >
                      子目录模板：<span className="font-mono text-[#9BA1AE]">{previewFolderName}</span>
                    </p>
                  </div>
                </div>

                <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
                  {targetDirOverride && (
                    <button
                      type="button"
                      onClick={() => setTargetDirOverride(null)}
                      className="px-2 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[11px] transition-colors"
                    >
                      恢复默认
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void handleChooseFolder()}
                    className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1 transition-colors"
                  >
                    <FolderCog className="w-3.5 h-3.5 text-[#D4A853]" />
                    <span>更改目录</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleOpenTargetFolder()}
                    className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1 transition-colors"
                  >
                    <FolderOpen className="w-3.5 h-3.5 text-[#9BA1AE]" />
                    <span>打开目录</span>
                  </button>
                </div>
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 divide-y md:divide-y-0 md:divide-x divide-white/[0.06]">
                <div className="p-3.5 space-y-1.5">
                  <div className="flex items-center justify-between gap-2 text-[11px] text-[#636978]">
                    <span>百度网盘提取码（可手动修改）</span>
                    <div className="flex items-center gap-2 shrink-0">
                      {sharePwdOverride !== null && (
                        <button
                          type="button"
                          onClick={() => {
                            setSharePwdOverride(null);
                            if (baiduReady && activeLink) {
                              void loadShareFiles(activeLink, false, activeLink.pwd ?? null);
                            }
                          }}
                          className="text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                        >
                          恢复默认
                        </button>
                      )}
                      {effectiveSharePwd && (
                        <button
                          type="button"
                          onClick={() => void handleCopy(effectiveSharePwd, '提取码')}
                          className="text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                        >
                          {copiedField === '提取码' ? (
                            <Check className="w-3 h-3 text-emerald-400" />
                          ) : (
                            <Copy className="w-3 h-3" />
                          )}
                          <span>复制</span>
                        </button>
                      )}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <input
                      type="text"
                      value={sharePwdOverride !== null ? sharePwdOverride : activeLink?.pwd || ''}
                      onChange={(e) => setSharePwdOverride(e.target.value)}
                      placeholder="无 / 免提取码请留空"
                      className="flex-1 min-w-0 px-2.5 py-1 rounded-md bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono text-[#D4A853]"
                    />
                    {baiduReady && activeLink && sharePwdOverride !== null && (
                      <button
                        type="button"
                        onClick={() => void loadShareFiles(activeLink, true, effectiveSharePwd)}
                        title="使用新提取码重新读取网盘文件列表"
                        className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[11px] inline-flex items-center gap-1 shrink-0 transition-colors"
                      >
                        <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                        <span>应用</span>
                      </button>
                    )}
                  </div>
                </div>

                <div className="p-3.5 space-y-1.5">
                  <div className="flex items-center justify-between gap-2 text-[11px] text-[#636978]">
                    <span className="inline-flex items-center gap-1">
                      <KeyRound className="w-3 h-3 text-[#D4A853]" />
                      <span>解压密码（可手动修改）</span>
                    </span>
                    <div className="flex items-center gap-2 shrink-0">
                      {autoUnzipPwd && unzipPassword !== autoUnzipPwd && (
                        <button
                          type="button"
                          onClick={() => setUnzipPassword(autoUnzipPwd)}
                          className="text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                        >
                          恢复自动
                        </button>
                      )}
                      {unzipPassword && (
                        <button
                          type="button"
                          onClick={() => void handleCopy(unzipPassword, '解压密码')}
                          className="text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                        >
                          {copiedField === '解压密码' ? (
                            <Check className="w-3 h-3 text-emerald-400" />
                          ) : (
                            <Copy className="w-3 h-3" />
                          )}
                          <span>复制</span>
                        </button>
                      )}
                    </div>
                  </div>
                  <input
                    type="text"
                    value={unzipPassword}
                    onChange={(e) => setUnzipPassword(e.target.value)}
                    placeholder="无解压密码请留空"
                    className="w-full px-2.5 py-1 rounded-md bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono text-[#ECEEF2]"
                  />
                </div>
              </div>
            </section>
          )}

          {/* Error Banner */}
          {detailError && !detailLoading && (
            <div className="p-4 rounded-xl bg-rose-500/10 border border-rose-500/30 flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-start gap-2.5 text-rose-200 text-[13px] min-w-0 flex-1">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <span className="break-words">{detailError}</span>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                {(!siteLoggedIn || /登录|会员|401|403/i.test(detailError)) && (
                  <button
                    type="button"
                    onClick={() => setLoginModalOpen(true)}
                    className="px-3 py-1.5 rounded-lg bg-[#D4A853]/15 hover:bg-[#D4A853]/25 border border-[#D4A853]/35 text-[#D4A853] text-[12px] font-medium transition-colors"
                  >
                    登录官网账号
                  </button>
                )}
                {preview && (
                  <button
                    type="button"
                    onClick={() => void openAlbumDetail(preview)}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 shrink-0 transition-colors"
                  >
                    <RefreshCw className="w-3.5 h-3.5" />
                    <span>重试</span>
                  </button>
                )}
              </div>
            </div>
          )}

          {/* Netdisk Real File Tree & Partial Download / Cloud Play */}
          {!detailLoading && detail && activeLink && (
            <>
              {!baiduReady ? (
                <section className="rounded-xl bg-[#161920] border border-white/[0.08] px-4 py-3 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
                  <div className="flex items-center gap-2.5 text-[13px] text-[#9BA1AE]">
                    <Cloud className="w-4 h-4 text-[#D4A853] shrink-0" />
                    <span>授权百度网盘后，可预览网盘文件列表、按曲目勾选下载及云端播放</span>
                  </div>
                  <button
                    type="button"
                    onClick={() => setBaiduWizardModalOpen(true)}
                    className="px-3.5 py-1.5 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/25 text-[#D4A853] text-[12px] font-medium shrink-0 transition-colors"
                  >
                    授权百度网盘
                  </button>
                </section>
              ) : shareLoading ? (
                <section className="rounded-xl bg-[#161920] border border-white/[0.07] p-4 space-y-3">
                  <div className="flex items-center gap-2 text-[13px] font-medium text-[#9BA1AE]">
                    <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                    <span>正在读取网盘文件列表...</span>
                  </div>
                  <div className="space-y-2 animate-pulse">
                    <div className="h-9 rounded-lg bg-white/[0.04]" />
                    <div className="h-9 rounded-lg bg-white/[0.04]" />
                    <div className="h-9 rounded-lg bg-white/[0.03]" />
                  </div>
                </section>
              ) : shareError ? (
                <section className="rounded-xl bg-[#161920] border border-amber-500/25 px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                  <div className="flex items-center gap-2.5 text-[12px] text-amber-200/90 min-w-0 flex-1">
                    <AlertCircle className="w-4 h-4 text-amber-400 shrink-0" />
                    <span title={shareError} className="truncate">
                      未能读取网盘文件列表：{shareError}（仍可直接点击上方按钮下载整包）
                    </span>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    <button
                      type="button"
                      onClick={() => setBaiduWizardModalOpen(true)}
                      className="px-2.5 py-1.5 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[#D4A853] text-[12px] font-medium transition-colors"
                    >
                      去设置授权
                    </button>
                    <button
                      type="button"
                      onClick={() => void loadShareFiles(activeLink, true, effectiveSharePwd)}
                      className="px-3 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.1] text-[#ECEEF2] text-[12px] inline-flex items-center gap-1.5 transition-colors"
                    >
                      <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                      <span>重试</span>
                    </button>
                  </div>
                </section>
              ) : isScenarioA && sharePreview ? (
                <section className="rounded-xl bg-[#161920] border border-white/[0.08] overflow-hidden">
                  <div className="px-4 py-3 border-b border-white/[0.07] bg-[#121419] flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
                    <div className="flex items-center gap-2 flex-wrap">
                      <ListChecks className="w-4 h-4 text-[#D4A853] shrink-0" />
                      <h3 className="text-[13px] font-semibold text-[#ECEEF2]">网盘文件列表</h3>
                      <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        {sharePreview.audioCount > 0
                          ? `${sharePreview.audioCount} 首音频`
                          : `${selectableFiles.length} 个文件`}{' '}
                        · 共 {formatBytes(sharePreview.totalBytes)}
                      </span>
                    </div>

                    <div className="flex items-center gap-1.5 flex-wrap">
                      <button
                        type="button"
                        onClick={() => setSelectedFsIds(selectableFiles.map((f) => f.fsId))}
                        className="px-2 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-[11px] text-[#ECEEF2] transition-colors"
                      >
                        全选
                      </button>
                      {audioFiles.length > 0 && audioFiles.length < selectableFiles.length && (
                        <button
                          type="button"
                          onClick={() => setSelectedFsIds(audioFiles.map((f) => f.fsId))}
                          className="px-2 py-1 rounded-md bg-[#D4A853]/12 hover:bg-[#D4A853]/20 text-[11px] text-[#D4A853] border border-[#D4A853]/25 transition-colors tabular-nums"
                        >
                          仅选音频 ({audioFiles.length})
                        </button>
                      )}
                      {selectedFsIds.length > 0 && (
                        <button
                          type="button"
                          onClick={() => setSelectedFsIds([])}
                          className="px-2 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[11px] text-[#9BA1AE] transition-colors"
                        >
                          清空
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => void loadShareFiles(activeLink, true, effectiveSharePwd)}
                        title="刷新网盘文件列表"
                        className="p-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                      >
                        <RefreshCw className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>

                  {/* Selection Summary Sub-bar */}
                  <div className="px-4 py-2 border-b border-white/[0.06] bg-[#0C0D10]/60 flex items-center justify-between gap-2 text-[12px]">
                    <span className="font-mono tabular-nums text-[#9BA1AE]">
                      已选{' '}
                      <span className="text-[#D4A853] font-medium">
                        {selectedFsIdSet.size} / {selectableFiles.length}
                      </span>{' '}
                      项 · {formatBytes(selectedFsBytes)}
                    </span>
                    <span className="text-[11px] text-[#636978] hidden sm:inline">
                      {isPartialFsSelection
                        ? '分曲模式：仅转存并下载所选文件'
                        : '勾选部分曲目可按需下载；未选或全选下载整张专辑'}
                    </span>
                  </div>

                  {/* File Rows */}
                  <div className="max-h-[300px] overflow-y-auto divide-y divide-white/[0.05]">
                    {selectableFiles.map((file, idx) => {
                      const checked = selectedFsIdSet.has(file.fsId);
                      const fmt = inferFormatLabel(file);
                      const isThisCloudPlaying =
                        isAudition && auditionIsCloudStream && auditionFsId === file.fsId;
                      const isThisActivePlaying = isThisCloudPlaying && isPlaying;
                      const isThisCloudLoading = cloudStreamLoadingFsId === file.fsId;
                      const isThisSingleDownloading = singleDownloadingFsId === file.fsId;

                      return (
                        <div
                          key={`${file.fsId}-${idx}`}
                          className={`px-4 py-2.5 flex items-center justify-between gap-3 transition-colors ${
                            isThisCloudPlaying
                              ? 'bg-[#D4A853]/12'
                              : checked
                                ? 'bg-[#D4A853]/[0.06]'
                                : 'hover:bg-white/[0.03]'
                          }`}
                        >
                          <button
                            type="button"
                            onClick={() => toggleFsSelection(file.fsId)}
                            className="flex items-center gap-3 min-w-0 flex-1 text-left"
                          >
                            {checked ? (
                              <CheckSquare className="w-4 h-4 text-[#D4A853] shrink-0" />
                            ) : (
                              <Square className="w-4 h-4 text-[#4B5160] hover:text-[#9BA1AE] shrink-0" />
                            )}

                            <span className="w-5 text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0">
                              {String(idx + 1).padStart(2, '0')}
                            </span>

                            {file.isAudio ? (
                              <FileAudio
                                className={`w-4 h-4 shrink-0 ${
                                  isThisCloudPlaying ? 'text-[#D4A853]' : 'text-[#9BA1AE]'
                                }`}
                              />
                            ) : file.isArchive ? (
                              <FileArchive className="w-4 h-4 text-amber-400/80 shrink-0" />
                            ) : (
                              <FileText className="w-4 h-4 text-[#636978] shrink-0" />
                            )}

                            <div className="min-w-0 flex-1">
                              <p
                                title={file.path || file.filename}
                                className={`text-[13px] font-medium truncate ${
                                  isThisCloudPlaying
                                    ? 'text-[#D4A853]'
                                    : checked
                                      ? 'text-[#ECEEF2]'
                                      : 'text-[#D4D8E0]'
                                }`}
                              >
                                {file.filename}
                              </p>
                            </div>
                          </button>

                          <div className="flex items-center gap-2 shrink-0">
                            <span className="font-mono text-[11px] tabular-nums text-[#9BA1AE]">
                              {fmt} · {formatBytes(file.size)}
                            </span>

                            {file.isAudio && !file.isDir && (
                              <div className="flex items-center gap-1.5 pl-1">
                                <button
                                  type="button"
                                  onClick={() => void handlePlayCloudFile(file)}
                                  disabled={isThisCloudLoading}
                                  title={isThisActivePlaying ? '暂停播放' : '在线播放该曲目'}
                                  className={`px-2.5 py-1 rounded-md text-[11px] font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-60 ${
                                    isThisActivePlaying
                                      ? 'bg-[#D4A853] text-[#111215]'
                                      : isThisCloudPlaying
                                        ? 'bg-[#D4A853]/15 border border-[#D4A853]/30 text-[#D4A853]'
                                        : 'bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[#ECEEF2]'
                                  }`}
                                >
                                  {isThisCloudLoading ? (
                                    <Loader2 className="w-3 h-3 animate-spin" />
                                  ) : isThisActivePlaying ? (
                                    <>
                                      <AudioLines className="w-3 h-3" />
                                      <Pause className="w-3 h-3 fill-current" />
                                    </>
                                  ) : (
                                    <Play className="w-3 h-3 fill-current" />
                                  )}
                                  <span>
                                    {isThisCloudLoading
                                      ? '缓冲'
                                      : isThisActivePlaying
                                        ? '播放中'
                                        : '播放'}
                                  </span>
                                </button>

                                <button
                                  type="button"
                                  onClick={() => void handleDownloadSingleFile(file)}
                                  disabled={isThisSingleDownloading}
                                  title="下载此单曲"
                                  className="px-2 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[11px] inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                                >
                                  {isThisSingleDownloading ? (
                                    <Loader2 className="w-3 h-3 animate-spin" />
                                  ) : (
                                    <Download className="w-3 h-3" />
                                  )}
                                  <span>下载</span>
                                </button>
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </section>
              ) : isScenarioB ? (
                <section className="rounded-xl bg-[#161920] border border-white/[0.08] overflow-hidden">
                  <div className="px-4 py-3 border-b border-white/[0.07] bg-[#121419] flex flex-col sm:flex-row sm:items-center justify-between gap-2">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Music2 className="w-4 h-4 text-[#D4A853] shrink-0" />
                      <h3 className="text-[13px] font-semibold text-[#ECEEF2]">曲目单筛选</h3>
                      <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        整包压缩 · {parsedTracklist.length} 首
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] mr-1">
                        已选{' '}
                        <span className="text-[#D4A853] font-medium">
                          {selectedTrackNameSet.size} / {parsedTracklist.length}
                        </span>{' '}
                        首
                      </span>
                      <button
                        type="button"
                        onClick={() => setSelectedTrackNames([...parsedTracklist])}
                        className="px-2 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-[11px] text-[#ECEEF2] transition-colors"
                      >
                        全选
                      </button>
                      {selectedTrackNames.length > 0 && (
                        <button
                          type="button"
                          onClick={() => setSelectedTrackNames([])}
                          className="px-2 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[11px] text-[#9BA1AE] transition-colors"
                        >
                          清空
                        </button>
                      )}
                    </div>
                  </div>

                  <div className="px-4 py-2 border-b border-white/[0.06] bg-amber-500/[0.06] flex items-center gap-2 text-[12px] text-amber-200/90">
                    <FileArchive className="w-3.5 h-3.5 text-amber-400 shrink-0" />
                    <span>该资源为整包压缩文件，勾选单曲后将在解压阶段仅保留所选曲目</span>
                  </div>

                  <div className="max-h-[260px] overflow-y-auto divide-y divide-white/[0.05]">
                    {parsedTracklist.map((trackName, idx) => {
                      const checked = selectedTrackNameSet.has(trackName);
                      return (
                        <button
                          key={`${trackName}-${idx}`}
                          type="button"
                          onClick={() => toggleTrackNameSelection(trackName)}
                          className={`w-full px-4 py-2 flex items-center gap-3 text-left transition-colors ${
                            checked ? 'bg-[#D4A853]/[0.07]' : 'hover:bg-white/[0.03]'
                          }`}
                        >
                          {checked ? (
                            <CheckSquare className="w-4 h-4 text-[#D4A853] shrink-0" />
                          ) : (
                            <Square className="w-4 h-4 text-[#4B5160] shrink-0" />
                          )}
                          <span className="w-5 text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0">
                            {String(idx + 1).padStart(2, '0')}
                          </span>
                          <span
                            title={trackName}
                            className={`text-[13px] truncate ${
                              checked ? 'text-[#ECEEF2] font-medium' : 'text-[#9BA1AE]'
                            }`}
                          >
                            {trackName}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </section>
              ) : null}
            </>
          )}

          {/* Flat Technical Specs Grid */}
          {!detailLoading && detail?.specs && detail.specs.length > 0 && (
            <div className="rounded-xl bg-[#161920]/70 border border-white/[0.06] px-4 py-3 grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-x-4 gap-y-2.5">
              {detail.specs.map(([label, val], idx) => (
                <div key={`${label}-${idx}`} className="min-w-0">
                  <span title={label} className="block text-[11px] text-[#636978] truncate">
                    {label}
                  </span>
                  <span
                    title={val}
                    className="block text-[12px] font-medium text-[#ECEEF2] font-mono tabular-nums truncate mt-0.5"
                  >
                    {val || '-'}
                  </span>
                </div>
              ))}
            </div>
          )}

          {/* Official Site Online Audition Tracklist */}
          {!detailLoading && detail && detail.auditionTracks.length > 0 && (
            <section className="rounded-xl bg-[#161920] border border-white/[0.07] overflow-hidden">
              <div className="px-4 py-2.5 border-b border-white/[0.07] flex items-center justify-between">
                <div className="flex items-center gap-2">
                  <Headphones className="w-4 h-4 text-[#D4A853]" />
                  <h3 className="text-[13px] font-semibold text-[#ECEEF2]">在线试听曲目</h3>
                  <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                    {detail.auditionTracks.length} 首
                  </span>
                </div>
              </div>
              <div className="divide-y divide-white/[0.05]">
                {detail.auditionTracks.map((track, idx) => {
                  const isThisTrack =
                    isAudition && !auditionIsCloudStream && auditionUrl === track.url;
                  const isPlayingThis = isThisTrack && isPlaying;
                  const auditionDisplayTitle = track.title || `试听曲目 ${idx + 1}`;
                  return (
                    <div
                      key={`${track.url}-${idx}`}
                      className={`px-4 py-2 flex items-center justify-between gap-3 transition-colors ${
                        isThisTrack ? 'bg-[#D4A853]/10' : 'hover:bg-white/[0.03]'
                      }`}
                    >
                      <div className="flex items-center gap-3 min-w-0">
                        <button
                          type="button"
                          onClick={() => {
                            if (isThisTrack) {
                              void togglePlay();
                            } else {
                              void playAudition({
                                ...track,
                                coverUrl: track.coverUrl || detail.coverUrl,
                                artist: track.artist || detail.artist,
                              });
                            }
                          }}
                          className={`w-7 h-7 rounded-full flex items-center justify-center shrink-0 transition-colors ${
                            isThisTrack
                              ? 'bg-[#D4A853] text-[#111215]'
                              : 'bg-white/[0.06] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215]'
                          }`}
                          aria-label={isPlayingThis ? '暂停试听' : '播放试听'}
                        >
                          {isPlayingThis ? (
                            <Pause className="w-3 h-3 fill-current" />
                          ) : (
                            <Play className="w-3 h-3 fill-current ml-0.5" />
                          )}
                        </button>
                        <p
                          title={auditionDisplayTitle}
                          className={`text-[13px] font-medium tabular-nums truncate ${
                            isThisTrack ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                          }`}
                        >
                          {auditionDisplayTitle}
                        </p>
                      </div>
                      <span className="text-[11px] font-mono text-[#636978] shrink-0">
                        {isPlayingThis ? '试听中' : '试听'}
                      </span>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {/* Collapsible Album Description / Tracklist */}
          {!detailLoading && detail?.descriptionText && (
            <section className="rounded-xl bg-[#161920] border border-white/[0.07] overflow-hidden">
              <button
                type="button"
                onClick={() => setDescExpanded((v) => !v)}
                className="w-full px-4 py-3 flex items-center justify-between hover:bg-white/[0.03] transition-colors"
              >
                <span className="text-[13px] font-semibold text-[#ECEEF2]">专辑介绍与曲目单</span>
                <span className="inline-flex items-center gap-1 text-[12px] text-[#9BA1AE]">
                  {descExpanded ? '收起' : '展开全部'}
                  {descExpanded ? (
                    <ChevronUp className="w-4 h-4" />
                  ) : (
                    <ChevronDown className="w-4 h-4" />
                  )}
                </span>
              </button>
              <div
                className={`px-4 pb-4 pt-2 border-t border-white/[0.06] text-[13px] text-[#9BA1AE] leading-relaxed whitespace-pre-wrap font-sans ${
                  descExpanded ? '' : 'max-h-[150px] overflow-hidden relative'
                }`}
              >
                {detail.descriptionText}
                {!descExpanded && detail.descriptionText.length > 260 && (
                  <div className="pointer-events-none absolute inset-x-0 bottom-0 h-14 bg-gradient-to-t from-[#161920] to-transparent" />
                )}
              </div>
            </section>
          )}
        </div>
      </div>
    </div>
  );
};
