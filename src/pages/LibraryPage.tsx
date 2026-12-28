import React, {
  Suspense,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  Activity,
  AlertTriangle,
  ArrowLeft,
  BookOpen,
  Check,
  CheckSquare,
  ChevronRight,
  Clock,
  Crosshair,
  Disc3,
  Download,
  Edit3,
  Eraser,
  FileText,
  Folder,
  FolderOpen,
  FolderPlus,
  FolderTree,
  GitCompare,
  Heart,
  Image as ImageIcon,
  Layers,
  LayoutGrid,
  List,
  ListEnd,
  ListMusic,
  ListPlus,
  ListStart,
  Loader2,
  MoreHorizontal,
  Music2,
  Package,
  Play,
  Plus,
  RefreshCw,
  Scissors,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  Smartphone,
  Tags,
  Trash2,
  Upload,
  Users,
  X,
} from 'lucide-react';
import type {
  AlbumBookletAssets,
  DapAlbum,
  LibraryFolderBrowseResult,
  LibraryFolderNode,
  LocalAlbum,
  LocalTrack,
  SmartPlaylistEvaluation,
  SmartPlaylistRecord,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  formatEta,
  formatRelativeTime,
  normalizeCardFormatSpec,
  parseIpcError,
  pickFolder,
  resolveCoverSrc,
  sanitizeWindowsName,
  tauriApi,
} from '../api/tauri';
import { VinylCoverPlaceholder } from '../components/AlbumCard';
import { AlphaIndexRail } from '../components/AlphaIndexRail';
import { BatchActionBar, type BatchActionItem } from '../components/BatchActionBar';
import { ContextMenu, type ContextMenuItem } from '../components/ContextMenu';
import type { CoverManagerTarget } from '../components/CoverManagerModal';
import { LibraryTrackTable } from '../components/library/LibraryTrackTable';
import { VirtualGrid, VirtualList } from '../components/VirtualList';
import { useAppStore } from '../store/useAppStore';
import {
  buildAlphaJumpMap,
  compareByAlphaKey,
  getInitialBucket,
  type AlphaBucket,
} from '../utils/alphaIndex';
import { extractAlbumEditionTag } from '../utils/audioFormat';
import { useBatchSelection } from '../utils/useBatchSelection';

const CoverManagerModal = React.lazy(() =>
  import('../components/CoverManagerModal').then((m) => ({ default: m.CoverManagerModal })),
);
const BatchCoverRematchModal = React.lazy(() =>
  import('../components/library/BatchCoverRematchModal').then((m) => ({
    default: m.BatchCoverRematchModal,
  })),
);
const BatchMetaModal = React.lazy(() =>
  import('../components/library/BatchMetaModal').then((m) => ({ default: m.BatchMetaModal })),
);
const BatchPurityModal = React.lazy(() =>
  import('../components/library/BatchPurityModal').then((m) => ({ default: m.BatchPurityModal })),
);
const DuplicateEditionsModal = React.lazy(() =>
  import('../components/library/DuplicateEditionsModal').then((m) => ({
    default: m.DuplicateEditionsModal,
  })),
);
const SmartPlaylistModal = React.lazy(() =>
  import('../components/library/SmartPlaylistModal').then((m) => ({
    default: m.SmartPlaylistModal,
  })),
);

type LibraryTab =
  | 'albums'
  | 'tracks'
  | 'artists'
  | 'folders'
  | 'favorites'
  | 'playlists'
  | 'history';
type FormatFilter = 'ALL' | 'FLAC' | 'WAV' | 'DSD';
type SortKey = 'recent' | 'recentPlayed' | 'title' | 'artist' | 'quality';
type ViewMode = 'grid' | 'list';
type HistoryMode = 'recent' | 'top';
type ArtistDimension = 'performer' | 'composer' | 'label';

function splitComposerNames(raw?: string | null): string[] {
  if (!raw) return [];
  const parts = raw
    .split(/[;；]/)
    .map((part) => part.trim())
    .filter(Boolean);
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of parts) {
    const key = part.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(part);
    }
  }
  return out;
}

const TOP_MODAL_DOM_SELECTOR =
  '[data-top-modal="true"], [role="dialog"][aria-modal="true"]';

function isTopMostModal(selfEl: HTMLElement | null): boolean {
  if (!selfEl) return true;
  const modals = Array.from(
    document.querySelectorAll<HTMLElement>(TOP_MODAL_DOM_SELECTOR),
  );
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
      if (node instanceof HTMLElement && node.matches(TOP_MODAL_DOM_SELECTOR)) {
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

const albumSearchHaystackCache = new WeakMap<LocalAlbum, string>();

export function buildAlbumSearchHaystack(album: LocalAlbum): string {
  const cached = albumSearchHaystackCache.get(album);
  if (cached !== undefined) {
    return cached;
  }
  const yearText = album.releaseYear && album.releaseYear > 0 ? String(album.releaseYear) : '';
  const haystack = `${album.title} ${album.artist} ${album.composer || ''} ${album.label || ''} ${album.catalogNo || ''} ${yearText} ${album.formatBadge}`.toLowerCase();
  albumSearchHaystackCache.set(album, haystack);
  return haystack;
}

interface ArtistGroup {
  key: string;
  name: string;
  albums: LocalAlbum[];
  albumCount: number;
  trackCount: number;
  totalDurationSecs: number;
  coverPath: string | null;
  coverThumbPath?: string | null;
  coverUpdatedAt?: number;
}

interface FolderBreadcrumbItem {
  label: string;
  path: string | null;
}

function normalizePathSlashes(path: string): string {
  return path.replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
}

function buildFolderBreadcrumbs(
  currentPath: string | null,
  roots: readonly string[],
): FolderBreadcrumbItem[] {
  const crumbs: FolderBreadcrumbItem[] = [{ label: '全部目录', path: null }];
  if (!currentPath || !currentPath.trim()) {
    return crumbs;
  }

  const trimmedCurrent = currentPath.trim().replace(/[\\/]+$/, '');
  const normCurrent = normalizePathSlashes(trimmedCurrent);
  const sep = trimmedCurrent.includes('\\') || !trimmedCurrent.includes('/') ? '\\' : '/';

  let matchedRoot: string | null = null;
  let matchedRootNorm = '';
  for (const root of roots) {
    const cleanRoot = root.trim().replace(/[\\/]+$/, '');
    if (!cleanRoot) continue;
    const normRoot = normalizePathSlashes(cleanRoot);
    if (
      (normCurrent === normRoot || normCurrent.startsWith(`${normRoot}/`)) &&
      normRoot.length > matchedRootNorm.length
    ) {
      matchedRoot = cleanRoot;
      matchedRootNorm = normRoot;
    }
  }

  if (matchedRoot) {
    crumbs.push({
      label: getPathBasename(matchedRoot) || matchedRoot,
      path: matchedRoot,
    });
    const rel = trimmedCurrent.slice(matchedRoot.length).replace(/^[\\/]+/, '');
    if (rel) {
      const parts = rel.split(/[\\/]+/).filter(Boolean);
      let acc = matchedRoot;
      for (const part of parts) {
        acc = `${acc}${sep}${part}`;
        crumbs.push({ label: part, path: acc });
      }
    }
    return crumbs;
  }

  crumbs.push({
    label: getPathBasename(trimmedCurrent) || trimmedCurrent,
    path: trimmedCurrent,
  });
  return crumbs;
}

function matchesFormatFilter(
  rawFormat: string | undefined | null,
  filter: FormatFilter,
): boolean {
  if (filter === 'ALL') return true;
  const fmt = (rawFormat || '').toUpperCase();
  if (filter === 'DSD') {
    return fmt.includes('DSD') || fmt.includes('DSF') || fmt.includes('DFF');
  }
  if (filter === 'WAV') {
    return fmt.includes('WAV') || fmt.includes('AIFF') || fmt.includes('AIF');
  }
  return fmt.includes(filter);
}

type DeleteTarget =
  | { kind: 'album'; album: LocalAlbum }
  | { kind: 'track'; track: LocalTrack; albumTitle?: string }
  | { kind: 'batch-albums'; albums: LocalAlbum[] }
  | { kind: 'batch-tracks'; tracks: LocalTrack[] };

interface ContextMenuState {
  x: number;
  y: number;
  items: ContextMenuItem[];
}

function getPathBasename(path: string): string {
  return path.split(/[/\\]/).filter(Boolean).pop() || '';
}

function getParentDir(path: string): string {
  const idx = Math.max(path.lastIndexOf('\\'), path.lastIndexOf('/'));
  return idx > 0 ? path.slice(0, idx) : path;
}

export interface DapPresenceIndex {
  titles: Set<string>;
  folders: Set<string>;
  hasAny: boolean;
}

export function buildDapPresenceIndex(dapAlbums: readonly DapAlbum[]): DapPresenceIndex {
  const titles = new Set<string>();
  const folders = new Set<string>();
  if (!dapAlbums || dapAlbums.length === 0) {
    return { titles, folders, hasAny: false };
  }
  for (const da of dapAlbums) {
    const dapTitle = (da.title || '').trim().toLowerCase();
    if (dapTitle) {
      titles.add(dapTitle);
    }
    const dapFolder = (da.folderName || '').trim().toLowerCase();
    if (dapFolder) {
      folders.add(dapFolder);
    }
  }
  return { titles, folders, hasAny: titles.size > 0 || folders.size > 0 };
}

export function isAlbumPresentOnDapIndexed(
  album: LocalAlbum,
  index: DapPresenceIndex,
): boolean {
  if (!index.hasAny) return false;
  const folderBase = getPathBasename(album.folderPath || '').trim().toLowerCase();
  if (folderBase && index.folders.has(folderBase)) return true;
  const localTitle = (album.title || '').trim().toLowerCase();
  if (localTitle && index.titles.has(localTitle)) return true;
  return false;
}

function computeQualityScore(album: LocalAlbum): number {
  const fmt = (album.formatBadge || '').toUpperCase();
  const dsdBonus = fmt.includes('DSD') || fmt.includes('DSF') || fmt.includes('DFF') ? 10_000_000 : 0;
  return dsdBonus + (album.sampleRate || 0) * 10 + (album.bitDepth || 0);
}

function resolveAlbumDrClass(dr?: number | null): string {
  if (!dr || !Number.isFinite(dr) || dr <= 0) return 'text-[#636978]';
  if (dr >= 12) return 'text-emerald-400';
  if (dr >= 8) return 'text-[#D4A853]';
  return 'text-rose-400';
}

function summarizeSmartPlaylistRules(playlist: SmartPlaylistRecord): string {
  const r = playlist.rules ?? {};
  const parts: string[] = [];
  if (r.masterHiresOrDsd) {
    parts.push('24-bit/96k+ & DSD');
  }
  if (Array.isArray(r.formats) && r.formats.length > 0) {
    parts.push(r.formats.join('/'));
  }
  if (r.minSampleRate && r.minSampleRate > 0) {
    if (r.minSampleRate >= 2822400) parts.push('DSD');
    else parts.push(`≥${Math.round(r.minSampleRate / 1000)}k`);
  }
  if (r.minBitDepth && r.minBitDepth > 0) {
    parts.push(`${r.minBitDepth}-bit+`);
  }
  if (r.minDr && r.minDr > 0) {
    parts.push(`DR${r.minDr}+`);
  }
  if (r.composerKeyword?.trim()) {
    parts.push(`作曲：${r.composerKeyword.trim()}`);
  }
  if (r.labelKeyword?.trim()) {
    parts.push(`厂牌：${r.labelKeyword.trim()}`);
  }
  if (r.yearFrom || r.yearTo) {
    if (r.yearFrom && r.yearTo) parts.push(`${r.yearFrom}–${r.yearTo}`);
    else if (r.yearFrom) parts.push(`${r.yearFrom} 起`);
    else if (r.yearTo) parts.push(`${r.yearTo} 止`);
  }
  if (r.favoritesOnly) parts.push('仅收藏');
  if (r.unplayedOlderThanDays && r.unplayedOlderThanDays > 0) {
    parts.push(`收录满 ${r.unplayedOlderThanDays} 天未播`);
  } else if (r.unplayedOnly) {
    parts.push('仅未播放');
  }
  if (r.playedWithinDays && r.playedWithinDays > 0) {
    parts.push(`近 ${r.playedWithinDays} 天播放`);
  } else if (r.minPlayCount && r.minPlayCount > 0) {
    parts.push(`播放 ≥${r.minPlayCount} 次`);
  }

  const sortMap: Record<string, string> = {
    drDesc: '按 DR 降序',
    qualityDesc: '按规格降序',
    mostPlayed: '按播放次数',
    oldestAdded: '按最早收录',
    title: '按标题排序',
    recent: '按最近添加',
  };
  const sortLabel = sortMap[playlist.sortOrder] || '按最近添加';
  parts.push(sortLabel);
  return parts.join(' · ');
}

const getAlbumId = (a: LocalAlbum): string => a.id;
const getTrackId = (t: LocalTrack): string => t.id;
const getPlaylistId = (p: { id: string }): string => p.id;

interface PersistedLibraryBrowseState {
  tab: LibraryTab;
  formatFilter: FormatFilter;
  highResOnly: boolean;
  unplayedOnly: boolean;
  sortBy: SortKey;
  viewMode: ViewMode;
  query: string;
  selectedAlbumId: string | null;
  lastViewedAlbumId: string | null;
  selectedDiscFilter: number | 'ALL';
  selectedPlaylistId: string | null;
  selectedSmartId: string | null;
  selectedArtistKey: string | null;
  artistDimension: ArtistDimension;
  currentFolderPath: string | null;
  historyMode: HistoryMode;
  mainScrollTop: number;
  artistsMainScrollTop: number;
  level2MainScrollTop: number;
}

const persistedLibraryState: PersistedLibraryBrowseState = {
  tab: 'albums',
  formatFilter: 'ALL',
  highResOnly: false,
  unplayedOnly: false,
  sortBy: 'recent',
  viewMode: 'grid',
  query: '',
  selectedAlbumId: null,
  lastViewedAlbumId: null,
  selectedDiscFilter: 'ALL',
  selectedPlaylistId: null,
  selectedSmartId: null,
  selectedArtistKey: null,
  artistDimension: 'performer',
  currentFolderPath: null,
  historyMode: 'recent',
  mainScrollTop: 0,
  artistsMainScrollTop: 0,
  level2MainScrollTop: 0,
};

const persistedLibraryVirtualScroll = {
  grid: { current: 0 },
  compactList: { current: 0 },
  artistsGrid: { current: 0 },
  allTracks: { current: 0 },
  favTracks: { current: 0 },
  detailTracks: { current: 0 },
  playlistTracks: { current: 0 },
  smartTracks: { current: 0 },
  folderTracks: { current: 0 },
};

export const LibraryPage: React.FC = () => {
  const localAlbums = useAppStore((s) => s.localAlbums);
  const allLocalTracks = useAppStore((s) => s.allLocalTracks);
  const allTracksLoading = useAppStore((s) => s.allTracksLoading);
  const favoriteTracks = useAppStore((s) => s.favoriteTracks);
  const localLoading = useAppStore((s) => s.localLoading);
  const localScanning = useAppStore((s) => s.localScanning);
  const libraryScanProgress = useAppStore((s) => s.libraryScanProgress);
  const playlists = useAppStore((s) => s.playlists);
  const albumTracksById = useAppStore((s) => s.albumTracksById);
  const albumPlayStats = useAppStore((s) => s.albumPlayStats);
  const playHistory = useAppStore((s) => s.playHistory);
  const focusLibraryAlbumId = useAppStore((s) => s.focusLibraryAlbumId);
  const coverAutoProgress = useAppStore((s) => s.coverAutoProgress);
  const sacdExportProgress = useAppStore((s) => s.sacdExportProgress);
  const currentPlayingTrackId = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.id ?? null),
  );
  const currentPlayingAlbumId = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.albumId ?? null),
  );
  const isAudioPlaying = useAppStore((s) => s.playback.isPlaying);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const dapPresenceIndex = useMemo(() => buildDapPresenceIndex(dapAlbums), [dapAlbums]);
  const dapConnected = useAppStore((s) => Boolean(s.dapSnapshot.device));
  const dapDeviceId = useAppStore((s) => s.dapSnapshot.device?.deviceId ?? null);
  const dapDeviceName = useAppStore((s) => s.dapSnapshot.device?.name ?? null);
  const dapSyncingKeys = useAppStore((s) => s.dapSyncingKeys);
  const preferredDapDeviceId = useAppStore((s) => s.settings.preferredDapDeviceId ?? null);
  const dapTargetStorageId = useAppStore((s) => s.settings.dapTargetStorageId ?? null);
  const dapTargetRootDir = useAppStore((s) => s.settings.dapTargetRootDir || 'Music');
  const dapLabel = dapDeviceName || '播放器';

  // v4.0–v6.0 Batch Master, Full Dedup & Precision Cover Re-Match store slices
  const batchPurityModalOpen = useAppStore((s) => s.batchPurityModalOpen);
  const setBatchPurityModalOpen = useAppStore((s) => s.setBatchPurityModalOpen);
  const duplicateEditionsModalOpen = useAppStore((s) => s.duplicateEditionsModalOpen);
  const setDuplicateEditionsModalOpen = useAppStore((s) => s.setDuplicateEditionsModalOpen);
  const coverRematchModalOpen = useAppStore((s) => s.coverRematchModalOpen);
  const setCoverRematchModalOpen = useAppStore((s) => s.setCoverRematchModalOpen);
  const coverRematchProgress = useAppStore((s) => s.coverRematchProgress);
  const rematchSingleLocalAlbumCover = useAppStore((s) => s.rematchSingleLocalAlbumCover);
  const rematchingAlbumIds = useAppStore((s) => s.rematchingAlbumIds);
  const batchDeleteLocalAlbums = useAppStore((s) => s.batchDeleteLocalAlbums);
  const batchDeleteLocalTracks = useAppStore((s) => s.batchDeleteLocalTracks);
  const batchSetAlbumsFavorite = useAppStore((s) => s.batchSetAlbumsFavorite);
  const batchSetTracksFavorite = useAppStore((s) => s.batchSetTracksFavorite);
  const batchAddTracksToPlaylist = useAppStore((s) => s.batchAddTracksToPlaylist);
  const batchRemoveTracksFromPlaylist = useAppStore((s) => s.batchRemoveTracksFromPlaylist);
  const renamePlaylist = useAppStore((s) => s.renamePlaylist);
  const reorderPlaylistTracks = useAppStore((s) => s.reorderPlaylistTracks);
  const deduplicatePlaylist = useAppStore((s) => s.deduplicatePlaylist);
  const batchDeletePlaylists = useAppStore((s) => s.batchDeletePlaylists);
  const batchExportPlaylistsM3u8 = useAppStore((s) => s.batchExportPlaylistsM3u8);
  const batchSyncAlbumsToDap = useAppStore((s) => s.batchSyncAlbumsToDap);
  const cancelDapBatch = useAppStore((s) => s.cancelDapBatch);
  const dapBatchProgress = useAppStore((s) => s.dapBatchProgress);

  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const refreshPlayHistory = useAppStore((s) => s.refreshPlayHistory);
  const refreshAllLocalTracks = useAppStore((s) => s.refreshAllLocalTracks);
  const refreshFavoriteTracks = useAppStore((s) => s.refreshFavoriteTracks);
  const refreshDapSnapshot = useAppStore((s) => s.refreshDapSnapshot);
  const loadAlbumTracks = useAppStore((s) => s.loadAlbumTracks);
  const scanLibraryAll = useAppStore((s) => s.scanLibraryAll);
  const cancelLibraryScan = useAppStore((s) => s.cancelLibraryScan);
  const pruneMissingLibrary = useAppStore((s) => s.pruneMissingLibrary);
  const addLibraryFolder = useAppStore((s) => s.addLibraryFolder);
  const refreshPlaylists = useAppStore((s) => s.refreshPlaylists);
  const exportPlaylistM3u8 = useAppStore((s) => s.exportPlaylistM3u8);
  const importPlaylistM3u8 = useAppStore((s) => s.importPlaylistM3u8);
  const syncPlaylistToDap = useAppStore((s) => s.syncPlaylistToDap);
  const toggleAlbumFavorite = useAppStore((s) => s.toggleAlbumFavorite);
  const toggleTrackFavorite = useAppStore((s) => s.toggleTrackFavorite);
  const deleteLocalAlbum = useAppStore((s) => s.deleteLocalAlbum);
  const deleteLocalTrack = useAppStore((s) => s.deleteLocalTrack);
  const updateLocalAlbumMeta = useAppStore((s) => s.updateLocalAlbumMeta);
  const syncAlbumToDap = useAppStore((s) => s.syncAlbumToDap);
  const syncTrackToDap = useAppStore((s) => s.syncTrackToDap);
  const playAlbum = useAppStore((s) => s.playAlbum);
  const playTrack = useAppStore((s) => s.playTrack);
  const setPlaybackFromEvent = useAppStore((s) => s.setPlaybackFromEvent);
  const setNowPlayingOpen = useAppStore((s) => s.setNowPlayingOpen);
  const playNextInQueue = useAppStore((s) => s.playNextInQueue);
  const appendTracksToQueue = useAppStore((s) => s.appendTracksToQueue);
  const inspectTrackPurity = useAppStore((s) => s.inspectTrackPurity);
  const setAbCompareSlot = useAppStore((s) => s.setAbCompareSlot);
  const openCueSplitModal = useAppStore((s) => s.openCueSplitModal);
  const openRipLogModal = useAppStore((s) => s.openRipLogModal);
  const openAlbumDrModal = useAppStore((s) => s.openAlbumDrModal);
  const openIntegrityModal = useAppStore((s) => s.openIntegrityModal);
  const openRepackageModal = useAppStore((s) => s.openRepackageModal);
  const openTagFilenameModal = useAppStore((s) => s.openTagFilenameModal);
  const smartPlaylists = useAppStore((s) => s.smartPlaylists);
  const loadSmartPlaylists = useAppStore((s) => s.loadSmartPlaylists);
  const deleteSmartPlaylist = useAppStore((s) => s.deleteSmartPlaylist);
  const extractSacdIsoToDsf = useAppStore((s) => s.extractSacdIsoToDsf);
  const cancelSacdExtract = useAppStore((s) => s.cancelSacdExtract);
  const setFocusLibraryAlbumId = useAppStore((s) => s.setFocusLibraryAlbumId);
  const pushToast = useAppStore((s) => s.pushToast);

  const [tab, setTab] = useState<LibraryTab>(() => persistedLibraryState.tab);
  const [formatFilter, setFormatFilter] = useState<FormatFilter>(
    () => persistedLibraryState.formatFilter,
  );
  const [highResOnly, setHighResOnly] = useState<boolean>(
    () => persistedLibraryState.highResOnly,
  );
  const [unplayedOnly, setUnplayedOnly] = useState<boolean>(
    () => persistedLibraryState.unplayedOnly,
  );
  const [sortBy, setSortBy] = useState<SortKey>(() => persistedLibraryState.sortBy);
  const [viewMode, setViewMode] = useState<ViewMode>(() => persistedLibraryState.viewMode);
  const [query, setQuery] = useState(() => persistedLibraryState.query);
  const deferredQuery = useDeferredValue(query);
  const [selectedAlbumId, setSelectedAlbumId] = useState<string | null>(
    () => persistedLibraryState.selectedAlbumId,
  );
  const [lastViewedAlbumId, setLastViewedAlbumId] = useState<string | null>(
    () => persistedLibraryState.lastViewedAlbumId,
  );
  const [selectedDiscFilter, setSelectedDiscFilter] = useState<number | 'ALL'>(
    () => persistedLibraryState.selectedDiscFilter,
  );
  const [restoreScrollToken, setRestoreScrollToken] = useState(0);
  const [restoreArtistsScrollToken, setRestoreArtistsScrollToken] = useState(0);
  const [activeAlphaBucket, setActiveAlphaBucket] = useState<AlphaBucket | null>(null);
  const pageRootRef = useRef<HTMLDivElement | null>(null);
  const albumGridWrapperRef = useRef<HTMLDivElement | null>(null);
  const albumListWrapperRef = useRef<HTMLDivElement | null>(null);
  const artistGridWrapperRef = useRef<HTMLDivElement | null>(null);
  const lastAlphaJumpAtRef = useRef<number>(0);
  const alphaJumpGuardUntilRef = useRef<number>(0);
  const gridScrollRef = persistedLibraryVirtualScroll.grid;
  const listScrollRef = persistedLibraryVirtualScroll.compactList;
  const artistsGridScrollRef = persistedLibraryVirtualScroll.artistsGrid;
  const mainScrollRef = useRef<number>(persistedLibraryState.mainScrollTop);
  const artistsMainScrollRef = useRef<number>(persistedLibraryState.artistsMainScrollTop);
  const level2MainScrollRef = useRef<number>(persistedLibraryState.level2MainScrollTop);
  const selectedAlbumIdRef = useRef<string | null>(selectedAlbumId);
  selectedAlbumIdRef.current = selectedAlbumId;
  const tabRef = useRef<LibraryTab>(tab);
  tabRef.current = tab;
  const isRestoringMainScrollRef = useRef<boolean>(true);
  const prevBrowseFilterKeyRef = useRef<string>(
    `${persistedLibraryState.tab}|${persistedLibraryState.formatFilter}|${persistedLibraryState.highResOnly ? '1' : '0'}|${persistedLibraryState.unplayedOnly ? '1' : '0'}|${persistedLibraryState.sortBy}|${persistedLibraryState.viewMode}|${persistedLibraryState.query}`,
  );
  const filteredAllTracksRef = useRef<LocalTrack[]>([]);
  const [loadingTracksFor, setLoadingTracksFor] = useState<string | null>(null);
  const [cancellingScan, setCancellingScan] = useState(false);
  const [pruningLibrary, setPruningLibrary] = useState(false);
  const [importingM3u8, setImportingM3u8] = useState(false);
  const [exportingM3u8, setExportingM3u8] = useState(false);
  const [syncingPlaylistId, setSyncingPlaylistId] = useState<string | null>(null);
  const [trackFavoriteOverrides, setTrackFavoriteOverrides] = useState<Record<string, boolean>>(
    {},
  );

  // v8.0 Cover fallback tracking, Level-2 Booklets & More Menu
  const [failedCoverUrls, setFailedCoverUrls] = useState<ReadonlySet<string>>(() => new Set());
  const markCoverFailed = useCallback((url: string) => {
    setFailedCoverUrls((prev) => {
      if (prev.has(url)) return prev;
      const next = new Set(prev);
      next.add(url);
      return next;
    });
  }, []);
  const [selectedAlbumBooklets, setSelectedAlbumBooklets] = useState<AlbumBookletAssets | null>(
    null,
  );
  const [albumMoreMenuOpen, setAlbumMoreMenuOpen] = useState(false);
  const albumMoreMenuRef = useRef<HTMLDivElement | null>(null);

  // v8.0 Artists / Folders / History browse state
  const [artistDimension, setArtistDimension] = useState<ArtistDimension>(
    () => persistedLibraryState.artistDimension,
  );
  const [selectedArtistKey, setSelectedArtistKey] = useState<string | null>(
    () => persistedLibraryState.selectedArtistKey,
  );
  const selectedArtistKeyRef = useRef<string | null>(selectedArtistKey);
  selectedArtistKeyRef.current = selectedArtistKey;
  const [playingArtistKey, setPlayingArtistKey] = useState<string | null>(null);

  const [currentFolderPath, setCurrentFolderPath] = useState<string | null>(
    () => persistedLibraryState.currentFolderPath,
  );
  const [folderBrowseData, setFolderBrowseData] = useState<LibraryFolderBrowseResult | null>(
    null,
  );
  const [folderBrowseLoading, setFolderBrowseLoading] = useState(false);
  const [folderBrowseError, setFolderBrowseError] = useState<string | null>(null);
  const [playingFolderPath, setPlayingFolderPath] = useState<string | null>(null);
  const folderBrowseCacheRef = useRef<Map<string, LibraryFolderBrowseResult>>(new Map());
  const folderBrowseSeqRef = useRef<number>(0);

  const [historyMode, setHistoryMode] = useState<HistoryMode>(
    () => persistedLibraryState.historyMode,
  );
  const [historyLoading, setHistoryLoading] = useState(false);
  const historyAutoLoadedTracksForCountRef = useRef<number>(-1);

  // Playlists state & v4.0 full lifecycle
  const [selectedPlaylistId, setSelectedPlaylistId] = useState<string | null>(
    () => persistedLibraryState.selectedPlaylistId,
  );
  const selectedPlaylistIdRef = useRef<string | null>(selectedPlaylistId);
  selectedPlaylistIdRef.current = selectedPlaylistId;
  const playlistTracksSeqRef = useRef<number>(0);
  const [selectedSmartId, setSelectedSmartId] = useState<string | null>(
    () => persistedLibraryState.selectedSmartId,
  );
  const [smartEval, setSmartEval] = useState<SmartPlaylistEvaluation | null>(null);
  const [smartEvalLoading, setSmartEvalLoading] = useState(false);
  const [smartEvalError, setSmartEvalError] = useState<string | null>(null);
  const [smartEvalTick, setSmartEvalTick] = useState(0);
  const [smartViewMode, setSmartViewMode] = useState<'tracks' | 'albums'>('tracks');
  const [smartModalOpen, setSmartModalOpen] = useState(false);
  const [editingSmartPlaylist, setEditingSmartPlaylist] = useState<SmartPlaylistRecord | null>(
    null,
  );
  const [deletingSmartId, setDeletingSmartId] = useState<string | null>(null);
  const [syncingSmartId, setSyncingSmartId] = useState<string | null>(null);
  const smartEvalSeqRef = useRef<number>(0);
  const [playlistTracks, setPlaylistTracks] = useState<LocalTrack[]>([]);
  const [playlistLoading, setPlaylistLoading] = useState(false);
  const [newPlaylistName, setNewPlaylistName] = useState('');
  const [creatingPlaylist, setCreatingPlaylist] = useState(false);
  const [renamingPlaylistId, setRenamingPlaylistId] = useState<string | null>(null);
  const [renamePlaylistDraft, setRenamePlaylistDraft] = useState('');
  const [savingPlaylistRename, setSavingPlaylistRename] = useState(false);
  const [deduplicatingPlaylist, setDeduplicatingPlaylist] = useState(false);
  const [confirmBatchDeletePlaylists, setConfirmBatchDeletePlaylists] = useState(false);
  const [batchPlaylistBusy, setBatchPlaylistBusy] = useState(false);

  // Batch Mode & Batch Modals state
  const [albumBatchMode, setAlbumBatchMode] = useState(false);
  const [batchMetaModalOpen, setBatchMetaModalOpen] = useState(false);
  const [batchMetaTargetAlbums, setBatchMetaTargetAlbums] = useState<LocalAlbum[]>([]);
  const [purityScopeAlbumIds, setPurityScopeAlbumIds] = useState<string[] | null>(null);
  const [batchQueueBusy, setBatchQueueBusy] = useState(false);
  const [batchPlaylistResolveBusy, setBatchPlaylistResolveBusy] = useState(false);
  const [batchSyncingTracks, setBatchSyncingTracks] = useState(false);

  // Quick Add-To-Playlist single-transaction modal state
  const [playlistPickerTrackIds, setPlaylistPickerTrackIds] = useState<string[] | null>(null);
  const [pickerNewPlaylistName, setPickerNewPlaylistName] = useState('');
  const [pickerSubmitting, setPickerSubmitting] = useState(false);
  const playlistPickerModalRef = useRef<HTMLDivElement | null>(null);

  // Cover Manager modal & Context Menu
  const [coverTarget, setCoverTarget] = useState<CoverManagerTarget | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  // Single Local Album Meta Editor modal
  const [editingAlbum, setEditingAlbum] = useState<LocalAlbum | null>(null);
  const [metaForm, setMetaForm] = useState({
    title: '',
    artist: '',
    renameFolder: false,
    newFolderName: '',
    updateEmbeddedTags: true,
  });
  const [savingMeta, setSavingMeta] = useState(false);
  const editMetaModalRef = useRef<HTMLDivElement | null>(null);

  // Permanent delete confirmation modal state (single & batch)
  const [deleteTarget, setDeleteTarget] = useState<DeleteTarget | null>(null);
  const [alsoDeleteFiles, setAlsoDeleteFiles] = useState(true);
  const [deleting, setDeleting] = useState(false);
  const deleteModalRef = useRef<HTMLDivElement | null>(null);

  const albumById = useMemo(() => {
    const map = new Map<string, LocalAlbum>();
    for (const album of localAlbums) {
      map.set(album.id, album);
    }
    return map;
  }, [localAlbums]);

  const albumTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const album of localAlbums) {
      map.set(album.id, album.title);
    }
    return map;
  }, [localAlbums]);

  const totalTrackCount = useMemo(
    () => localAlbums.reduce((sum, a) => sum + (a.trackCount || 0), 0),
    [localAlbums],
  );

  const missingCoverCount = useMemo(
    () => localAlbums.filter((a) => !a.coverPath).length,
    [localAlbums],
  );

  const playHistoryBootstrappedRef = useRef(false);
  useEffect(() => {
    if (playHistoryBootstrappedRef.current) return;
    playHistoryBootstrappedRef.current = true;
    if (useAppStore.getState().playHistory.albumStats.length === 0) {
      void refreshPlayHistory();
    }
  }, [refreshPlayHistory]);

  const playedAlbumIds = useMemo(() => {
    const ids = new Set<string>();
    for (const stat of playHistory.albumStats) {
      if (stat.playCount > 0) {
        ids.add(stat.albumId);
      }
    }
    for (const [albumId, stat] of Object.entries(albumPlayStats)) {
      if (stat.playCount > 0) {
        ids.add(albumId);
      }
    }
    return ids;
  }, [playHistory.albumStats, albumPlayStats]);

  const filteredAlbums = useMemo(() => {
    const q = deferredQuery.trim().toLowerCase();
    const list = localAlbums.filter((album) => {
      if (tab === 'favorites' && !album.isFavorite) return false;
      if (!matchesFormatFilter(album.formatBadge, formatFilter)) {
        return false;
      }
      if (highResOnly && (album.sampleRate || 0) < 96000) {
        return false;
      }
      if (unplayedOnly && playedAlbumIds.has(album.id)) {
        return false;
      }
      if (q) {
        if (!buildAlbumSearchHaystack(album).includes(q)) return false;
      }
      return true;
    });

    const sorted = [...list];
    sorted.sort((a, b) => {
      switch (sortBy) {
        case 'recentPlayed':
          return (
            (albumPlayStats[b.id]?.lastPlayedAt ?? 0) -
              (albumPlayStats[a.id]?.lastPlayedAt ?? 0) ||
            (b.addedAt || 0) - (a.addedAt || 0)
          );
        case 'title':
          return compareByAlphaKey(a.title, b.title);
        case 'artist':
          return (
            compareByAlphaKey(a.artist || '', b.artist || '') ||
            compareByAlphaKey(a.title, b.title)
          );
        case 'quality':
          return (
            computeQualityScore(b) - computeQualityScore(a) ||
            compareByAlphaKey(a.title, b.title)
          );
        case 'recent':
        default:
          return (b.addedAt || 0) - (a.addedAt || 0);
      }
    });
    return sorted;
  }, [
    localAlbums,
    tab,
    formatFilter,
    highResOnly,
    unplayedOnly,
    playedAlbumIds,
    deferredQuery,
    sortBy,
    albumPlayStats,
  ]);

  const filteredFavoriteTracks = useMemo(() => {
    if (tab !== 'favorites') return [];
    const q = deferredQuery.trim().toLowerCase();
    return favoriteTracks.filter((tr) => {
      if (!matchesFormatFilter(tr.format, formatFilter)) {
        return false;
      }
      if (highResOnly && (tr.sampleRate || 0) < 96000) {
        return false;
      }
      if (unplayedOnly && tr.albumId && playedAlbumIds.has(tr.albumId)) {
        return false;
      }
      if (q) {
        const parentAlbum = albumById.get(tr.albumId);
        const yearText =
          parentAlbum?.releaseYear && parentAlbum.releaseYear > 0
            ? String(parentAlbum.releaseYear)
            : '';
        const hay =
          `${tr.title} ${tr.artist} ${tr.composer || ''} ${parentAlbum?.title || ''} ${parentAlbum?.composer || ''} ${parentAlbum?.label || ''} ${parentAlbum?.catalogNo || ''} ${yearText} ${tr.format}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [
    favoriteTracks,
    tab,
    formatFilter,
    highResOnly,
    unplayedOnly,
    playedAlbumIds,
    deferredQuery,
    albumById,
  ]);

  const filteredAllTracks = useMemo(() => {
    if (tab !== 'tracks') return [];
    const q = deferredQuery.trim().toLowerCase();
    if (formatFilter === 'ALL' && !highResOnly && !q) return allLocalTracks;
    return allLocalTracks.filter((tr) => {
      if (!matchesFormatFilter(tr.format, formatFilter)) {
        return false;
      }
      if (highResOnly && (tr.sampleRate || 0) < 96000) {
        return false;
      }
      if (q) {
        const parentAlbum = albumById.get(tr.albumId);
        const albumTitle = parentAlbum?.title || '';
        const yearText =
          parentAlbum?.releaseYear && parentAlbum.releaseYear > 0
            ? String(parentAlbum.releaseYear)
            : '';
        const hay =
          `${tr.title} ${tr.artist} ${tr.composer || ''} ${albumTitle} ${parentAlbum?.composer || ''} ${parentAlbum?.label || ''} ${parentAlbum?.catalogNo || ''} ${yearText} ${tr.format}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [allLocalTracks, tab, formatFilter, highResOnly, deferredQuery, albumById]);

  filteredAllTracksRef.current = filteredAllTracks;

  const hasAnyComposerMeta = useMemo(
    () => localAlbums.some((a) => Boolean(a.composer?.trim())),
    [localAlbums],
  );

  const hasAnyLabelMeta = useMemo(
    () => localAlbums.some((a) => Boolean(a.label?.trim())),
    [localAlbums],
  );

  const artistDimensionLabel =
    artistDimension === 'composer'
      ? '作曲家'
      : artistDimension === 'label'
        ? '厂牌'
        : '艺人';

  // v8.0 / v11.0 Performer / Composer / Label aggregation & drill-down
  const allArtistGroups = useMemo<ArtistGroup[]>(() => {
    const map = new Map<string, ArtistGroup>();
    const appendAlbumToGroup = (displayName: string, album: LocalAlbum) => {
      const key = displayName.toLowerCase();
      const existing = map.get(key);
      if (existing) {
        existing.albums.push(album);
        existing.albumCount += 1;
        existing.trackCount += album.trackCount || 0;
        existing.totalDurationSecs += album.totalDurationSecs || 0;
        if (!existing.coverPath && album.coverPath) {
          existing.coverPath = album.coverPath;
          existing.coverThumbPath = album.coverThumbPath ?? null;
          existing.coverUpdatedAt = album.coverUpdatedAt;
        } else if (!existing.coverThumbPath && album.coverThumbPath) {
          existing.coverThumbPath = album.coverThumbPath;
        }
      } else {
        map.set(key, {
          key,
          name: displayName,
          albums: [album],
          albumCount: 1,
          trackCount: album.trackCount || 0,
          totalDurationSecs: album.totalDurationSecs || 0,
          coverPath: album.coverPath || null,
          coverThumbPath: album.coverThumbPath ?? null,
          coverUpdatedAt: album.coverUpdatedAt,
        });
      }
    };

    for (const album of localAlbums) {
      if (!matchesFormatFilter(album.formatBadge, formatFilter)) continue;
      if (highResOnly && (album.sampleRate || 0) < 96000) continue;
      if (unplayedOnly && playedAlbumIds.has(album.id)) continue;

      if (artistDimension === 'composer') {
        const composers = splitComposerNames(album.composer);
        for (const composerName of composers) {
          appendAlbumToGroup(composerName, album);
        }
      } else if (artistDimension === 'label') {
        const labelName = album.label?.trim();
        if (labelName) {
          appendAlbumToGroup(labelName, album);
        }
      } else {
        const displayName = album.artist?.trim() || '未知艺人';
        appendAlbumToGroup(displayName, album);
      }
    }
    const groups = Array.from(map.values());
    groups.sort((a, b) => compareByAlphaKey(a.name, b.name));
    for (const group of groups) {
      group.albums.sort((a, b) => (b.addedAt || 0) - (a.addedAt || 0));
    }
    return groups;
  }, [localAlbums, artistDimension, formatFilter, highResOnly, unplayedOnly, playedAlbumIds]);

  const artistGroups = useMemo<ArtistGroup[]>(() => {
    const q = deferredQuery.trim().toLowerCase();
    if (!q) return allArtistGroups;
    return allArtistGroups.filter((group) => {
      if (group.name.toLowerCase().includes(q)) return true;
      return group.albums.some((alb) => buildAlbumSearchHaystack(alb).includes(q));
    });
  }, [allArtistGroups, deferredQuery]);

  const selectedArtistGroup = useMemo<ArtistGroup | null>(() => {
    if (!selectedArtistKey) return null;
    return allArtistGroups.find((g) => g.key === selectedArtistKey) || null;
  }, [allArtistGroups, selectedArtistKey]);

  const selectedArtistAlbums = useMemo<LocalAlbum[]>(() => {
    if (!selectedArtistGroup) return [];
    const q = deferredQuery.trim().toLowerCase();
    if (!q) return selectedArtistGroup.albums;
    if (selectedArtistGroup.name.toLowerCase().includes(q)) {
      return selectedArtistGroup.albums;
    }
    return selectedArtistGroup.albums.filter((alb) =>
      buildAlbumSearchHaystack(alb).includes(q),
    );
  }, [selectedArtistGroup, deferredQuery]);

  // v8.0 Folder browse filtering & breadcrumbs
  const filteredFolderSubfolders = useMemo<LibraryFolderNode[]>(() => {
    const folders = folderBrowseData?.folders ?? [];
    const q = deferredQuery.trim().toLowerCase();
    return folders.filter((node) => {
      if (formatFilter !== 'ALL' && node.formatSummary) {
        if (!matchesFormatFilter(node.formatSummary, formatFilter)) {
          return false;
        }
      }
      if (q) {
        const hay = `${node.name} ${node.path} ${node.formatSummary}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [folderBrowseData?.folders, formatFilter, deferredQuery]);

  const filteredFolderTracks = useMemo<LocalTrack[]>(() => {
    const tracks = folderBrowseData?.tracks ?? [];
    const q = deferredQuery.trim().toLowerCase();
    return tracks.filter((tr) => {
      if (!matchesFormatFilter(tr.format, formatFilter)) return false;
      if (q) {
        const parentAlbum = albumById.get(tr.albumId);
        const albumTitle = parentAlbum?.title || '';
        const yearText =
          parentAlbum?.releaseYear && parentAlbum.releaseYear > 0
            ? String(parentAlbum.releaseYear)
            : '';
        const hay =
          `${tr.title} ${tr.artist} ${tr.composer || ''} ${albumTitle} ${parentAlbum?.composer || ''} ${parentAlbum?.label || ''} ${parentAlbum?.catalogNo || ''} ${yearText} ${tr.format}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [folderBrowseData?.tracks, formatFilter, deferredQuery, albumById]);

  const folderBreadcrumbs = useMemo(
    () => buildFolderBreadcrumbs(currentFolderPath, folderBrowseData?.roots ?? []),
    [currentFolderPath, folderBrowseData?.roots],
  );

  const selectedAlbum: LocalAlbum | null = useMemo(
    () => localAlbums.find((a) => a.id === selectedAlbumId) || null,
    [localAlbums, selectedAlbumId],
  );

  const selectedAlbumEditionTag = useMemo(
    () =>
      selectedAlbum
        ? extractAlbumEditionTag(
            selectedAlbum.title,
            selectedAlbum.folderPath,
            selectedAlbum.formatBadge,
          )
        : null,
    [selectedAlbum],
  );

  const selectedTracks: LocalTrack[] = selectedAlbumId
    ? albumTracksById[selectedAlbumId] || []
    : [];

  const availableDiscs = useMemo(() => {
    const set = new Set<number>();
    for (const t of selectedTracks) {
      set.add(t.discNo || 1);
    }
    return Array.from(set).sort((a, b) => a - b);
  }, [selectedTracks]);

  const displayedSelectedTracks = useMemo(() => {
    if (selectedDiscFilter === 'ALL') return selectedTracks;
    return selectedTracks.filter((t) => (t.discNo || 1) === selectedDiscFilter);
  }, [selectedTracks, selectedDiscFilter]);

  const selectedAlbumCuePath = useMemo(() => {
    const list = displayedSelectedTracks.length > 0 ? displayedSelectedTracks : selectedTracks;
    const match = list.find(
      (t) => Boolean(t.cuePath) && !t.cuePath!.startsWith('sacd-iso://'),
    );
    return match?.cuePath ?? null;
  }, [displayedSelectedTracks, selectedTracks]);

  const selectedAlbumIsoPath = useMemo(() => {
    const list = displayedSelectedTracks.length > 0 ? displayedSelectedTracks : selectedTracks;
    const match = list.find((t) => t.filePath.toLowerCase().endsWith('.iso'));
    return match?.filePath ?? null;
  }, [displayedSelectedTracks, selectedTracks]);

  const isSacdExportRunning = Boolean(sacdExportProgress?.running);

  // ============================================================================
  // Batch Selection Hooks Across All 3 Surfaces (Albums, Tracks, Playlists)
  // ============================================================================
  const albumSelection = useBatchSelection({
    items: filteredAlbums,
    getId: getAlbumId,
  });

  const allTrackSelection = useBatchSelection({
    items: filteredAllTracks,
    getId: getTrackId,
  });

  const favTrackSelection = useBatchSelection({
    items: filteredFavoriteTracks,
    getId: getTrackId,
  });

  const detailTrackSelection = useBatchSelection({
    items: displayedSelectedTracks,
    getId: getTrackId,
  });

  const playlistSelection = useBatchSelection({
    items: playlists,
    getId: getPlaylistId,
  });

  const playlistTrackSelection = useBatchSelection({
    items: playlistTracks,
    getId: getTrackId,
  });

  const smartTracks = useMemo(() => smartEval?.tracks ?? [], [smartEval?.tracks]);

  const smartTrackSelection = useBatchSelection({
    items: smartTracks,
    getId: getTrackId,
  });

  const folderTrackSelection = useBatchSelection({
    items: filteredFolderTracks,
    getId: getTrackId,
  });

  // Auto-prune selections when underlying datasets remove items
  useEffect(() => {
    albumSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => albumById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [albumById, albumSelection.setSelectedIds]);

  const allTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of allLocalTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [allLocalTracks]);

  const favTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of favoriteTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [favoriteTracks]);

  const detailTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of selectedTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [selectedTracks]);

  const playlistTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of playlistTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [playlistTracks]);

  const smartTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of smartTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [smartTracks]);

  const folderTrackById = useMemo(() => {
    const map = new Map<string, LocalTrack>();
    for (const tr of filteredFolderTracks) {
      map.set(tr.id, tr);
    }
    return map;
  }, [filteredFolderTracks]);

  // v8.0 Play history joined against localAlbums & allLocalTracks
  const historyAlbums = useMemo(() => {
    const q = deferredQuery.trim().toLowerCase();
    const list: Array<{ album: LocalAlbum; playCount: number; lastPlayedAt: number }> = [];
    for (const stat of playHistory.albumStats) {
      const album = albumById.get(stat.albumId);
      if (!album) continue;
      if (!matchesFormatFilter(album.formatBadge, formatFilter)) continue;
      if (q) {
        if (!buildAlbumSearchHaystack(album).includes(q)) continue;
      }
      list.push({
        album,
        playCount: stat.playCount,
        lastPlayedAt: stat.lastPlayedAt,
      });
    }
    list.sort((a, b) =>
      historyMode === 'top'
        ? b.playCount - a.playCount || b.lastPlayedAt - a.lastPlayedAt
        : b.lastPlayedAt - a.lastPlayedAt || b.playCount - a.playCount,
    );
    return list;
  }, [playHistory.albumStats, albumById, formatFilter, deferredQuery, historyMode]);

  const historyTracks = useMemo(() => {
    const q = deferredQuery.trim().toLowerCase();
    const list: Array<{ track: LocalTrack; playCount: number; lastPlayedAt: number }> = [];
    for (const stat of playHistory.trackStats) {
      const track = allTrackById.get(stat.trackId);
      if (!track) continue;
      if (!matchesFormatFilter(track.format, formatFilter)) continue;
      if (q) {
        const parentAlbum = albumById.get(track.albumId);
        const albumTitle = parentAlbum?.title || '';
        const yearText =
          parentAlbum?.releaseYear && parentAlbum.releaseYear > 0
            ? String(parentAlbum.releaseYear)
            : '';
        const hay =
          `${track.title} ${track.artist} ${track.composer || ''} ${albumTitle} ${parentAlbum?.composer || ''} ${parentAlbum?.label || ''} ${parentAlbum?.catalogNo || ''} ${yearText} ${track.format}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      list.push({
        track,
        playCount: stat.playCount,
        lastPlayedAt: stat.lastPlayedAt,
      });
    }
    list.sort((a, b) =>
      historyMode === 'top'
        ? b.playCount - a.playCount || b.lastPlayedAt - a.lastPlayedAt
        : b.lastPlayedAt - a.lastPlayedAt || b.playCount - a.playCount,
    );
    return list;
  }, [playHistory.trackStats, allTrackById, albumById, formatFilter, deferredQuery, historyMode]);

  const historyTrackIds = useMemo(
    () => historyTracks.map((item) => item.track.id),
    [historyTracks],
  );

  useEffect(() => {
    allTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0 || allLocalTracks.length === 0) return prev;
      const next = prev.filter((id) => allTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [allLocalTracks.length, allTrackById, allTrackSelection.setSelectedIds]);

  useEffect(() => {
    favTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => favTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [favTrackById, favTrackSelection.setSelectedIds]);

  useEffect(() => {
    detailTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => detailTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [detailTrackById, detailTrackSelection.setSelectedIds]);

  useEffect(() => {
    const validIds = new Set(playlists.map((p) => p.id));
    playlistSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validIds.has(id));
      return next.length === prev.length ? prev : next;
    });
    if (playlists.length === 0) {
      setConfirmBatchDeletePlaylists(false);
    }
  }, [playlists, playlistSelection.setSelectedIds]);

  useEffect(() => {
    playlistTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => playlistTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [playlistTrackById, playlistTrackSelection.setSelectedIds]);

  useEffect(() => {
    folderTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => folderTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [folderTrackById, folderTrackSelection.setSelectedIds]);

  useEffect(() => {
    folderTrackSelection.clearSelection();
  }, [currentFolderPath, folderTrackSelection.clearSelection]);

  useEffect(() => {
    detailTrackSelection.clearSelection();
    setAlbumMoreMenuOpen(false);
  }, [selectedAlbumId, detailTrackSelection.clearSelection]);

  // Scan album booklets (Booklet.pdf & scan images) when opening Level-2 Album Detail
  useEffect(() => {
    const folderPath = selectedAlbum?.folderPath;
    if (!folderPath) {
      setSelectedAlbumBooklets(null);
      return;
    }
    let cancelled = false;
    setSelectedAlbumBooklets(null);
    tauriApi
      .libraryScanAlbumBooklets(folderPath)
      .then((assets) => {
        if (!cancelled) setSelectedAlbumBooklets(assets);
      })
      .catch(() => {
        if (!cancelled) setSelectedAlbumBooklets(null);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedAlbum?.folderPath]);

  // Outside-click dismissal for Level-2 Album Detail "更多" menu
  useEffect(() => {
    if (!albumMoreMenuOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      if (albumMoreMenuRef.current && !albumMoreMenuRef.current.contains(e.target as Node)) {
        setAlbumMoreMenuOpen(false);
      }
    };
    document.addEventListener('mousedown', onMouseDown);
    return () => document.removeEventListener('mousedown', onMouseDown);
  }, [albumMoreMenuOpen]);

  useEffect(() => {
    playlistTrackSelection.clearSelection();
    setRenamingPlaylistId(null);
  }, [selectedPlaylistId, playlistTrackSelection.clearSelection]);

  useEffect(() => {
    smartTrackSelection.setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => smartTrackById.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [smartTrackById, smartTrackSelection.setSelectedIds]);

  useEffect(() => {
    smartTrackSelection.clearSelection();
  }, [selectedSmartId, smartTrackSelection.clearSelection]);

  useEffect(() => {
    if (playlistSelection.selectedCount === 0) {
      setConfirmBatchDeletePlaylists(false);
    }
  }, [playlistSelection.selectedCount]);

  useEffect(() => {
    persistedLibraryState.tab = tab;
    persistedLibraryState.formatFilter = formatFilter;
    persistedLibraryState.highResOnly = highResOnly;
    persistedLibraryState.unplayedOnly = unplayedOnly;
    persistedLibraryState.sortBy = sortBy;
    persistedLibraryState.viewMode = viewMode;
    persistedLibraryState.query = query;
    persistedLibraryState.selectedAlbumId = selectedAlbumId;
    persistedLibraryState.lastViewedAlbumId = lastViewedAlbumId;
    persistedLibraryState.selectedDiscFilter = selectedDiscFilter;
    persistedLibraryState.selectedPlaylistId = selectedPlaylistId;
    persistedLibraryState.selectedSmartId = selectedSmartId;
    persistedLibraryState.selectedArtistKey = selectedArtistKey;
    persistedLibraryState.artistDimension = artistDimension;
    persistedLibraryState.currentFolderPath = currentFolderPath;
    persistedLibraryState.historyMode = historyMode;
  }, [
    tab,
    formatFilter,
    highResOnly,
    unplayedOnly,
    sortBy,
    viewMode,
    query,
    selectedAlbumId,
    lastViewedAlbumId,
    selectedDiscFilter,
    selectedPlaylistId,
    selectedSmartId,
    selectedArtistKey,
    artistDimension,
    currentFolderPath,
    historyMode,
  ]);

  // Persist & restore #hiresdesk-main-scroll across workspace switches
  useEffect(() => {
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (!mainEl) return;

    const onMainScroll = () => {
      if (useAppStore.getState().activeWorkspace !== 'library') return;
      if (isRestoringMainScrollRef.current) return;
      const top = mainEl.scrollTop;
      if (selectedAlbumIdRef.current) {
        level2MainScrollRef.current = top;
        persistedLibraryState.level2MainScrollTop = top;
      } else if (tabRef.current === 'artists' && !selectedArtistKeyRef.current) {
        artistsMainScrollRef.current = top;
        persistedLibraryState.artistsMainScrollTop = top;
      } else {
        mainScrollRef.current = top;
        persistedLibraryState.mainScrollTop = top;
      }
    };

    mainEl.addEventListener('scroll', onMainScroll, { passive: true });

    let innerRaf = 0;
    let outerRaf = 0;
    if (!useAppStore.getState().focusLibraryAlbumId) {
      const targetTop = Math.max(
        0,
        selectedAlbumIdRef.current
          ? persistedLibraryState.level2MainScrollTop
          : tabRef.current === 'artists' && !selectedArtistKeyRef.current
            ? persistedLibraryState.artistsMainScrollTop
            : persistedLibraryState.mainScrollTop,
      );
      const apply = () => {
        mainEl.scrollTo({ top: targetTop, behavior: 'instant' });
        if (mainEl.scrollTop !== targetTop) {
          mainEl.scrollTop = targetTop;
        }
      };
      outerRaf = window.requestAnimationFrame(() => {
        apply();
        innerRaf = window.requestAnimationFrame(() => {
          apply();
          isRestoringMainScrollRef.current = false;
        });
      });
    } else {
      isRestoringMainScrollRef.current = false;
    }

    return () => {
      mainEl.removeEventListener('scroll', onMainScroll);
      if (outerRaf) window.cancelAnimationFrame(outerRaf);
      if (innerRaf) window.cancelAnimationFrame(innerRaf);
    };
  }, []);

  // Ensure persisted Level-2 selectedAlbumId loads its tracks on remount (or falls back cleanly if removed)
  useEffect(() => {
    if (!selectedAlbumId) return;
    if (localAlbums.length > 0 && !localAlbums.some((a) => a.id === selectedAlbumId)) {
      setSelectedAlbumId(null);
      return;
    }
    if (!albumTracksById[selectedAlbumId] && loadingTracksFor !== selectedAlbumId) {
      setLoadingTracksFor(selectedAlbumId);
      void loadAlbumTracks(selectedAlbumId).finally(() => {
        setLoadingTracksFor((cur) => (cur === selectedAlbumId ? null : cur));
      });
    }
  }, [selectedAlbumId, localAlbums, albumTracksById, loadingTracksFor, loadAlbumTracks]);

  // Scroll #hiresdesk-main-scroll cleanly to top when user explicitly changes browse filters/tabs
  useEffect(() => {
    const nextKey = `${tab}|${formatFilter}|${highResOnly ? '1' : '0'}|${unplayedOnly ? '1' : '0'}|${sortBy}|${viewMode}|${deferredQuery}`;
    if (prevBrowseFilterKeyRef.current === nextKey) return;
    prevBrowseFilterKeyRef.current = nextKey;
    mainScrollRef.current = 0;
    persistedLibraryState.mainScrollTop = 0;
    gridScrollRef.current = 0;
    listScrollRef.current = 0;
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl && !selectedAlbumIdRef.current) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
      if (mainEl.scrollTop !== 0) mainEl.scrollTop = 0;
    }
  }, [
    tab,
    formatFilter,
    highResOnly,
    unplayedOnly,
    sortBy,
    viewMode,
    deferredQuery,
    gridScrollRef,
    listScrollRef,
  ]);

  const handleBackToAlbums = useCallback(() => {
    setAlbumMoreMenuOpen(false);
    setSelectedAlbumId(null);
    setSelectedDiscFilter('ALL');
    level2MainScrollRef.current = 0;
    persistedLibraryState.level2MainScrollTop = 0;
    persistedLibraryVirtualScroll.detailTracks.current = 0;
    setRestoreScrollToken((t) => t + 1);
    const savedMainTop = Math.max(0, mainScrollRef.current || 0);
    isRestoringMainScrollRef.current = true;
    window.requestAnimationFrame(() => {
      const mainEl = document.getElementById('hiresdesk-main-scroll');
      if (mainEl) {
        mainEl.scrollTo({ top: savedMainTop, behavior: 'instant' });
        if (mainEl.scrollTop !== savedMainTop) {
          mainEl.scrollTop = savedMainTop;
        }
      }
      window.requestAnimationFrame(() => {
        isRestoringMainScrollRef.current = false;
      });
    });
  }, []);

  const handleSelectArtist = useCallback((group: ArtistGroup) => {
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      artistsMainScrollRef.current = mainEl.scrollTop;
      persistedLibraryState.artistsMainScrollTop = mainEl.scrollTop;
    }
    mainScrollRef.current = 0;
    persistedLibraryState.mainScrollTop = 0;
    setSelectedAlbumId(null);
    setSelectedArtistKey(group.key);
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
  }, []);

  const handleBackToArtists = useCallback(() => {
    setAlbumMoreMenuOpen(false);
    setSelectedAlbumId(null);
    setSelectedDiscFilter('ALL');
    setSelectedArtistKey(null);
    setRestoreArtistsScrollToken((t) => t + 1);
    const savedArtistsTop = Math.max(0, artistsMainScrollRef.current || 0);
    isRestoringMainScrollRef.current = true;
    window.requestAnimationFrame(() => {
      const mainEl = document.getElementById('hiresdesk-main-scroll');
      if (mainEl) {
        mainEl.scrollTo({ top: savedArtistsTop, behavior: 'instant' });
        if (mainEl.scrollTop !== savedArtistsTop) {
          mainEl.scrollTop = savedArtistsTop;
        }
      }
      window.requestAnimationFrame(() => {
        isRestoringMainScrollRef.current = false;
      });
    });
  }, []);

  const handleSwitchArtistDimension = useCallback(
    (next: ArtistDimension) => {
      if (next === artistDimension) return;
      setArtistDimension(next);
      setSelectedArtistKey(null);
      setSelectedAlbumId(null);
      setActiveAlphaBucket(null);
      artistsGridScrollRef.current = 0;
      artistsMainScrollRef.current = 0;
      persistedLibraryState.artistsMainScrollTop = 0;
      const mainEl = document.getElementById('hiresdesk-main-scroll');
      if (mainEl) {
        mainEl.scrollTo({ top: 0, behavior: 'instant' });
      }
    },
    [artistDimension, artistsGridScrollRef],
  );

  const loadFolderBrowse = useCallback(
    async (folderPath: string | null, force = false) => {
      const cacheKey = folderPath ?? '__ROOTS__';
      if (!force && folderBrowseCacheRef.current.has(cacheKey)) {
        setFolderBrowseData(folderBrowseCacheRef.current.get(cacheKey)!);
        setFolderBrowseError(null);
        setFolderBrowseLoading(false);
        return;
      }
      const seq = ++folderBrowseSeqRef.current;
      setFolderBrowseLoading(true);
      setFolderBrowseError(null);
      try {
        const res = await tauriApi.libraryBrowseFolders(folderPath);
        if (folderBrowseSeqRef.current !== seq) return;
        folderBrowseCacheRef.current.set(cacheKey, res);
        setFolderBrowseData(res);
        setFolderBrowseError(null);
      } catch (err) {
        if (folderBrowseSeqRef.current !== seq) return;
        setFolderBrowseError(parseIpcError(err).message);
      } finally {
        if (folderBrowseSeqRef.current === seq) {
          setFolderBrowseLoading(false);
        }
      }
    },
    [],
  );

  const handleNavigateFolder = useCallback((nextPath: string | null) => {
    setCurrentFolderPath(nextPath);
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
  }, []);

  const handlePlayFolder = useCallback(
    async (folderPath: string) => {
      if (!folderPath || playingFolderPath) return;
      setPlayingFolderPath(folderPath);
      try {
        const nextPlayback = await tauriApi.libraryPlayFolder(folderPath);
        setPlaybackFromEvent(nextPlayback);
      } catch (err) {
        pushToast({
          tone: 'error',
          title: '播放目录失败',
          description: parseIpcError(err).message,
        });
      } finally {
        setPlayingFolderPath((cur) => (cur === folderPath ? null : cur));
      }
    },
    [playingFolderPath, setPlaybackFromEvent, pushToast],
  );

  const handleOpenSelectedAlbumBooklet = useCallback(async () => {
    if (!selectedAlbum || !selectedAlbumBooklets) return;
    if (selectedAlbumBooklets.bookletPdfs.length > 0) {
      try {
        await tauriApi.systemOpenFile(selectedAlbumBooklets.bookletPdfs[0].path);
      } catch (err) {
        pushToast({
          tone: 'error',
          title: '无法打开内页画册',
          description: parseIpcError(err).message,
        });
      }
      return;
    }
    if (selectedAlbumBooklets.bookletImages.length > 0) {
      if (currentPlayingAlbumId !== selectedAlbum.id) {
        await playAlbum(selectedAlbum.id);
      }
      setNowPlayingOpen(true);
    }
  }, [
    selectedAlbum,
    selectedAlbumBooklets,
    currentPlayingAlbumId,
    playAlbum,
    setNowPlayingOpen,
    pushToast,
  ]);

  // Capture-phase Escape isolation for page-local inline dialogs, More popover & context menu
  useEffect(() => {
    if (
      !albumMoreMenuOpen &&
      !contextMenu &&
      !playlistPickerTrackIds &&
      !deleteTarget &&
      !editingAlbum
    ) {
      return;
    }
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      const activeOwnModalEl = playlistPickerTrackIds
        ? playlistPickerModalRef.current
        : deleteTarget
          ? deleteModalRef.current
          : editingAlbum
            ? editMetaModalRef.current
            : null;
      if (activeOwnModalEl) {
        if (!isTopMostModal(activeOwnModalEl)) return;
      } else if (document.querySelector(TOP_MODAL_DOM_SELECTOR)) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (albumMoreMenuOpen) {
        setAlbumMoreMenuOpen(false);
        return;
      }
      if (contextMenu) {
        setContextMenu(null);
        return;
      }
      if (playlistPickerTrackIds) {
        if (!pickerSubmitting) {
          setPlaylistPickerTrackIds(null);
        }
        return;
      }
      if (deleteTarget) {
        if (!deleting) {
          setDeleteTarget(null);
        }
        return;
      }
      if (editingAlbum) {
        if (!savingMeta) {
          setEditingAlbum(null);
        }
      }
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [
    albumMoreMenuOpen,
    contextMenu,
    playlistPickerTrackIds,
    pickerSubmitting,
    deleteTarget,
    deleting,
    editingAlbum,
    savingMeta,
  ]);

  useEffect(() => {
    const isEditableTarget = (target: EventTarget | null): boolean => {
      if (!(target instanceof HTMLElement)) return false;
      const tag = target.tagName;
      return (
        tag === 'INPUT' ||
        tag === 'TEXTAREA' ||
        tag === 'SELECT' ||
        target.isContentEditable
      );
    };

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;

      if (e.key === 'Escape') {
        const st = useAppStore.getState();
        if (
          contextMenu ||
          playlistPickerTrackIds ||
          deleteTarget ||
          editingAlbum ||
          coverTarget ||
          coverRematchModalOpen ||
          batchMetaModalOpen ||
          batchPurityModalOpen ||
          duplicateEditionsModalOpen ||
          smartModalOpen ||
          st.queueDrawerOpen ||
          st.nowPlayingOpen ||
          st.detailOpen ||
          document.querySelector('[data-top-modal="true"], [role="dialog"], [aria-modal="true"]')
        ) {
          return;
        }
        if (renamingPlaylistId && !savingPlaylistRename) {
          e.preventDefault();
          e.stopPropagation();
          setRenamingPlaylistId(null);
          return;
        }
        if (isEditableTarget(e.target)) {
          return;
        }
        // Defer to BatchActionBar's Escape handler (which cancels inline confirm first, then calls onClear)
        if (selectedAlbumId) {
          if (detailTrackSelection.selectedCount > 0) {
            return;
          }
          e.preventDefault();
          e.stopPropagation();
          handleBackToAlbums();
          return;
        }
        if (tab === 'artists' && selectedArtistKey) {
          e.preventDefault();
          e.stopPropagation();
          handleBackToArtists();
          return;
        }
        if (tab === 'folders') {
          if (folderTrackSelection.selectedCount > 0) {
            return;
          }
          if (currentFolderPath !== null) {
            e.preventDefault();
            e.stopPropagation();
            handleNavigateFolder(folderBrowseData?.parentPath ?? null);
            return;
          }
        }
        if (tab === 'tracks' && allTrackSelection.selectedCount > 0) {
          return;
        }
        if (tab === 'favorites' && favTrackSelection.selectedCount > 0) {
          return;
        }
        if (tab === 'playlists') {
          if (playlistTrackSelection.selectedCount > 0 || smartTrackSelection.selectedCount > 0) {
            return;
          }
          if (playlistSelection.selectedCount > 0) {
            e.preventDefault();
            e.stopPropagation();
            if (confirmBatchDeletePlaylists) {
              setConfirmBatchDeletePlaylists(false);
            } else {
              playlistSelection.clearSelection();
            }
            return;
          }
        }
        if (albumSelection.selectedCount > 0) {
          return;
        }
        if (albumBatchMode) {
          e.preventDefault();
          e.stopPropagation();
          setAlbumBatchMode(false);
        }
        return;
      }

      if (
        e.altKey &&
        e.key === 'ArrowLeft' &&
        !deleteTarget &&
        !editingAlbum &&
        !coverTarget &&
        !playlistPickerTrackIds &&
        !smartModalOpen
      ) {
        if (selectedAlbumId) {
          e.preventDefault();
          handleBackToAlbums();
        } else if (tab === 'artists' && selectedArtistKey) {
          e.preventDefault();
          handleBackToArtists();
        } else if (tab === 'folders' && currentFolderPath !== null) {
          e.preventDefault();
          handleNavigateFolder(folderBrowseData?.parentPath ?? null);
        }
      }
    };

    const handleMouseUp = (e: MouseEvent) => {
      if (
        e.button === 3 &&
        !deleteTarget &&
        !editingAlbum &&
        !coverTarget &&
        !playlistPickerTrackIds &&
        !smartModalOpen
      ) {
        if (selectedAlbumId) {
          e.preventDefault();
          handleBackToAlbums();
        } else if (tab === 'artists' && selectedArtistKey) {
          e.preventDefault();
          handleBackToArtists();
        } else if (tab === 'folders' && currentFolderPath !== null) {
          e.preventDefault();
          handleNavigateFolder(folderBrowseData?.parentPath ?? null);
        }
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('mouseup', handleMouseUp);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('mouseup', handleMouseUp);
    };
  }, [
    contextMenu,
    playlistPickerTrackIds,
    deleteTarget,
    editingAlbum,
    coverTarget,
    coverRematchModalOpen,
    batchMetaModalOpen,
    batchPurityModalOpen,
    duplicateEditionsModalOpen,
    smartModalOpen,
    renamingPlaylistId,
    savingPlaylistRename,
    selectedAlbumId,
    selectedArtistKey,
    currentFolderPath,
    folderBrowseData?.parentPath,
    detailTrackSelection.selectedCount,
    folderTrackSelection.selectedCount,
    handleBackToAlbums,
    handleBackToArtists,
    handleNavigateFolder,
    tab,
    allTrackSelection.selectedCount,
    favTrackSelection.selectedCount,
    playlistTrackSelection.selectedCount,
    smartTrackSelection.selectedCount,
    playlistSelection,
    confirmBatchDeletePlaylists,
    albumSelection.selectedCount,
    albumBatchMode,
  ]);

  useEffect(() => {
    if (tab === 'favorites') {
      void refreshFavoriteTracks();
    } else if (tab === 'tracks') {
      void refreshAllLocalTracks();
    } else if (tab === 'history') {
      setHistoryLoading(true);
      void refreshPlayHistory().finally(() => setHistoryLoading(false));
      if (
        allLocalTracks.length === 0 &&
        !allTracksLoading &&
        historyAutoLoadedTracksForCountRef.current !== localAlbums.length
      ) {
        historyAutoLoadedTracksForCountRef.current = localAlbums.length;
        void refreshAllLocalTracks();
      }
    }
  }, [
    tab,
    refreshFavoriteTracks,
    refreshAllLocalTracks,
    refreshPlayHistory,
    allLocalTracks.length,
    allTracksLoading,
    localAlbums.length,
  ]);

  useEffect(() => {
    if (tab === 'folders') {
      void loadFolderBrowse(currentFolderPath, false);
    }
  }, [tab, currentFolderPath, loadFolderBrowse]);

  // Invalidate cached folder tree when library album count changes
  useEffect(() => {
    folderBrowseCacheRef.current.clear();
    if (tabRef.current === 'folders') {
      void loadFolderBrowse(currentFolderPath, true);
    }
  }, [localAlbums.length, currentFolderPath, loadFolderBrowse]);

  // Reset selectedArtistKey if that group disappears after album deletion or dimension change
  useEffect(() => {
    if (selectedArtistKey && localAlbums.length > 0 && !selectedArtistGroup) {
      setSelectedArtistKey(null);
    }
  }, [selectedArtistKey, localAlbums.length, selectedArtistGroup]);

  useEffect(() => {
    setTrackFavoriteOverrides({});
  }, [allLocalTracks]);

  useEffect(() => {
    if (!localScanning && !libraryScanProgress?.running) {
      setCancellingScan(false);
    }
  }, [localScanning, libraryScanProgress?.running]);

  useEffect(() => {
    if (!focusLibraryAlbumId) return;
    const matched = localAlbums.find((a) => a.id === focusLibraryAlbumId);
    if (!matched) return;
    setTab('albums');
    setAlbumBatchMode(false);
    albumSelection.clearSelection();
    setSelectedAlbumId(focusLibraryAlbumId);
    setLastViewedAlbumId(focusLibraryAlbumId);
    setSelectedDiscFilter('ALL');
    level2MainScrollRef.current = 0;
    persistedLibraryState.level2MainScrollTop = 0;
    persistedLibraryVirtualScroll.detailTracks.current = 0;
    void loadAlbumTracks(focusLibraryAlbumId);
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
    setFocusLibraryAlbumId(null);
  }, [
    focusLibraryAlbumId,
    localAlbums,
    loadAlbumTracks,
    setFocusLibraryAlbumId,
    albumSelection.clearSelection,
  ]);

  const getAlbumAlphaKey = useCallback(
    (album: LocalAlbum) => (sortBy === 'artist' ? album.artist || album.title : album.title),
    [sortBy],
  );

  const alphaJumpMap = useMemo(
    () => buildAlphaJumpMap(filteredAlbums, getAlbumAlphaKey),
    [filteredAlbums, getAlbumAlphaKey],
  );

  const activeAlphaBuckets = useMemo(
    () => new Set<string>(alphaJumpMap.keys()),
    [alphaJumpMap],
  );

  const artistAlphaJumpMap = useMemo(
    () => buildAlphaJumpMap(artistGroups, (g) => g.name),
    [artistGroups],
  );

  const activeArtistAlphaBuckets = useMemo(
    () => new Set<string>(artistAlphaJumpMap.keys()),
    [artistAlphaJumpMap],
  );

  useEffect(() => {
    alphaJumpGuardUntilRef.current = 0;
    setActiveAlphaBucket(null);
  }, [tab, artistDimension, sortBy, viewMode, formatFilter, highResOnly, unplayedOnly, deferredQuery]);

  const isVirtualizedAlbumGrid = filteredAlbums.length > 60;
  const isVirtualizedArtistGrid = artistGroups.length > 60;

  const handleJumpToAlphaBucket = useCallback(
    (bucket: AlphaBucket) => {
      const isArtistTab = tab === 'artists' && !selectedArtistKey;
      const targetIdx = isArtistTab
        ? artistAlphaJumpMap.get(bucket)
        : alphaJumpMap.get(bucket);
      if (targetIdx === undefined) return;
      setActiveAlphaBucket(bucket);

      const now = performance.now();
      const scrollBehavior: ScrollBehavior =
        now - lastAlphaJumpAtRef.current < 180 ? 'auto' : 'smooth';
      lastAlphaJumpAtRef.current = now;
      alphaJumpGuardUntilRef.current = now + (scrollBehavior === 'smooth' ? 700 : 120);

      if (!isArtistTab && viewMode === 'list') {
        const listWrapper = albumListWrapperRef.current;
        const scrollEl = listWrapper?.firstElementChild as HTMLElement | null;
        if (scrollEl) {
          const maxScroll = Math.max(0, scrollEl.scrollHeight - scrollEl.clientHeight);
          const targetTop = Math.min(maxScroll, Math.max(0, targetIdx * 64));
          listScrollRef.current = targetTop;
          scrollEl.scrollTo({ top: targetTop, behavior: scrollBehavior });

          const mainEl = document.getElementById('hiresdesk-main-scroll');
          if (mainEl && listWrapper) {
            const mainRect = mainEl.getBoundingClientRect();
            const wrapRect = listWrapper.getBoundingClientRect();
            if (wrapRect.top > mainRect.bottom - 180) {
              const headerEl = pageRootRef.current?.querySelector('header');
              const headerOffset = headerEl ? headerEl.getBoundingClientRect().height + 16 : 136;
              const mainTargetTop = Math.max(
                0,
                mainEl.scrollTop + (wrapRect.top - mainRect.top) - headerOffset,
              );
              mainEl.scrollTo({ top: mainTargetTop, behavior: scrollBehavior });
            }
          }
          return;
        }
      }

      const wrapper = isArtistTab ? artistGridWrapperRef.current : albumGridWrapperRef.current;
      const isVirtualized = isArtistTab ? isVirtualizedArtistGrid : isVirtualizedAlbumGrid;
      const targetScrollRef = isArtistTab ? artistsGridScrollRef : gridScrollRef;
      const metaHeight = isArtistTab ? 82 : 98;

      if (isVirtualized && wrapper) {
        const scrollEl = wrapper.firstElementChild as HTMLElement | null;
        if (scrollEl) {
          const contentEl = scrollEl.firstElementChild as HTMLElement | null;
          const effectiveWidth = contentEl?.clientWidth || scrollEl.clientWidth || 960;
          const minItemWidth = 185;
          const gap = 16;
          const minColumns = 2;
          const maxColumns = 6;
          const rawCols = Math.floor((effectiveWidth + gap) / (minItemWidth + gap));
          const cols = Math.max(minColumns, Math.min(maxColumns, rawCols || minColumns));
          const colWidth = Math.max(120, (effectiveWidth - gap * (cols - 1)) / cols);
          const cardHeight = Math.ceil(colWidth + metaHeight);
          const rowStride = cardHeight + gap;
          const targetRow = Math.floor(targetIdx / cols);
          const maxScroll = Math.max(0, scrollEl.scrollHeight - scrollEl.clientHeight);
          const targetTop = Math.min(maxScroll, Math.max(0, targetRow * rowStride));
          targetScrollRef.current = targetTop;
          scrollEl.scrollTo({ top: targetTop, behavior: scrollBehavior });

          const mainEl = document.getElementById('hiresdesk-main-scroll');
          if (mainEl) {
            const mainRect = mainEl.getBoundingClientRect();
            const wrapRect = wrapper.getBoundingClientRect();
            if (wrapRect.top > mainRect.bottom - 180) {
              const headerEl = pageRootRef.current?.querySelector('header');
              const headerOffset = headerEl ? headerEl.getBoundingClientRect().height + 16 : 136;
              const mainTargetTop = Math.max(
                0,
                mainEl.scrollTop + (wrapRect.top - mainRect.top) - headerOffset,
              );
              mainEl.scrollTo({ top: mainTargetTop, behavior: scrollBehavior });
            }
          }
          return;
        }
      }

      const mainEl = document.getElementById('hiresdesk-main-scroll');
      let cardEl: HTMLElement | null = null;
      if (isArtistTab) {
        const targetArtist = artistGroups[targetIdx];
        if (targetArtist) {
          const cards = (wrapper ?? document).querySelectorAll<HTMLElement>('[data-artist-key]');
          for (let i = 0; i < cards.length; i += 1) {
            if (cards[i].dataset.artistKey === targetArtist.key) {
              cardEl = cards[i];
              break;
            }
          }
        }
      } else {
        const targetAlbum = filteredAlbums[targetIdx];
        if (targetAlbum) {
          const cards = (wrapper ?? document).querySelectorAll<HTMLElement>('[data-album-id]');
          for (let i = 0; i < cards.length; i += 1) {
            if (cards[i].dataset.albumId === targetAlbum.id) {
              cardEl = cards[i];
              break;
            }
          }
        }
      }
      if (!cardEl) {
        cardEl = (wrapper ?? document).querySelector<HTMLElement>(
          `[data-alpha-bucket="${bucket}"]`,
        );
      }

      if (cardEl && mainEl) {
        const mainRect = mainEl.getBoundingClientRect();
        const cardRect = cardEl.getBoundingClientRect();
        const headerEl = pageRootRef.current?.querySelector('header');
        const headerOffset = headerEl ? headerEl.getBoundingClientRect().height + 16 : 136;
        const nextTop = Math.max(
          0,
          mainEl.scrollTop + (cardRect.top - mainRect.top) - headerOffset,
        );
        mainEl.scrollTo({ top: nextTop, behavior: scrollBehavior });
      } else if (cardEl) {
        cardEl.scrollIntoView({ behavior: scrollBehavior, block: 'start' });
      } else if (mainEl && wrapper) {
        const wrapWidth = wrapper.clientWidth || 960;
        const cols = Math.max(2, Math.min(6, Math.floor((wrapWidth + 16) / (185 + 16)) || 2));
        const colWidth = Math.max(120, (wrapWidth - 16 * (cols - 1)) / cols);
        const rowStride = Math.ceil(colWidth + metaHeight) + 16;
        const mainRect = mainEl.getBoundingClientRect();
        const wrapRect = wrapper.getBoundingClientRect();
        const headerEl = pageRootRef.current?.querySelector('header');
        const headerOffset = headerEl ? headerEl.getBoundingClientRect().height + 16 : 136;
        const gridTopInMain = mainEl.scrollTop + (wrapRect.top - mainRect.top) - headerOffset;
        const nextTop = Math.max(0, gridTopInMain + Math.floor(targetIdx / cols) * rowStride);
        mainEl.scrollTo({ top: nextTop, behavior: scrollBehavior });
      }
    },
    [
      tab,
      selectedArtistKey,
      artistAlphaJumpMap,
      alphaJumpMap,
      isVirtualizedArtistGrid,
      isVirtualizedAlbumGrid,
      viewMode,
      artistsGridScrollRef,
      gridScrollRef,
      listScrollRef,
      artistGroups,
      filteredAlbums,
    ],
  );

  const reloadPlaylistTracks = useCallback(async (playlistId: string) => {
    const seq = ++playlistTracksSeqRef.current;
    try {
      const tracks = await tauriApi.libraryGetPlaylistTracks(playlistId);
      if (
        playlistTracksSeqRef.current !== seq ||
        selectedPlaylistIdRef.current !== playlistId
      ) {
        return;
      }
      setPlaylistTracks(tracks);
    } catch {
      // ignore
    }
  }, []);

  useEffect(() => {
    if (tab === 'playlists') {
      void loadSmartPlaylists();
    }
  }, [tab, loadSmartPlaylists]);

  useEffect(() => {
    if (
      selectedSmartId &&
      smartPlaylists.length > 0 &&
      !smartPlaylists.some((sp) => sp.id === selectedSmartId)
    ) {
      setSelectedSmartId(null);
      setSmartEval(null);
    }
  }, [selectedSmartId, smartPlaylists]);

  useEffect(() => {
    if (tab === 'playlists' && !selectedSmartId && !selectedPlaylistId) {
      if (smartPlaylists.length > 0) {
        setSelectedSmartId(smartPlaylists[0].id);
      } else if (playlists.length > 0) {
        setSelectedPlaylistId(playlists[0].id);
      }
    }
  }, [tab, smartPlaylists, playlists, selectedSmartId, selectedPlaylistId]);

  useEffect(() => {
    if (tab !== 'playlists' || !selectedSmartId || selectedAlbumId) {
      if (!selectedSmartId) {
        setSmartEval(null);
        setSmartEvalError(null);
        setSmartEvalLoading(false);
      }
      return;
    }
    const seq = ++smartEvalSeqRef.current;
    setSmartEvalLoading(true);
    setSmartEvalError(null);
    tauriApi
      .smartPlaylistEvaluate(selectedSmartId)
      .then((res) => {
        if (smartEvalSeqRef.current !== seq) return;
        setSmartEval(res);
        setSmartEvalLoading(false);
        setSmartEvalError(null);
      })
      .catch((err) => {
        if (smartEvalSeqRef.current !== seq) return;
        setSmartEval(null);
        setSmartEvalLoading(false);
        setSmartEvalError(parseIpcError(err).message);
      });
  }, [tab, selectedSmartId, selectedAlbumId, smartEvalTick, localAlbums]);

  useEffect(() => {
    const seq = ++playlistTracksSeqRef.current;
    if (!selectedPlaylistId) {
      setPlaylistTracks([]);
      setPlaylistLoading(false);
      return;
    }
    setPlaylistLoading(true);
    tauriApi
      .libraryGetPlaylistTracks(selectedPlaylistId)
      .then((tracks) => {
        if (playlistTracksSeqRef.current !== seq) return;
        setPlaylistTracks(tracks);
        setPlaylistLoading(false);
      })
      .catch(() => {
        if (playlistTracksSeqRef.current !== seq) return;
        setPlaylistLoading(false);
      });
  }, [selectedPlaylistId]);

  const handleOpenFolder = useCallback(
    async (folderPath: string) => {
      try {
        await tauriApi.systemOpenFolder(folderPath);
      } catch (err) {
        pushToast({
          tone: 'error',
          title: '无法打开目录',
          description: parseIpcError(err).message,
        });
      }
    },
    [pushToast],
  );

  const handleSelectAlbum = async (album: LocalAlbum) => {
    if (selectedAlbumId === album.id) {
      handleBackToAlbums();
      return;
    }
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      mainScrollRef.current = mainEl.scrollTop;
      persistedLibraryState.mainScrollTop = mainEl.scrollTop;
    }
    level2MainScrollRef.current = 0;
    persistedLibraryState.level2MainScrollTop = 0;
    persistedLibraryVirtualScroll.detailTracks.current = 0;
    setSelectedAlbumId(album.id);
    setLastViewedAlbumId(album.id);
    setSelectedDiscFilter('ALL');
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
    if (!albumTracksById[album.id]) {
      setLoadingTracksFor(album.id);
      try {
        await loadAlbumTracks(album.id);
      } finally {
        setLoadingTracksFor((cur) => (cur === album.id ? null : cur));
      }
    }
  };

  const handleAlbumCardOrRowClick = (
    e: React.MouseEvent,
    album: LocalAlbum,
    index: number,
  ) => {
    if (e.ctrlKey || e.metaKey || e.shiftKey) {
      e.preventDefault();
      if (tab === 'favorites' && favTrackSelection.selectedCount > 0) {
        favTrackSelection.clearSelection();
      }
      if (!albumBatchMode) {
        setAlbumBatchMode(true);
      }
      albumSelection.toggleItem(album.id, index, e.shiftKey);
      return;
    }
    if (albumBatchMode) {
      if (tab === 'favorites' && favTrackSelection.selectedCount > 0) {
        favTrackSelection.clearSelection();
      }
      albumSelection.toggleItem(album.id, index, false);
      return;
    }
    void handleSelectAlbum(album);
  };

  const handleAddFolder = async () => {
    const picked = await pickFolder('添加本地音乐目录');
    if (picked) {
      await addLibraryFolder(picked);
    }
  };

  const handleCancelScan = async () => {
    if (cancellingScan) return;
    setCancellingScan(true);
    try {
      await cancelLibraryScan();
    } finally {
      setCancellingScan(false);
    }
  };

  const handlePruneMissingLibrary = async () => {
    if (pruningLibrary || localScanning) return;
    setPruningLibrary(true);
    try {
      const res = await pruneMissingLibrary();
      if (res && tab === 'tracks') {
        void refreshAllLocalTracks();
      }
    } finally {
      setPruningLibrary(false);
    }
  };

  const handleImportPlaylistM3u8 = async () => {
    if (importingM3u8) return;
    setImportingM3u8(true);
    try {
      const res = await importPlaylistM3u8();
      if (res?.playlistId) {
        setSelectedSmartId(null);
        if (selectedPlaylistId === res.playlistId) {
          void reloadPlaylistTracks(res.playlistId);
        } else {
          setSelectedPlaylistId(res.playlistId);
        }
      }
    } finally {
      setImportingM3u8(false);
    }
  };

  const handleExportPlaylistM3u8 = async (playlistId: string, playlistName: string) => {
    if (exportingM3u8) return;
    setExportingM3u8(true);
    try {
      await exportPlaylistM3u8(playlistId, playlistName);
    } finally {
      setExportingM3u8(false);
    }
  };

  const openEditAlbumMetaModal = (album: LocalAlbum) => {
    setEditingAlbum(album);
    setMetaForm({
      title: album.title,
      artist: album.artist,
      renameFolder: false,
      newFolderName: getPathBasename(album.folderPath),
      updateEmbeddedTags: true,
    });
  };

  const handleSubmitEditAlbumMeta = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingAlbum || savingMeta) return;
    const trimmedTitle = metaForm.title.trim();
    if (!trimmedTitle) {
      pushToast({ tone: 'warning', title: '专辑标题不能为空' });
      return;
    }
    if (metaForm.renameFolder && !metaForm.newFolderName.trim()) {
      pushToast({ tone: 'warning', title: '新文件夹名称不能为空' });
      return;
    }
    setSavingMeta(true);
    try {
      const updated = await updateLocalAlbumMeta({
        albumId: editingAlbum.id,
        title: trimmedTitle,
        artist: metaForm.artist.trim(),
        renameFolder: metaForm.renameFolder,
        newFolderName: metaForm.renameFolder ? metaForm.newFolderName.trim() : null,
        updateEmbeddedTags: metaForm.updateEmbeddedTags,
      });
      if (updated) {
        setEditingAlbum(null);
      }
    } finally {
      setSavingMeta(false);
    }
  };

  const handleCreatePlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = newPlaylistName.trim();
    if (!trimmed) return;
    setCreatingPlaylist(true);
    try {
      const created = await tauriApi.libraryCreatePlaylist(trimmed);
      setNewPlaylistName('');
      await refreshPlaylists();
      setSelectedSmartId(null);
      setSelectedPlaylistId(created.id);
      pushToast({ tone: 'success', title: `已创建歌单「${created.name}」` });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '创建歌单失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setCreatingPlaylist(false);
    }
  };

  const handleDeletePlaylist = async (playlistId: string, name: string) => {
    try {
      await tauriApi.libraryDeletePlaylist(playlistId);
      await refreshPlaylists();
      if (selectedPlaylistId === playlistId) {
        setSelectedPlaylistId(null);
      }
      pushToast({ tone: 'info', title: `已删除歌单「${name}」` });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '删除歌单失败',
        description: parseIpcError(err).message,
      });
    }
  };

  const startRenamePlaylist = (playlistId: string, currentName: string) => {
    setRenamingPlaylistId(playlistId);
    setRenamePlaylistDraft(currentName);
  };

  const handleSubmitRenamePlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!renamingPlaylistId || savingPlaylistRename) return;
    const trimmed = renamePlaylistDraft.trim();
    if (!trimmed) {
      pushToast({ tone: 'warning', title: '歌单名称不能为空' });
      return;
    }
    setSavingPlaylistRename(true);
    try {
      await renamePlaylist(renamingPlaylistId, trimmed);
      setRenamingPlaylistId(null);
    } finally {
      setSavingPlaylistRename(false);
    }
  };

  const handleDeduplicateActivePlaylist = async () => {
    if (!selectedPlaylistId || deduplicatingPlaylist) return;
    setDeduplicatingPlaylist(true);
    try {
      await deduplicatePlaylist(selectedPlaylistId);
      await reloadPlaylistTracks(selectedPlaylistId);
      playlistTrackSelection.clearSelection();
    } finally {
      setDeduplicatingPlaylist(false);
    }
  };

  const handleMovePlaylistTrackOrder = useCallback(
    async (index: number, direction: 'up' | 'down' | 'top') => {
      if (!selectedPlaylistId) return;
      if (index < 0 || index >= playlistTracks.length) return;
      let targetIndex = index;
      if (direction === 'top') targetIndex = 0;
      else if (direction === 'up') targetIndex = Math.max(0, index - 1);
      else if (direction === 'down') targetIndex = Math.min(playlistTracks.length - 1, index + 1);
      if (targetIndex === index) return;

      const nextTracks = [...playlistTracks];
      const [moved] = nextTracks.splice(index, 1);
      nextTracks.splice(targetIndex, 0, moved);
      setPlaylistTracks(nextTracks);

      try {
        await reorderPlaylistTracks(
          selectedPlaylistId,
          nextTracks.map((t) => t.id),
        );
      } catch {
        await reloadPlaylistTracks(selectedPlaylistId);
      }
    },
    [selectedPlaylistId, playlistTracks, reorderPlaylistTracks, reloadPlaylistTracks],
  );

  const handleBatchExportSelectedPlaylists = async () => {
    if (batchPlaylistBusy || playlistSelection.selectedCount === 0) return;
    const destDir = await pickFolder('选择歌单批量导出 .m3u8 目录');
    if (!destDir) return;
    setBatchPlaylistBusy(true);
    try {
      await batchExportPlaylistsM3u8(playlistSelection.selectedIds, destDir);
    } finally {
      setBatchPlaylistBusy(false);
    }
  };

  const handleBatchDeleteSelectedPlaylists = async () => {
    if (batchPlaylistBusy || playlistSelection.selectedCount === 0) return;
    const idsToDelete = [...playlistSelection.selectedIds];
    setBatchPlaylistBusy(true);
    try {
      await batchDeletePlaylists(idsToDelete);
      if (selectedPlaylistId && idsToDelete.includes(selectedPlaylistId)) {
        setSelectedPlaylistId(null);
      }
      playlistSelection.clearSelection();
      setConfirmBatchDeletePlaylists(false);
    } finally {
      setBatchPlaylistBusy(false);
    }
  };

  const handleRemoveFromPlaylist = useCallback(
    async (playlistId: string, trackId: string) => {
      try {
        await tauriApi.libraryRemoveFromPlaylist(playlistId, trackId);
        setPlaylistTracks((prev) => prev.filter((t) => t.id !== trackId));
        await refreshPlaylists();
      } catch (err) {
        pushToast({
          tone: 'error',
          title: '移除曲目失败',
          description: parseIpcError(err).message,
        });
      }
    },
    [refreshPlaylists, pushToast],
  );

  const handleBatchRemoveFromActivePlaylist = useCallback(async () => {
    if (!selectedPlaylistId || playlistTrackSelection.selectedCount === 0) return;
    const ids = [...playlistTrackSelection.selectedIds];
    await batchRemoveTracksFromPlaylist(selectedPlaylistId, ids);
    await reloadPlaylistTracks(selectedPlaylistId);
    playlistTrackSelection.clearSelection();
  }, [
    selectedPlaylistId,
    playlistTrackSelection,
    batchRemoveTracksFromPlaylist,
    reloadPlaylistTracks,
  ]);

  const openBatchPlaylistPicker = useCallback(
    (trackIds: readonly string[]) => {
      const cleaned = Array.from(
        new Set(trackIds.filter((id) => Boolean(id) && !id.startsWith('dap::'))),
      );
      if (cleaned.length === 0) {
        pushToast({ tone: 'warning', title: '所选条目暂无可加入歌单的本地曲目' });
        return;
      }
      setPickerNewPlaylistName('');
      setPlaylistPickerTrackIds(cleaned);
    },
    [pushToast],
  );

  const handlePickExistingPlaylistForBatch = async (playlistId: string) => {
    if (!playlistPickerTrackIds || pickerSubmitting) return;
    setPickerSubmitting(true);
    try {
      await batchAddTracksToPlaylist(playlistId, playlistPickerTrackIds);
      if (selectedPlaylistId === playlistId) {
        await reloadPlaylistTracks(playlistId);
      }
      setPlaylistPickerTrackIds(null);
    } finally {
      setPickerSubmitting(false);
    }
  };

  const handleCreateAndBatchAddPlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!playlistPickerTrackIds || pickerSubmitting) return;
    const trimmed = pickerNewPlaylistName.trim();
    if (!trimmed) return;
    setPickerSubmitting(true);
    try {
      const created = await tauriApi.libraryCreatePlaylist(trimmed);
      await refreshPlaylists();
      await batchAddTracksToPlaylist(created.id, playlistPickerTrackIds);
      setPickerNewPlaylistName('');
      setPlaylistPickerTrackIds(null);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '新建歌单并添加曲目失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setPickerSubmitting(false);
    }
  };

  const collectTracksForAlbums = useCallback(
    async (albumsToLoad: readonly LocalAlbum[]): Promise<LocalTrack[]> => {
      const collected: LocalTrack[] = [];
      const chunkSize = 8;
      for (let i = 0; i < albumsToLoad.length; i += chunkSize) {
        const slice = albumsToLoad.slice(i, i + chunkSize);
        const chunkResults = await Promise.all(
          slice.map(async (alb) => {
            const cached = albumTracksById[alb.id];
            if (cached && cached.length > 0) return cached;
            try {
              return await tauriApi.libraryGetAlbumTracks(alb.id);
            } catch {
              return [];
            }
          }),
        );
        for (const tracks of chunkResults) {
          collected.push(...tracks);
        }
      }
      return collected;
    },
    [albumTracksById],
  );

  const handleBatchSyncTracksToDap = useCallback(
    async (trackIds: readonly string[]) => {
      const ids = Array.from(new Set(trackIds.filter((id) => Boolean(id) && !id.startsWith('dap::'))));
      if (ids.length === 0 || batchSyncingTracks) return;
      if (ids.length === 1) {
        await syncTrackToDap(ids[0]);
        return;
      }
      setBatchSyncingTracks(true);
      try {
        const res = await tauriApi.dapSyncToPlayer({
          deviceId: dapDeviceId ?? preferredDapDeviceId ?? null,
          storageId: dapTargetStorageId ?? null,
          targetRootDir: dapTargetRootDir || 'Music',
          localAlbumId: null,
          localTrackIds: ids,
          downloadTaskId: null,
          localPaths: null,
          destSubfolderName: null,
          overwriteExisting: false,
        });
        void refreshDapSnapshot();
        pushToast({
          tone: 'success',
          title: `已批量同步曲目至 ${res.deviceName}`,
          description: `写入 ${res.filesCopied} 个文件${
            res.filesSkipped > 0 ? `，跳过已存在 ${res.filesSkipped} 个` : ''
          }（${formatBytes(res.bytesTransferred)}）`,
        });
      } catch (err) {
        pushToast({
          tone: 'error',
          title: `批量同步曲目至${dapLabel}失败`,
          description: parseIpcError(err).message,
        });
      } finally {
        setBatchSyncingTracks(false);
      }
    },
    [
      batchSyncingTracks,
      syncTrackToDap,
      dapDeviceId,
      preferredDapDeviceId,
      dapTargetStorageId,
      dapTargetRootDir,
      refreshDapSnapshot,
      pushToast,
      dapLabel,
    ],
  );

  const openDeleteAlbumModal = (album: LocalAlbum) => {
    setAlsoDeleteFiles(true);
    setDeleteTarget({ kind: 'album', album });
  };

  const openDeleteTrackModal = useCallback((track: LocalTrack, albumTitle?: string) => {
    setAlsoDeleteFiles(true);
    setDeleteTarget({ kind: 'track', track, albumTitle });
  }, []);

  const openBatchDeleteAlbumsModal = useCallback((albumsToDelete: LocalAlbum[]) => {
    if (albumsToDelete.length === 0) return;
    setAlsoDeleteFiles(false);
    setDeleteTarget({ kind: 'batch-albums', albums: albumsToDelete });
  }, []);

  const openBatchDeleteTracksModal = useCallback((tracksToDelete: LocalTrack[]) => {
    if (tracksToDelete.length === 0) return;
    setAlsoDeleteFiles(false);
    setDeleteTarget({ kind: 'batch-tracks', tracks: tracksToDelete });
  }, []);

  const resolveAlbumTracksForAction = useCallback(
    async (album: LocalAlbum): Promise<LocalTrack[]> => {
      const cached = albumTracksById[album.id];
      if (cached && cached.length > 0) {
        return cached;
      }
      const loaded = await loadAlbumTracks(album.id);
      if (!loaded || loaded.length === 0) {
        pushToast({
          tone: 'warning',
          title: '专辑暂无可操作音轨',
          description: album.title,
        });
        return [];
      }
      return loaded;
    },
    [albumTracksById, loadAlbumTracks, pushToast],
  );

  const openAlbumContextMenu = (e: React.MouseEvent, album: LocalAlbum) => {
    e.preventDefault();
    e.stopPropagation();
    const isSyncingAlbum = Boolean(dapSyncingKeys[`album:${album.id}`]);
    setContextMenu({
      x: e.clientX,
      y: e.clientY,
      items: [
        {
          label: '播放专辑',
          icon: <Play className="w-3.5 h-3.5" />,
          onClick: () => void playAlbum(album.id),
        },
        {
          label: '下一首播放整张专辑',
          icon: <ListStart className="w-3.5 h-3.5" />,
          onClick: () => {
            void resolveAlbumTracksForAction(album).then((tracks) => {
              if (tracks.length > 0) {
                void playNextInQueue(tracks);
              }
            });
          },
        },
        {
          label: '加入播放队列',
          icon: <ListEnd className="w-3.5 h-3.5" />,
          onClick: () => {
            void resolveAlbumTracksForAction(album).then((tracks) => {
              if (tracks.length > 0) {
                void appendTracksToQueue(tracks);
              }
            });
          },
        },
        {
          label: '整张专辑加入歌单...',
          icon: <ListPlus className="w-3.5 h-3.5" />,
          onClick: () => {
            void resolveAlbumTracksForAction(album).then((tracks) => {
              if (tracks.length > 0) {
                openBatchPlaylistPicker(tracks.map((t) => t.id));
              }
            });
          },
        },
        {
          label: '重新匹配封面',
          icon: <Crosshair className="w-3.5 h-3.5" />,
          dividerBefore: true,
          disabled: Boolean(rematchingAlbumIds[album.id]),
          onClick: () => void rematchSingleLocalAlbumCover(album.id, false),
        },
        {
          label: '更换封面',
          icon: <ImageIcon className="w-3.5 h-3.5" />,
          onClick: () => setCoverTarget({ kind: 'local', album }),
        },
        {
          label: '编辑信息',
          icon: <Edit3 className="w-3.5 h-3.5" />,
          onClick: () => openEditAlbumMetaModal(album),
        },
        {
          label: album.isFavorite ? '取消收藏' : '收藏专辑',
          icon: <Heart className="w-3.5 h-3.5" />,
          onClick: () => void toggleAlbumFavorite(album.id),
        },
        {
          label: '音源检测',
          dividerBefore: true,
          onClick: () => {
            void resolveAlbumTracksForAction(album).then((tracks) => {
              const first = tracks[0];
              if (first?.filePath) {
                void inspectTrackPurity(first.filePath, album.title);
              }
            });
          },
        },
        {
          label: '同步到播放器',
          icon: <Smartphone className="w-3.5 h-3.5" />,
          disabled: isSyncingAlbum,
          onClick: () => void syncAlbumToDap(album.id),
        },
        {
          label: '打开所在目录',
          icon: <FolderOpen className="w-3.5 h-3.5" />,
          onClick: () => void handleOpenFolder(album.folderPath),
        },
        {
          label: '永久删除',
          icon: <Trash2 className="w-3.5 h-3.5" />,
          danger: true,
          dividerBefore: true,
          onClick: () => openDeleteAlbumModal(album),
        },
      ],
    });
  };

  const openTrackContextMenu = useCallback(
    (
      e: React.MouseEvent,
      track: LocalTrack,
      opts: {
        playAction: () => void;
        albumTitle?: string;
        folderPath?: string;
        onRemoveFromPlaylist?: () => void;
      },
    ) => {
      e.preventDefault();
      e.stopPropagation();
      const isSyncingTrack = Boolean(dapSyncingKeys[`track:${track.id}`]);
      const dirToOpen = opts.folderPath || getParentDir(track.filePath);
      const isFav =
        track.id in trackFavoriteOverrides
          ? trackFavoriteOverrides[track.id]
          : track.isFavorite;
      const items: ContextMenuItem[] = [
        {
          label: '播放此曲',
          icon: <Play className="w-3.5 h-3.5" />,
          onClick: opts.playAction,
        },
        {
          label: '下一首播放',
          icon: <ListStart className="w-3.5 h-3.5" />,
          onClick: () => void playNextInQueue([track]),
        },
        {
          label: '加入播放队列',
          icon: <ListEnd className="w-3.5 h-3.5" />,
          onClick: () => void appendTracksToQueue([track]),
        },
        {
          label: '加入歌单...',
          icon: <ListPlus className="w-3.5 h-3.5" />,
          dividerBefore: true,
          onClick: () => openBatchPlaylistPicker([track.id]),
        },
        {
          label: isFav ? '取消喜欢' : '喜欢这首歌',
          icon: <Heart className="w-3.5 h-3.5" />,
          onClick: () => {
            if (tab === 'tracks') {
              setTrackFavoriteOverrides((prev) => ({ ...prev, [track.id]: !isFav }));
            }
            void toggleTrackFavorite(track.id, track.albumId);
          },
        },
        {
          label: '音源检测',
          dividerBefore: true,
          onClick: () => void inspectTrackPurity(track.filePath, track.title),
        },
        {
          label: '设为 A/B 对比 [A 版]',
          icon: <GitCompare className="w-3.5 h-3.5" />,
          dividerBefore: true,
          onClick: () => void setAbCompareSlot('A', track.id),
        },
        {
          label: '设为 A/B 对比 [B 版]',
          icon: <GitCompare className="w-3.5 h-3.5" />,
          onClick: () => void setAbCompareSlot('B', track.id),
        },
      ];
      const cuePath = track.cuePath;
      if (cuePath && !cuePath.startsWith('sacd-iso://')) {
        items.push({
          label: 'CUE 无损分轨...',
          icon: <Scissors className="w-3.5 h-3.5" />,
          onClick: () => void openCueSplitModal(cuePath),
        });
      }
      if (track.filePath.toLowerCase().endsWith('.iso')) {
        items.push({
          label: 'SACD ISO 提取无损 DSF...',
          icon: <Download className="w-3.5 h-3.5" />,
          disabled: isSacdExportRunning,
          onClick: () => void extractSacdIsoToDsf(track.filePath),
        });
      }
      items.push(
        {
          label: '同步到播放器',
          icon: <Smartphone className="w-3.5 h-3.5" />,
          dividerBefore: true,
          disabled: isSyncingTrack,
          onClick: () => void syncTrackToDap(track.id),
        },
        {
          label: '打开所在目录',
          icon: <FolderOpen className="w-3.5 h-3.5" />,
          onClick: () => void handleOpenFolder(dirToOpen),
        },
      );
      if (opts.onRemoveFromPlaylist) {
        items.push({
          label: '从歌单移除',
          icon: <X className="w-3.5 h-3.5" />,
          dividerBefore: true,
          onClick: opts.onRemoveFromPlaylist,
        });
      }
      items.push({
        label: '永久删除',
        icon: <Trash2 className="w-3.5 h-3.5" />,
        danger: true,
        dividerBefore: !opts.onRemoveFromPlaylist,
        onClick: () => openDeleteTrackModal(track, opts.albumTitle),
      });
      setContextMenu({ x: e.clientX, y: e.clientY, items });
    },
    [
      tab,
      dapSyncingKeys,
      trackFavoriteOverrides,
      playNextInQueue,
      appendTracksToQueue,
      openBatchPlaylistPicker,
      inspectTrackPurity,
      setAbCompareSlot,
      openCueSplitModal,
      extractSacdIsoToDsf,
      isSacdExportRunning,
      toggleTrackFavorite,
      syncTrackToDap,
      handleOpenFolder,
      openDeleteTrackModal,
    ],
  );

  const handlePlayAllTracksItem = useCallback(
    (track: LocalTrack, index: number) => {
      const list = filteredAllTracksRef.current;
      if (list.length === 0) {
        void playTrack(track.id);
        return;
      }
      const maxQueue = 500;
      let queueIds: string[];
      if (list.length <= maxQueue) {
        queueIds = list.map((t) => t.id);
      } else {
        const start = Math.max(0, Math.min(index - 100, list.length - maxQueue));
        queueIds = list.slice(start, start + maxQueue).map((t) => t.id);
      }
      void playTrack(track.id, queueIds);
    },
    [playTrack],
  );

  const handleSyncTrackFromTable = useCallback(
    (track: LocalTrack) => {
      void syncTrackToDap(track.id);
    },
    [syncTrackToDap],
  );

  const handlePlayNextFromTable = useCallback(
    (track: LocalTrack) => {
      void playNextInQueue([track]);
    },
    [playNextInQueue],
  );

  const handleAppendQueueFromTable = useCallback(
    (track: LocalTrack) => {
      void appendTracksToQueue([track]);
    },
    [appendTracksToQueue],
  );

  const handleToggleTrackFavoriteFromTable = useCallback(
    (track: LocalTrack) => {
      if (tab === 'tracks') {
        setTrackFavoriteOverrides((prev) => {
          const currentFav = track.id in prev ? prev[track.id] : track.isFavorite;
          return { ...prev, [track.id]: !currentFav };
        });
      }
      void toggleTrackFavorite(track.id, track.albumId);
    },
    [tab, toggleTrackFavorite],
  );

  const handleDeleteTrackFromTable = useCallback(
    (track: LocalTrack) => {
      const matchedAlbum = albumById.get(track.albumId);
      setAlsoDeleteFiles(true);
      setDeleteTarget({ kind: 'track', track, albumTitle: matchedAlbum?.title });
    },
    [albumById],
  );

  const handleTrackTableContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack, index: number) => {
      const matchedAlbum = albumById.get(track.albumId);
      openTrackContextMenu(e, track, {
        playAction: () => handlePlayAllTracksItem(track, index),
        albumTitle: matchedAlbum?.title,
        folderPath: matchedAlbum?.folderPath,
      });
    },
    [albumById, openTrackContextMenu, handlePlayAllTracksItem],
  );

  const playlistTrackIds = useMemo(
    () => playlistTracks.map((t) => t.id),
    [playlistTracks],
  );
  const favoriteTrackIds = useMemo(
    () => filteredFavoriteTracks.map((t) => t.id),
    [filteredFavoriteTracks],
  );

  const handlePlayFavoriteTrackFromTable = useCallback(
    (track: LocalTrack) => {
      void playTrack(track.id, favoriteTrackIds);
    },
    [playTrack, favoriteTrackIds],
  );

  const handleFavoriteTrackContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack) => {
      const matchedAlbum = albumById.get(track.albumId);
      openTrackContextMenu(e, track, {
        playAction: () => void playTrack(track.id, favoriteTrackIds),
        albumTitle: matchedAlbum?.title,
        folderPath: matchedAlbum?.folderPath,
      });
    },
    [albumById, openTrackContextMenu, playTrack, favoriteTrackIds],
  );

  const handlePlayDetailTrackFromTable = useCallback(
    (track: LocalTrack) => {
      if (!selectedAlbumId) return;
      void playAlbum(selectedAlbumId, track.id);
    },
    [selectedAlbumId, playAlbum],
  );

  const handleDetailTrackContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack) => {
      if (!selectedAlbum) return;
      openTrackContextMenu(e, track, {
        playAction: () => void playAlbum(selectedAlbum.id, track.id),
        albumTitle: selectedAlbum.title,
        folderPath: selectedAlbum.folderPath,
      });
    },
    [selectedAlbum, openTrackContextMenu, playAlbum],
  );

  const handlePlayPlaylistTrackFromTable = useCallback(
    (track: LocalTrack) => {
      void playTrack(track.id, playlistTrackIds);
    },
    [playTrack, playlistTrackIds],
  );

  const handlePlaylistTrackContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack) => {
      const matchedAlbum = albumById.get(track.albumId);
      openTrackContextMenu(e, track, {
        playAction: () => void playTrack(track.id, playlistTrackIds),
        albumTitle: matchedAlbum?.title,
        folderPath: matchedAlbum?.folderPath,
        onRemoveFromPlaylist: selectedPlaylistId
          ? () => void handleRemoveFromPlaylist(selectedPlaylistId, track.id)
          : undefined,
      });
    },
    [
      albumById,
      openTrackContextMenu,
      playTrack,
      playlistTrackIds,
      selectedPlaylistId,
      handleRemoveFromPlaylist,
    ],
  );

  // ============================================================================
  // Batch Action Bar Specs Across Surfaces A, B & C
  // ============================================================================
  const selectedAlbumsList = useMemo(
    () =>
      albumSelection.selectedIds
        .map((id) => albumById.get(id))
        .filter((a): a is LocalAlbum => Boolean(a)),
    [albumSelection.selectedIds, albumById],
  );

  const selectedAlbumsTrackCount = useMemo(
    () => selectedAlbumsList.reduce((sum, a) => sum + (a.trackCount || 0), 0),
    [selectedAlbumsList],
  );

  const allSelectedAlbumsFavorited = useMemo(
    () => selectedAlbumsList.length > 0 && selectedAlbumsList.every((a) => a.isFavorite),
    [selectedAlbumsList],
  );

  const albumBatchActions = useMemo<BatchActionItem[]>(
    () => [
      {
        key: 'append-queue',
        label: '加入队列',
        icon: ListEnd,
        tone: 'primary',
        loading: batchQueueBusy,
        onClick: () => {
          if (selectedAlbumsList.length === 0 || batchQueueBusy) return;
          setBatchQueueBusy(true);
          void collectTracksForAlbums(selectedAlbumsList)
            .then(async (tracks) => {
              if (tracks.length > 0) {
                await appendTracksToQueue(tracks);
              } else {
                pushToast({ tone: 'warning', title: '所选专辑暂无可播放音轨' });
              }
            })
            .finally(() => {
              setBatchQueueBusy(false);
            });
        },
      },
      {
        key: 'add-playlist',
        label: '加入歌单',
        icon: ListPlus,
        loading: batchPlaylistResolveBusy,
        onClick: () => {
          if (selectedAlbumsList.length === 0 || batchPlaylistResolveBusy) return;
          setBatchPlaylistResolveBusy(true);
          void collectTracksForAlbums(selectedAlbumsList)
            .then((tracks) => {
              openBatchPlaylistPicker(tracks.map((t) => t.id));
            })
            .finally(() => {
              setBatchPlaylistResolveBusy(false);
            });
        },
      },
      {
        key: 'favorite',
        label: allSelectedAlbumsFavorited ? '取消收藏' : '收藏专辑',
        icon: Heart,
        onClick: () => {
          if (albumSelection.selectedIds.length === 0) return;
          void batchSetAlbumsFavorite(albumSelection.selectedIds, !allSelectedAlbumsFavorited);
        },
      },
      {
        key: 'sync-dap',
        label: `同步到${dapLabel}`,
        icon: Smartphone,
        disabled: Boolean(dapBatchProgress?.running),
        onClick: () => {
          if (albumSelection.selectedIds.length === 0) return;
          void batchSyncAlbumsToDap(albumSelection.selectedIds);
        },
      },
      {
        key: 'cover-rematch',
        label: '重新匹配封面',
        icon: Crosshair,
        onClick: () => {
          if (selectedAlbumsList.length === 0) return;
          setCoverRematchModalOpen(true);
        },
      },
      {
        key: 'batch-meta',
        label: '批量改名/艺人',
        icon: Edit3,
        onClick: () => {
          if (selectedAlbumsList.length === 0) return;
          setBatchMetaTargetAlbums(selectedAlbumsList);
          setBatchMetaModalOpen(true);
        },
      },
      {
        key: 'batch-purity',
        label: '批量音源检测',
        onClick: () => {
          if (albumSelection.selectedIds.length === 0) return;
          setPurityScopeAlbumIds([...albumSelection.selectedIds]);
          setBatchPurityModalOpen(true);
        },
      },
      {
        key: 'batch-delete',
        label: '批量删除',
        icon: Trash2,
        tone: 'danger',
        onClick: () => openBatchDeleteAlbumsModal(selectedAlbumsList),
      },
    ],
    [
      batchQueueBusy,
      selectedAlbumsList,
      collectTracksForAlbums,
      appendTracksToQueue,
      pushToast,
      batchPlaylistResolveBusy,
      openBatchPlaylistPicker,
      allSelectedAlbumsFavorited,
      albumSelection.selectedIds,
      batchSetAlbumsFavorite,
      dapLabel,
      dapBatchProgress?.running,
      batchSyncAlbumsToDap,
      setCoverRematchModalOpen,
      setBatchPurityModalOpen,
      openBatchDeleteAlbumsModal,
    ],
  );

  const buildTrackSurfaceActions = useCallback(
    (
      selectedIds: readonly string[],
      lookup: ReadonlyMap<string, LocalTrack>,
      opts?: { inPlaylist?: boolean },
    ): BatchActionItem[] => {
      const resolvedTracks = selectedIds
        .map((id) => lookup.get(id))
        .filter((t): t is LocalTrack => Boolean(t));
      const allFav =
        resolvedTracks.length > 0 &&
        resolvedTracks.every((t) =>
          t.id in trackFavoriteOverrides ? trackFavoriteOverrides[t.id] : t.isFavorite,
        );

      const items: BatchActionItem[] = [
        {
          key: 'play-next',
          label: '下一首播放',
          icon: ListStart,
          tone: 'primary',
          onClick: () => {
            if (resolvedTracks.length > 0) {
              void playNextInQueue(resolvedTracks);
            } else if (selectedIds.length > 0) {
              void playNextInQueue([...selectedIds]);
            }
          },
        },
        {
          key: 'append-queue',
          label: '加入队尾',
          icon: ListEnd,
          onClick: () => {
            if (resolvedTracks.length > 0) {
              void appendTracksToQueue(resolvedTracks);
            } else if (selectedIds.length > 0) {
              void appendTracksToQueue([...selectedIds]);
            }
          },
        },
        {
          key: 'add-playlist',
          label: opts?.inPlaylist ? '加入其他歌单' : '加入歌单',
          icon: ListPlus,
          onClick: () => openBatchPlaylistPicker(selectedIds),
        },
        {
          key: 'favorite',
          label: allFav ? '取消喜欢' : '设为喜欢',
          icon: Heart,
          onClick: () => {
            if (selectedIds.length === 0) return;
            const nextFav = !allFav;
            if (tab === 'tracks') {
              setTrackFavoriteOverrides((prev) => {
                const copy = { ...prev };
                for (const id of selectedIds) {
                  copy[id] = nextFav;
                }
                return copy;
              });
            }
            void (async () => {
              await batchSetTracksFavorite([...selectedIds], nextFav);
              if (selectedAlbumId) {
                void loadAlbumTracks(selectedAlbumId);
              }
              if (tab === 'favorites') {
                void refreshFavoriteTracks();
              }
              if (tab === 'playlists' && selectedPlaylistId) {
                void reloadPlaylistTracks(selectedPlaylistId);
              }
            })();
          },
        },
        {
          key: 'sync-dap',
          label: `同步到${dapLabel}`,
          icon: Smartphone,
          loading: batchSyncingTracks,
          disabled: batchSyncingTracks || Boolean(dapBatchProgress?.running),
          onClick: () => void handleBatchSyncTracksToDap(selectedIds),
        },
      ];

      if (opts?.inPlaylist) {
        items.push({
          key: 'remove-from-playlist',
          label: '从歌单移除',
          icon: X,
          tone: 'danger',
          confirmMessage: `确认从当前歌单移除所选 ${selectedIds.length} 首曲目？`,
          onClick: () => void handleBatchRemoveFromActivePlaylist(),
        });
      } else {
        items.push({
          key: 'batch-delete-tracks',
          label: '批量删除',
          icon: Trash2,
          tone: 'danger',
          onClick: () => openBatchDeleteTracksModal(resolvedTracks),
        });
      }

      return items;
    },
    [
      trackFavoriteOverrides,
      playNextInQueue,
      appendTracksToQueue,
      openBatchPlaylistPicker,
      tab,
      batchSetTracksFavorite,
      selectedAlbumId,
      loadAlbumTracks,
      refreshFavoriteTracks,
      selectedPlaylistId,
      reloadPlaylistTracks,
      dapLabel,
      batchSyncingTracks,
      dapBatchProgress?.running,
      handleBatchSyncTracksToDap,
      handleBatchRemoveFromActivePlaylist,
      openBatchDeleteTracksModal,
    ],
  );

  const allTracksBatchActions = useMemo(
    () => buildTrackSurfaceActions(allTrackSelection.selectedIds, allTrackById),
    [buildTrackSurfaceActions, allTrackSelection.selectedIds, allTrackById],
  );

  const favTracksBatchActions = useMemo(
    () => buildTrackSurfaceActions(favTrackSelection.selectedIds, favTrackById),
    [buildTrackSurfaceActions, favTrackSelection.selectedIds, favTrackById],
  );

  const detailTracksBatchActions = useMemo(
    () => buildTrackSurfaceActions(detailTrackSelection.selectedIds, detailTrackById),
    [buildTrackSurfaceActions, detailTrackSelection.selectedIds, detailTrackById],
  );

  const playlistTracksBatchActions = useMemo(
    () =>
      buildTrackSurfaceActions(playlistTrackSelection.selectedIds, playlistTrackById, {
        inPlaylist: true,
      }),
    [buildTrackSurfaceActions, playlistTrackSelection.selectedIds, playlistTrackById],
  );

  const smartTracksBatchActions = useMemo(
    () => buildTrackSurfaceActions(smartTrackSelection.selectedIds, smartTrackById),
    [buildTrackSurfaceActions, smartTrackSelection.selectedIds, smartTrackById],
  );

  const smartTrackIds = useMemo(() => smartTracks.map((t) => t.id), [smartTracks]);

  const handlePlaySmartPlaylist = useCallback(
    (tracks: LocalTrack[], startIndex = 0) => {
      if (!tracks || tracks.length === 0) return;
      const clamped = Math.max(0, Math.min(tracks.length - 1, startIndex));
      void playTrack(
        tracks[clamped].id,
        tracks.map((t) => t.id),
      );
    },
    [playTrack],
  );

  const handlePlaySmartTrackFromTable = useCallback(
    (track: LocalTrack) => {
      void playTrack(track.id, smartTrackIds);
    },
    [playTrack, smartTrackIds],
  );

  const handleSmartTrackContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack) => {
      const matchedAlbum = albumById.get(track.albumId);
      openTrackContextMenu(e, track, {
        playAction: () => void playTrack(track.id, smartTrackIds),
        albumTitle: matchedAlbum?.title,
        folderPath: matchedAlbum?.folderPath,
      });
    },
    [albumById, openTrackContextMenu, playTrack, smartTrackIds],
  );

  const handleSyncSmartPlaylistToDap = useCallback(async () => {
    if (!smartEval || !selectedSmartId || syncingSmartId || dapBatchProgress?.running) return;
    const albumIds = Array.from(
      new Set(smartEval.albums.map((a) => a.id).filter(Boolean)),
    );
    if (albumIds.length === 0) {
      pushToast({ tone: 'warning', title: '当前专题暂无可同步专辑' });
      return;
    }
    setSyncingSmartId(selectedSmartId);
    try {
      if (albumIds.length === 1) {
        await syncAlbumToDap(albumIds[0]);
      } else {
        await batchSyncAlbumsToDap(albumIds);
      }
    } finally {
      setSyncingSmartId((cur) => (cur === selectedSmartId ? null : cur));
    }
  }, [
    smartEval,
    selectedSmartId,
    syncingSmartId,
    dapBatchProgress?.running,
    syncAlbumToDap,
    batchSyncAlbumsToDap,
    pushToast,
  ]);

  const handleDeleteSmartPlaylist = useCallback(
    async (sp: SmartPlaylistRecord) => {
      if (sp.isBuiltin || deletingSmartId) return;
      setDeletingSmartId(sp.id);
      try {
        const deleted = await deleteSmartPlaylist(sp.id);
        if (deleted && selectedSmartId === sp.id) {
          setSelectedSmartId(null);
          setSmartEval(null);
        }
      } finally {
        setDeletingSmartId((cur) => (cur === sp.id ? null : cur));
      }
    },
    [deletingSmartId, deleteSmartPlaylist, selectedSmartId],
  );

  const folderTracksBatchActions = useMemo(
    () => buildTrackSurfaceActions(folderTrackSelection.selectedIds, folderTrackById),
    [buildTrackSurfaceActions, folderTrackSelection.selectedIds, folderTrackById],
  );

  const folderTrackIds = useMemo(
    () => filteredFolderTracks.map((t) => t.id),
    [filteredFolderTracks],
  );

  const handlePlayFolderTrackFromTable = useCallback(
    (track: LocalTrack) => {
      void playTrack(track.id, folderTrackIds);
    },
    [playTrack, folderTrackIds],
  );

  const handleFolderTrackContextMenu = useCallback(
    (e: React.MouseEvent, track: LocalTrack) => {
      const matchedAlbum = albumById.get(track.albumId);
      openTrackContextMenu(e, track, {
        playAction: () => void playTrack(track.id, folderTrackIds),
        albumTitle: matchedAlbum?.title,
        folderPath: matchedAlbum?.folderPath || getParentDir(track.filePath),
      });
    },
    [albumById, openTrackContextMenu, playTrack, folderTrackIds],
  );

  const handlePlayArtistAll = useCallback(
    async (group: ArtistGroup) => {
      if (playingArtistKey || group.albums.length === 0) return;
      setPlayingArtistKey(group.key);
      try {
        const tracks = await collectTracksForAlbums(group.albums);
        if (tracks.length === 0) {
          pushToast({ tone: 'warning', title: `该${artistDimensionLabel}暂无可播放曲目` });
          return;
        }
        await playTrack(
          tracks[0].id,
          tracks.map((t) => t.id),
        );
      } finally {
        setPlayingArtistKey((cur) => (cur === group.key ? null : cur));
      }
    },
    [playingArtistKey, collectTracksForAlbums, playTrack, pushToast, artistDimensionLabel],
  );

  const handleSyncPlaylistToDap = useCallback(
    async (playlistId: string) => {
      if (!playlistId || syncingPlaylistId) return;
      setSyncingPlaylistId(playlistId);
      try {
        await syncPlaylistToDap(playlistId);
      } finally {
        setSyncingPlaylistId((cur) => (cur === playlistId ? null : cur));
      }
    },
    [syncingPlaylistId, syncPlaylistToDap],
  );

  const playlistDuplicateCount = useMemo(() => {
    if (playlistTracks.length < 2) return 0;
    const seenIds = new Set<string>();
    const seenFingerprints = new Set<string>();
    let dupes = 0;
    for (const t of playlistTracks) {
      const fp = `${t.title.trim().toLowerCase()}::${t.artist.trim().toLowerCase()}`;
      if (seenIds.has(t.id) || seenFingerprints.has(fp)) {
        dupes += 1;
      } else {
        seenIds.add(t.id);
        seenFingerprints.add(fp);
      }
    }
    return dupes;
  }, [playlistTracks]);

  const handleConfirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    try {
      let succeeded = false;
      if (deleteTarget.kind === 'album') {
        const targetAlbumId = deleteTarget.album.id;
        const res = await deleteLocalAlbum(targetAlbumId, alsoDeleteFiles);
        if (res) {
          succeeded = true;
          if (selectedAlbumId === targetAlbumId) {
            setSelectedAlbumId(null);
          }
        }
      } else if (deleteTarget.kind === 'track') {
        const { track } = deleteTarget;
        const res = await deleteLocalTrack(track.id, track.albumId, alsoDeleteFiles);
        if (res) {
          succeeded = true;
          if (res.albumRemoved && selectedAlbumId === track.albumId) {
            setSelectedAlbumId(null);
          }
        }
      } else if (deleteTarget.kind === 'batch-albums') {
        const ids = deleteTarget.albums.map((a) => a.id);
        await batchDeleteLocalAlbums(ids, alsoDeleteFiles);
        succeeded = true;
        albumSelection.clearSelection();
        if (selectedAlbumId && ids.includes(selectedAlbumId)) {
          setSelectedAlbumId(null);
        }
      } else if (deleteTarget.kind === 'batch-tracks') {
        const ids = deleteTarget.tracks.map((t) => t.id);
        await batchDeleteLocalTracks(ids, alsoDeleteFiles);
        succeeded = true;
        allTrackSelection.clearSelection();
        favTrackSelection.clearSelection();
        detailTrackSelection.clearSelection();
        if (selectedAlbumId) {
          const remaining = await loadAlbumTracks(selectedAlbumId);
          if (!remaining || remaining.length === 0) {
            const stillExists = useAppStore
              .getState()
              .localAlbums.some((a) => a.id === selectedAlbumId);
            if (!stillExists) {
              setSelectedAlbumId(null);
            }
          }
        }
      }

      if (succeeded) {
        folderBrowseCacheRef.current.clear();
        if (tab === 'tracks') {
          void refreshAllLocalTracks();
        }
        if (tab === 'favorites') {
          void refreshFavoriteTracks();
        }
        if (tab === 'folders') {
          void loadFolderBrowse(currentFolderPath, true);
        }
        if (tab === 'history') {
          void refreshPlayHistory();
          void refreshAllLocalTracks();
        }
        if (selectedPlaylistId) {
          await reloadPlaylistTracks(selectedPlaylistId);
        }
        if (tab === 'playlists' && selectedSmartId) {
          setSmartEvalTick((t) => t + 1);
        }
        setDeleteTarget(null);
      }
    } finally {
      setDeleting(false);
    }
  };

  const isScanBarVisible = localScanning || Boolean(libraryScanProgress?.running);
  const isScanDiscovering = !libraryScanProgress || libraryScanProgress.stage === 'discovering';
  const scanPct = libraryScanProgress
    ? Math.min(100, Math.max(0, Math.round(libraryScanProgress.progress)))
    : 0;
  const scanFilesDone = libraryScanProgress?.filesDone ?? 0;
  const scanFilesTotal = libraryScanProgress?.filesTotal ?? 0;
  const scanDirsTotal = libraryScanProgress?.dirsTotal ?? 0;
  const scanAlbumsIndexed = libraryScanProgress?.albumsIndexed ?? 0;
  const scanTracksIndexed = libraryScanProgress?.tracksIndexed ?? 0;
  const scanCurrentDir = libraryScanProgress?.currentDir || '';
  const scanEtaText =
    libraryScanProgress?.etaSeconds != null && libraryScanProgress.etaSeconds > 0
      ? formatEta(libraryScanProgress.etaSeconds)
      : null;
  const sacdExportPct = sacdExportProgress
    ? Math.min(100, Math.max(0, Math.round(sacdExportProgress.progress || 0)))
    : 0;
  const dapBatchPct = dapBatchProgress
    ? Math.min(100, Math.max(0, Math.round(dapBatchProgress.progress || 0)))
    : 0;
  const isAlbumBatchActive = albumBatchMode || albumSelection.selectedCount > 0;
  const hasActiveBatchBar =
    albumSelection.selectedCount > 0 ||
    allTrackSelection.selectedCount > 0 ||
    favTrackSelection.selectedCount > 0 ||
    detailTrackSelection.selectedCount > 0 ||
    playlistTrackSelection.selectedCount > 0 ||
    smartTrackSelection.selectedCount > 0 ||
    folderTrackSelection.selectedCount > 0;
  const canToggleAlbumBatch = (tab === 'albums' || tab === 'favorites') && !selectedAlbum;
  const showAlbumAlphaRail =
    (tab === 'albums' || tab === 'favorites') &&
    !selectedAlbum &&
    !localLoading &&
    filteredAlbums.length >= 12;
  const showArtistAlphaRail =
    tab === 'artists' &&
    !selectedArtistKey &&
    !selectedAlbum &&
    !localLoading &&
    artistGroups.length >= 12;
  const showAlphaRail = showAlbumAlphaRail || showArtistAlphaRail;
  const currentAlphaBuckets = showArtistAlphaRail
    ? activeArtistAlphaBuckets
    : activeAlphaBuckets;

  // Keep AlphaIndexRail highlight synced while scrolling in Compact List View.
  useEffect(() => {
    if (!showAlbumAlphaRail || viewMode !== 'list') return;
    const scrollEl = albumListWrapperRef.current?.firstElementChild as HTMLElement | null;
    if (!scrollEl || filteredAlbums.length === 0) return;

    let rafId: number | null = null;
    const syncBucketFromScroll = () => {
      rafId = null;
      if (performance.now() < alphaJumpGuardUntilRef.current) return;
      const topIdx = Math.min(
        filteredAlbums.length - 1,
        Math.max(0, Math.floor((scrollEl.scrollTop + 4) / 64)),
      );
      const topAlbum = filteredAlbums[topIdx];
      if (!topAlbum) return;
      const nextBucket = getInitialBucket(getAlbumAlphaKey(topAlbum));
      setActiveAlphaBucket((prev) => (prev === nextBucket ? prev : nextBucket));
    };

    const onScroll = () => {
      if (rafId !== null) return;
      rafId = window.requestAnimationFrame(syncBucketFromScroll);
    };

    const clearJumpGuard = () => {
      alphaJumpGuardUntilRef.current = 0;
    };

    scrollEl.addEventListener('scroll', onScroll, { passive: true });
    scrollEl.addEventListener('scrollend', clearJumpGuard, { passive: true });
    scrollEl.addEventListener('wheel', clearJumpGuard, { passive: true });
    scrollEl.addEventListener('pointerdown', clearJumpGuard, { passive: true });
    scrollEl.addEventListener('touchstart', clearJumpGuard, { passive: true });

    return () => {
      scrollEl.removeEventListener('scroll', onScroll);
      scrollEl.removeEventListener('scrollend', clearJumpGuard);
      scrollEl.removeEventListener('wheel', clearJumpGuard);
      scrollEl.removeEventListener('pointerdown', clearJumpGuard);
      scrollEl.removeEventListener('touchstart', clearJumpGuard);
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
    };
  }, [showAlbumAlphaRail, viewMode, filteredAlbums, getAlbumAlphaKey]);
  const hasSelectedAlbumBooklets = Boolean(
    selectedAlbumBooklets &&
      (selectedAlbumBooklets.bookletPdfs.length > 0 ||
        selectedAlbumBooklets.bookletImages.length > 0),
  );
  const selectedAlbumBookletCount =
    (selectedAlbumBooklets?.bookletPdfs.length ?? 0) +
    (selectedAlbumBooklets?.bookletImages.length ?? 0);
  const isAlbumDetailActive = Boolean(
    selectedAlbum &&
      (tab === 'albums' || tab === 'favorites' || tab === 'artists' || tab === 'history'),
  );

  const deleteSummaryStats = useMemo(() => {
    if (!deleteTarget) return { albumCount: 0, trackCount: 0, durationSecs: 0, hasCueOrIso: false };
    if (deleteTarget.kind === 'album') {
      return {
        albumCount: 1,
        trackCount: deleteTarget.album.trackCount || 0,
        durationSecs: deleteTarget.album.totalDurationSecs || 0,
        hasCueOrIso: false,
      };
    }
    if (deleteTarget.kind === 'track') {
      return {
        albumCount: 0,
        trackCount: 1,
        durationSecs: deleteTarget.track.durationSecs || 0,
        hasCueOrIso:
          Boolean(deleteTarget.track.cuePath) ||
          deleteTarget.track.filePath.toLowerCase().endsWith('.iso'),
      };
    }
    if (deleteTarget.kind === 'batch-albums') {
      return {
        albumCount: deleteTarget.albums.length,
        trackCount: deleteTarget.albums.reduce((s, a) => s + (a.trackCount || 0), 0),
        durationSecs: deleteTarget.albums.reduce((s, a) => s + (a.totalDurationSecs || 0), 0),
        hasCueOrIso: false,
      };
    }
    return {
      albumCount: 0,
      trackCount: deleteTarget.tracks.length,
      durationSecs: deleteTarget.tracks.reduce((s, t) => s + (t.durationSecs || 0), 0),
      hasCueOrIso: deleteTarget.tracks.some(
        (t) => Boolean(t.cuePath) || t.filePath.toLowerCase().endsWith('.iso'),
      ),
    };
  }, [deleteTarget]);

  const activePlaylistObj = useMemo(
    () => playlists.find((p) => p.id === selectedPlaylistId) || null,
    [playlists, selectedPlaylistId],
  );

  const activeSmartRecord = useMemo(
    () =>
      smartPlaylists.find((sp) => sp.id === selectedSmartId) ||
      (smartEval?.playlist.id === selectedSmartId ? smartEval.playlist : null),
    [smartPlaylists, selectedSmartId, smartEval],
  );

  return (
    <div ref={pageRootRef} className="min-h-full flex flex-col">
      {/* Sticky Minimalist Header */}
      <header className="sticky top-0 z-20 bg-[#0C0D10] border-b border-white/[0.07] px-6 py-4 space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-baseline gap-3 min-w-0">
            <h2 className="text-[18px] font-semibold text-[#ECEEF2] tracking-tight shrink-0">
              本地曲库
            </h2>
            <span className="text-[12px] font-mono tabular-nums text-[#636978] truncate">
              {localAlbums.length} 张专辑 · {totalTrackCount} 首曲目
            </span>
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            {canToggleAlbumBatch && (
              <button
                type="button"
                onClick={() => {
                  if (isAlbumBatchActive) {
                    albumSelection.clearSelection();
                    setAlbumBatchMode(false);
                  } else {
                    setAlbumBatchMode(true);
                  }
                }}
                disabled={filteredAlbums.length === 0 && !isAlbumBatchActive}
                title="开启专辑多选批量管理（也可直接 Ctrl+点击 或 Shift+点击 专辑卡片）"
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 ${
                  isAlbumBatchActive
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/40'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border-white/[0.08]'
                }`}
              >
                <CheckSquare className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>{isAlbumBatchActive ? '退出批量' : '批量管理'}</span>
                {albumSelection.selectedCount > 0 && (
                  <span className="px-1.5 py-[1px] rounded bg-[#D4A853]/20 text-[#D4A853] font-mono text-[11px] tabular-nums">
                    {albumSelection.selectedCount}
                  </span>
                )}
              </button>
            )}

            <button
              type="button"
              onClick={() => {
                setPurityScopeAlbumIds(null);
                setBatchPurityModalOpen(true);
              }}
              disabled={localAlbums.length === 0}
              title="批量音源检测"
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
            >
              <span>音源检测</span>
            </button>

            <button
              type="button"
              onClick={() => setDuplicateEditionsModalOpen(true)}
              disabled={localAlbums.length < 1}
              title="检测重复音轨与同曲多版本"
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
            >
              <Layers className="w-3.5 h-3.5 text-[#D4A853]" />
              <span>曲库去重</span>
            </button>

            {coverRematchProgress?.running || coverAutoProgress?.running ? (
              <button
                type="button"
                onClick={() => setCoverRematchModalOpen(true)}
                title="查看封面匹配进度"
                className="px-3 py-1.5 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-2 transition-colors"
              >
                <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                <span className="font-mono tabular-nums">
                  {coverRematchProgress?.running
                    ? `正在匹配封面 ${coverRematchProgress.done}/${coverRematchProgress.total}`
                    : `正在补齐缺失封面 ${coverAutoProgress?.done ?? 0}/${coverAutoProgress?.total ?? 0}`}
                </span>
              </button>
            ) : (
              <button
                type="button"
                onClick={() => setCoverRematchModalOpen(true)}
                disabled={localAlbums.length === 0}
                title="重新匹配封面或补齐缺失封面"
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
              >
                <Crosshair className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>重新匹配封面</span>
                {selectedAlbumsList.length > 0 ? (
                  <span className="px-1.5 py-[1px] rounded bg-[#D4A853]/18 text-[#D4A853] font-mono text-[11px] tabular-nums">
                    已选 {selectedAlbumsList.length}
                  </span>
                ) : missingCoverCount > 0 ? (
                  <span className="px-1.5 py-[1px] rounded bg-[#D4A853]/18 text-[#D4A853] font-mono text-[11px] tabular-nums">
                    {missingCoverCount}
                  </span>
                ) : null}
              </button>
            )}

            <button
              type="button"
              onClick={() => void handlePruneMissingLibrary()}
              disabled={pruningLibrary || localScanning || localAlbums.length === 0}
              title="检测并清理已从磁盘移除的失效专辑与单曲索引"
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
            >
              {pruningLibrary ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
              ) : (
                <Eraser className="w-3.5 h-3.5 text-[#9BA1AE]" />
              )}
              <span>{pruningLibrary ? '清理中...' : '清理失效记录'}</span>
            </button>

            <button
              type="button"
              onClick={() => void handleAddFolder()}
              disabled={localScanning}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <FolderPlus className="w-3.5 h-3.5 text-[#9BA1AE]" />
              <span>添加目录</span>
            </button>

            <button
              type="button"
              onClick={() => void scanLibraryAll()}
              disabled={localScanning}
              className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${localScanning ? 'animate-spin' : ''}`} />
              <span>{localScanning ? '扫描中...' : '扫描曲库'}</span>
            </button>
          </div>
        </div>

        {/* Real-Time Determinate Library Folder Scan Progress Bar */}
        {isScanBarVisible && (
          <div className="rounded-xl bg-[#121419] border border-[#D4A853]/30 px-4 py-3 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                <span className="font-medium text-[#ECEEF2] shrink-0">
                  {isScanDiscovering
                    ? '正在遍历音乐目录结构...'
                    : '正在解析无损音轨与封面...'}
                </span>
                {scanCurrentDir && (
                  <span
                    title={scanCurrentDir}
                    className="text-[11px] font-mono text-[#9BA1AE] truncate max-w-[320px]"
                  >
                    {scanCurrentDir}
                  </span>
                )}
              </div>

              <div className="flex items-center gap-2 text-[12px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                {isScanDiscovering ? (
                  <span>
                    已发现 {scanFilesTotal} 个音频文件 · {scanDirsTotal} 个目录
                  </span>
                ) : (
                  <>
                    <span>
                      {scanFilesDone} / {scanFilesTotal} 文件 · 已入库 {scanAlbumsIndexed} 专 (
                      {scanTracksIndexed} 首)
                    </span>
                    {scanEtaText && <span className="text-[#9BA1AE]">· 预计剩余 {scanEtaText}</span>}
                    <span className="text-[#D4A853] font-semibold">{scanPct}%</span>
                  </>
                )}
                <button
                  type="button"
                  onClick={() => void handleCancelScan()}
                  disabled={cancellingScan}
                  className="ml-1 px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[11px] font-sans font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                >
                  {cancellingScan ? (
                    <Loader2 className="w-3 h-3 animate-spin" />
                  ) : (
                    <X className="w-3 h-3" />
                  )}
                  <span>{cancellingScan ? '取消中...' : '取消扫描'}</span>
                </button>
              </div>
            </div>

            <div className="w-full h-1.5 rounded-full bg-white/[0.08] overflow-hidden">
              <div
                className={`h-full bg-[#D4A853] transition-all duration-200 ${
                  isScanDiscovering ? 'animate-pulse' : ''
                }`}
                style={{ width: isScanDiscovering ? '18%' : `${Math.max(3, scanPct)}%` }}
              />
            </div>
          </div>
        )}

        {/* Non-Intrusive DAP Batch Transfer Progress Banner with Safe Mid-Job Stop */}
        {dapBatchProgress?.running && (
          <div className="rounded-xl bg-[#121419] border border-[#D4A853]/30 px-4 py-2.5 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                <span className="font-medium text-[#ECEEF2] font-mono tabular-nums shrink-0">
                  正在批量同步至{dapLabel} ({dapBatchProgress.itemsDone ?? 0}/
                  {dapBatchProgress.itemsTotal ?? 0})
                </span>
                {(dapBatchProgress.currentItem || dapBatchProgress.message) && (
                  <span
                    title={dapBatchProgress.currentItem || dapBatchProgress.message}
                    className="text-[12px] text-[#9BA1AE] truncate max-w-[360px]"
                  >
                    · {dapBatchProgress.currentItem || dapBatchProgress.message}
                  </span>
                )}
              </div>

              <div className="flex items-center gap-2.5 shrink-0 font-mono tabular-nums">
                {(dapBatchProgress.bytesTotal ?? 0) > 0 ? (
                  <span className="text-[11px] text-[#9BA1AE]">
                    {formatBytes(dapBatchProgress.bytesDone ?? 0)} /{' '}
                    {formatBytes(dapBatchProgress.bytesTotal ?? 0)}
                  </span>
                ) : (dapBatchProgress.bytesDone ?? 0) > 0 ? (
                  <span className="text-[11px] text-[#9BA1AE]">
                    已传 {formatBytes(dapBatchProgress.bytesDone ?? 0)}
                  </span>
                ) : null}
                <span className="text-[12px] text-[#D4A853] font-medium">{dapBatchPct}%</span>
                <button
                  type="button"
                  onClick={() => void cancelDapBatch()}
                  disabled={Boolean(dapBatchProgress.cancelled)}
                  title="当前专辑完整传完后安全停止，保护 MTP 数据流"
                  className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[11px] font-sans font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                >
                  <X className="w-3 h-3" />
                  <span>{dapBatchProgress.cancelled ? '等待当前项收尾...' : '安全停止'}</span>
                </button>
              </div>
            </div>

            <div className="w-full h-1 rounded-full bg-white/[0.08] overflow-hidden">
              <div
                className="h-full bg-[#D4A853] transition-all duration-200"
                style={{ width: `${Math.max(3, dapBatchPct)}%` }}
              />
            </div>
          </div>
        )}

        {/* Non-Intrusive SACD ISO -> Lossless DSF Extraction Progress Banner */}
        {sacdExportProgress?.running && (
          <div className="rounded-xl bg-[#121419] border border-[#D4A853]/30 px-4 py-2.5 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                <span className="font-medium text-[#ECEEF2] font-mono tabular-nums shrink-0">
                  SACD 提取 DSF ({sacdExportProgress.tracksDone}/{sacdExportProgress.tracksTotal})
                </span>
                {sacdExportProgress.currentTrack && (
                  <span
                    title={sacdExportProgress.currentTrack}
                    className="text-[12px] text-[#9BA1AE] truncate max-w-[360px]"
                  >
                    · {sacdExportProgress.currentTrack}
                  </span>
                )}
              </div>

              <div className="flex items-center gap-2.5 shrink-0">
                <span className="text-[12px] font-mono tabular-nums text-[#D4A853] font-medium">
                  {sacdExportPct}%
                </span>
                <button
                  type="button"
                  onClick={() => void cancelSacdExtract()}
                  disabled={Boolean(sacdExportProgress.cancelled)}
                  className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[11px] font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                >
                  <X className="w-3 h-3" />
                  <span>{sacdExportProgress.cancelled ? '取消中...' : '取消'}</span>
                </button>
              </div>
            </div>

            <div className="w-full h-1 rounded-full bg-white/[0.08] overflow-hidden">
              <div
                className="h-full bg-[#D4A853] transition-all duration-200"
                style={{ width: `${Math.max(3, sacdExportPct)}%` }}
              />
            </div>
          </div>
        )}

        {/* Level-2 Album / Artist Drill-Down Navigation Bar OR Level-1 Filter Toolbar */}
        {isAlbumDetailActive && selectedAlbum ? (
          <div className="flex flex-wrap items-center justify-between gap-3 pt-0.5">
            <div className="flex items-center gap-2.5 min-w-0">
              <button
                type="button"
                onClick={handleBackToAlbums}
                className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors"
              >
                <ArrowLeft className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>
                  {tab === 'artists' && selectedArtistGroup
                    ? `返回${artistDimensionLabel}专辑`
                    : tab === 'history'
                      ? '返回播放历史'
                      : '返回专辑列表'}
                </span>
              </button>

              <div className="flex items-center gap-1.5 text-[12px] text-[#636978] min-w-0">
                {tab === 'artists' && selectedArtistGroup ? (
                  <>
                    <button
                      type="button"
                      onClick={handleBackToArtists}
                      className="hover:text-[#ECEEF2] transition-colors shrink-0"
                    >
                      {artistDimensionLabel}
                    </button>
                    <ChevronRight className="w-3.5 h-3.5 shrink-0" />
                    <button
                      type="button"
                      onClick={handleBackToAlbums}
                      title={selectedArtistGroup.name}
                      className="hover:text-[#ECEEF2] transition-colors truncate max-w-[180px]"
                    >
                      {selectedArtistGroup.name}
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    onClick={handleBackToAlbums}
                    className="hover:text-[#ECEEF2] transition-colors shrink-0"
                  >
                    {tab === 'favorites' ? '喜欢' : tab === 'history' ? '历史' : '专辑'}
                  </button>
                )}
                <ChevronRight className="w-3.5 h-3.5 shrink-0" />
                <span
                  title={selectedAlbum.title}
                  className="text-[#ECEEF2] font-medium truncate"
                >
                  {selectedAlbum.title}
                </span>
              </div>
            </div>

            <span className="text-[11px] font-mono text-[#636978] hidden sm:inline">
              Esc / Alt+← / 鼠标侧键返回上次浏览位置
            </span>
          </div>
        ) : tab === 'artists' && selectedArtistGroup ? (
          <div className="flex flex-wrap items-center justify-between gap-3 pt-0.5">
            <div className="flex items-center gap-2.5 min-w-0">
              <button
                type="button"
                onClick={handleBackToArtists}
                className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors"
              >
                <ArrowLeft className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>返回{artistDimensionLabel}列表</span>
              </button>

              <div className="flex items-center gap-1.5 text-[12px] text-[#636978] min-w-0">
                <button
                  type="button"
                  onClick={handleBackToArtists}
                  className="hover:text-[#ECEEF2] transition-colors shrink-0"
                >
                  {artistDimensionLabel}
                </button>
                <ChevronRight className="w-3.5 h-3.5 shrink-0" />
                <span
                  title={selectedArtistGroup.name}
                  className="text-[#ECEEF2] font-medium truncate"
                >
                  {selectedArtistGroup.name}
                </span>
              </div>
            </div>

            <span className="text-[11px] font-mono text-[#636978] hidden sm:inline">
              Esc / Alt+← / 鼠标侧键返回{artistDimensionLabel}列表
            </span>
          </div>
        ) : (
          /* Tabs + Format + Sort + View Mode + Search */
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-center gap-1.5 flex-wrap">
              {(
                [
                  { id: 'albums', label: '专辑', icon: Disc3 },
                  { id: 'tracks', label: '单曲', icon: Music2 },
                  { id: 'artists', label: '艺人', icon: Users },
                  { id: 'folders', label: '目录', icon: FolderTree },
                  { id: 'favorites', label: '喜欢', icon: Heart },
                  { id: 'playlists', label: '歌单', icon: ListMusic },
                  { id: 'history', label: '历史', icon: Clock },
                ] as const
              ).map((item) => {
                const Icon = item.icon;
                const active = tab === item.id;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => {
                      if (tab !== item.id) {
                        albumSelection.clearSelection();
                        setAlbumBatchMode(false);
                        allTrackSelection.clearSelection();
                        favTrackSelection.clearSelection();
                        detailTrackSelection.clearSelection();
                        playlistSelection.clearSelection();
                        playlistTrackSelection.clearSelection();
                        folderTrackSelection.clearSelection();
                      }
                      if (item.id === 'artists' && tab === 'artists') {
                        setSelectedArtistKey(null);
                      }
                      setTab(item.id);
                      setSelectedAlbumId(null);
                    }}
                    className={`px-3 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                      active
                        ? 'bg-[#D4A853]/14 text-[#D4A853]'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                    }`}
                  >
                    <Icon className="w-3.5 h-3.5" />
                    <span>{item.label}</span>
                  </button>
                );
              })}

              {tab !== 'playlists' && (
                <>
                  <div className="h-4 w-px bg-white/[0.08] mx-0.5 hidden sm:block" />
                  <div className="flex items-center gap-1">
                    {(['ALL', 'FLAC', 'WAV', 'DSD'] as const).map((fmt) => (
                      <button
                        key={fmt}
                        type="button"
                        onClick={() => setFormatFilter(fmt)}
                        className={`px-2.5 py-1 rounded-md text-[11px] font-mono font-medium transition-colors ${
                          formatFilter === fmt
                            ? 'bg-[#D4A853]/15 text-[#D4A853]'
                            : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                        }`}
                      >
                        {fmt === 'ALL'
                          ? '全部'
                          : fmt === 'WAV'
                            ? 'WAV / AIFF'
                            : fmt === 'DSD'
                              ? 'DSD 原生'
                              : fmt}
                      </button>
                    ))}
                  </div>

                  {(tab === 'albums' ||
                    tab === 'favorites' ||
                    tab === 'artists' ||
                    tab === 'tracks') && (
                    <>
                      <div className="h-4 w-px bg-white/[0.08] mx-0.5 hidden sm:block" />
                      <div className="flex items-center gap-1">
                        <button
                          type="button"
                          aria-pressed={highResOnly}
                          onClick={() => setHighResOnly((v) => !v)}
                          title="仅显示采样率 96kHz 及以上的高解析曲目与 DSD"
                          className={`px-2.5 py-1 rounded-md text-[11px] font-medium tabular-nums transition-colors ${
                            highResOnly
                              ? 'bg-[#D4A853]/15 text-[#D4A853]'
                              : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                          }`}
                        >
                          高解析 96kHz+
                        </button>

                        {(tab === 'albums' || tab === 'favorites' || tab === 'artists') && (
                          <button
                            type="button"
                            aria-pressed={unplayedOnly}
                            onClick={() => setUnplayedOnly((v) => !v)}
                            title="仅显示尚未播放过的专辑"
                            className={`px-2.5 py-1 rounded-md text-[11px] font-medium transition-colors ${
                              unplayedOnly
                                ? 'bg-[#D4A853]/15 text-[#D4A853]'
                                : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                            }`}
                          >
                            未播放专辑
                          </button>
                        )}
                      </div>
                    </>
                  )}
                </>
              )}
            </div>

            {tab !== 'playlists' && (
              <div className="flex items-center gap-2 flex-wrap w-full sm:w-auto">
                {(tab === 'albums' || tab === 'favorites') && (
                  <>
                    <select
                      value={sortBy}
                      onChange={(e) => setSortBy(e.target.value as SortKey)}
                      aria-label="排序方式"
                      className="px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2]"
                    >
                      <option value="recent">最近添加</option>
                      <option value="recentPlayed">最近播放</option>
                      <option value="title">专辑名称</option>
                      <option value="artist">艺人</option>
                      <option value="quality">音质规格</option>
                    </select>

                    <div className="inline-flex rounded-lg bg-[#161920] border border-white/[0.08] p-0.5">
                      <button
                        type="button"
                        onClick={() => setViewMode('grid')}
                        title="网格视图"
                        aria-label="网格视图"
                        className={`p-1.5 rounded-md transition-colors ${
                          viewMode === 'grid'
                            ? 'bg-white/[0.1] text-[#ECEEF2]'
                            : 'text-[#636978] hover:text-[#9BA1AE]'
                        }`}
                      >
                        <LayoutGrid className="w-3.5 h-3.5" />
                      </button>
                      <button
                        type="button"
                        onClick={() => setViewMode('list')}
                        title="列表视图"
                        aria-label="列表视图"
                        className={`p-1.5 rounded-md transition-colors ${
                          viewMode === 'list'
                            ? 'bg-white/[0.1] text-[#ECEEF2]'
                            : 'text-[#636978] hover:text-[#9BA1AE]'
                        }`}
                      >
                        <List className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </>
                )}

                <div className="relative flex-1 sm:flex-none sm:w-[220px]">
                  <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2" />
                  <input
                    data-page-search-input="true"
                    type="text"
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder={
                      tab === 'artists'
                        ? artistDimension === 'composer'
                          ? '筛选作曲家或专辑...'
                          : artistDimension === 'label'
                            ? '筛选厂牌或专辑...'
                            : '筛选艺人或专辑...'
                        : tab === 'folders'
                          ? '筛选当前目录...'
                          : tab === 'history'
                            ? '筛选播放记录...'
                            : '筛选专辑、单曲、作曲家或厂牌...'
                    }
                    className="w-full pl-8 pr-7 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                  />
                  {query && (
                    <button
                      type="button"
                      onClick={() => setQuery('')}
                      aria-label="清空筛选"
                      className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  )}
                </div>
              </div>
            )}
          </div>
        )}
      </header>

      {/* Main Content */}
      <div
        className={`flex-1 p-6 space-y-6 ${
          hasActiveBatchBar || abCompareActive ? 'pb-36' : 'pb-24'
        }`}
      >
        {/* Level-2 Selected Album Detail Panel (accessible from Albums / Favorites / Artists / History) */}
        {isAlbumDetailActive && selectedAlbum && (
          <section className="space-y-3">
            <div className="rounded-xl bg-[#121419] border border-white/[0.07] divide-y divide-white/[0.06]">
              <div
                className={`p-5 bg-[#161920] flex items-start gap-5 ${
                  availableDiscs.length > 1 ? 'rounded-t-xl' : 'rounded-xl'
                }`}
              >
                <button
                  type="button"
                  onClick={() => setCoverTarget({ kind: 'local', album: selectedAlbum })}
                  title="点击更换专辑封面"
                  className="group/cover relative w-24 h-24 rounded-lg bg-[#0C0D10] overflow-hidden shrink-0 flex items-center justify-center"
                >
                  {(() => {
                    const heroCoverSrc = resolveCoverSrc(
                      selectedAlbum.coverPath,
                      selectedAlbum.coverUpdatedAt,
                    );
                    return heroCoverSrc && !failedCoverUrls.has(heroCoverSrc) ? (
                      <img
                        src={heroCoverSrc}
                        alt={selectedAlbum.title}
                        decoding="async"
                        onError={() => markCoverFailed(heroCoverSrc)}
                        className="w-full h-full object-cover"
                      />
                    ) : (
                      <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                    );
                  })()}
                  <span className="absolute inset-0 bg-black/60 opacity-0 group-hover/cover:opacity-100 transition-opacity flex items-center justify-center text-[11px] font-medium text-[#ECEEF2]">
                    更换封面
                  </span>
                </button>

                <div className="flex-1 min-w-0 space-y-3">
                  <div className="min-w-0 space-y-1">
                    <h3
                      title={selectedAlbum.title}
                      className="text-[18px] font-semibold text-[#ECEEF2] truncate"
                    >
                      {selectedAlbum.title}
                    </h3>
                    <p
                      title={`${selectedAlbum.artist || '未知艺人'} · ${formatAudioSpec(selectedAlbum.sampleRate, selectedAlbum.bitDepth, selectedAlbum.formatBadge)}${selectedAlbumEditionTag ? ` · ${selectedAlbumEditionTag}` : ''}${selectedAlbum.officialDr && selectedAlbum.officialDr > 0 ? ` · DR${selectedAlbum.officialDr}` : ''} · ${selectedAlbum.trackCount} 首 · ${formatDuration(selectedAlbum.totalDurationSecs)}`}
                      className="text-[12px] text-[#9BA1AE] truncate"
                    >
                      <span>{selectedAlbum.artist || '未知艺人'}</span>
                      <span className="text-[#636978]"> · </span>
                      <span className="font-mono tabular-nums">
                        {formatAudioSpec(
                          selectedAlbum.sampleRate,
                          selectedAlbum.bitDepth,
                          selectedAlbum.formatBadge,
                        )}
                        {selectedAlbumEditionTag ? ` · ${selectedAlbumEditionTag}` : ''}
                        {selectedAlbum.officialDr != null && selectedAlbum.officialDr > 0 && (
                          <>
                            {' · '}
                            <span
                              title={`实测动态范围 DR${selectedAlbum.officialDr}`}
                              className={`font-medium ${resolveAlbumDrClass(selectedAlbum.officialDr)}`}
                            >
                              DR{selectedAlbum.officialDr}
                            </span>
                          </>
                        )}
                        {' · '}
                        {selectedAlbum.trackCount} 首 ·{' '}
                        {formatDuration(selectedAlbum.totalDurationSecs)}
                      </span>
                    </p>
                    {(() => {
                      const editionMetaParts = [
                        selectedAlbum.label?.trim(),
                        selectedAlbum.catalogNo?.trim(),
                        selectedAlbum.releaseYear && selectedAlbum.releaseYear > 0
                          ? String(selectedAlbum.releaseYear)
                          : '',
                      ].filter(Boolean) as string[];
                      const composerText = selectedAlbum.composer?.trim() || '';
                      if (editionMetaParts.length === 0 && !composerText) return null;
                      const lineParts: string[] = [];
                      if (editionMetaParts.length > 0) {
                        lineParts.push(editionMetaParts.join(' · '));
                      }
                      if (composerText) {
                        lineParts.push(`作曲：${composerText}`);
                      }
                      const classicalLine = lineParts.join(' · ');
                      return (
                        <p
                          title={classicalLine}
                          className="text-[12px] text-[#9BA1AE] font-mono tabular-nums truncate"
                        >
                          {classicalLine}
                        </p>
                      );
                    })()}
                    <p
                      title={selectedAlbum.folderPath}
                      className="text-[11px] font-mono text-[#636978] truncate"
                    >
                      {selectedAlbum.folderPath}
                    </p>
                  </div>

                  {/* Pillar 1 Clean Action Row: 4 Core Actions (+ Optional Booklet) + More Popover */}
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      onClick={() => void playAlbum(selectedAlbum.id)}
                      className="px-3.5 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                    >
                      <Play className="w-3.5 h-3.5 fill-current" />
                      <span>播放专辑</span>
                    </button>

                    <button
                      type="button"
                      onClick={() =>
                        openBatchPlaylistPicker(displayedSelectedTracks.map((t) => t.id))
                      }
                      disabled={displayedSelectedTracks.length === 0}
                      className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                    >
                      <ListPlus className="w-3.5 h-3.5 text-[#D4A853]" />
                      <span>加入歌单</span>
                    </button>

                    <button
                      type="button"
                      onClick={() => void syncAlbumToDap(selectedAlbum.id)}
                      disabled={Boolean(dapSyncingKeys[`album:${selectedAlbum.id}`])}
                      className={`px-3 py-2 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-60 ${
                        isAlbumPresentOnDapIndexed(selectedAlbum, dapPresenceIndex)
                          ? 'bg-emerald-500/12 hover:bg-emerald-500/20 border-emerald-500/30 text-emerald-300'
                          : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-zinc-200'
                      }`}
                    >
                      {dapSyncingKeys[`album:${selectedAlbum.id}`] ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                      ) : (
                        <Smartphone className="w-3.5 h-3.5" />
                      )}
                      <span>
                        {dapSyncingKeys[`album:${selectedAlbum.id}`]
                          ? '同步中...'
                          : isAlbumPresentOnDapIndexed(selectedAlbum, dapPresenceIndex)
                            ? '已在播放器'
                            : '同步到播放器'}
                      </span>
                    </button>

                    <button
                      type="button"
                      onClick={() => void toggleAlbumFavorite(selectedAlbum.id)}
                      className={`p-2 rounded-lg border transition-colors ${
                        selectedAlbum.isFavorite
                          ? 'bg-rose-500/12 border-rose-500/30 text-rose-400'
                          : 'bg-white/[0.05] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                      }`}
                      title={selectedAlbum.isFavorite ? '取消收藏' : '收藏专辑'}
                      aria-label={selectedAlbum.isFavorite ? '取消收藏' : '收藏专辑'}
                    >
                      <Heart
                        className={`w-4 h-4 ${selectedAlbum.isFavorite ? 'fill-current' : ''}`}
                      />
                    </button>

                    {hasSelectedAlbumBooklets && (
                      <button
                        type="button"
                        onClick={() => void handleOpenSelectedAlbumBooklet()}
                        title={
                          selectedAlbumBooklets?.bookletPdfs[0]?.fileName ||
                          '查看专辑内页画册'
                        }
                        className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                      >
                        <BookOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>内页画册</span>
                        {selectedAlbumBookletCount > 1 && (
                          <span className="px-1.5 py-[1px] rounded bg-white/[0.07] text-[#9BA1AE] font-mono text-[11px] tabular-nums">
                            {selectedAlbumBookletCount}
                          </span>
                        )}
                      </button>
                    )}

                    {/* Clean More (...) Popover */}
                    <div ref={albumMoreMenuRef} className="relative">
                      <button
                        type="button"
                        onClick={() => setAlbumMoreMenuOpen((open) => !open)}
                        aria-haspopup="menu"
                        aria-expanded={albumMoreMenuOpen}
                        aria-label="更多操作"
                        title="更多操作"
                        className={`p-2 rounded-lg border transition-colors ${
                          albumMoreMenuOpen
                            ? 'bg-white/[0.1] border-[#D4A853]/40 text-[#D4A853]'
                            : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                        }`}
                      >
                        <MoreHorizontal className="w-4 h-4" />
                      </button>

                      {albumMoreMenuOpen && (
                        <div
                          role="menu"
                          className="absolute right-0 top-full mt-1.5 z-30 min-w-[184px] py-1.5 rounded-xl bg-[#161920] border border-white/[0.09] shadow-panel"
                        >
                          <button
                            type="button"
                            role="menuitem"
                            disabled={Boolean(rematchingAlbumIds[selectedAlbum.id])}
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              void rematchSingleLocalAlbumCover(selectedAlbum.id, false);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors disabled:opacity-45"
                          >
                            {rematchingAlbumIds[selectedAlbum.id] ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                            ) : (
                              <Crosshair className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            )}
                            <span>
                              {rematchingAlbumIds[selectedAlbum.id] ? '匹配中...' : '重新匹配封面'}
                            </span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              setCoverTarget({ kind: 'local', album: selectedAlbum });
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                          >
                            <ImageIcon className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                            <span>更换本地封面</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openEditAlbumMetaModal(selectedAlbum);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                          >
                            <Edit3 className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                            <span>编辑专辑信息</span>
                          </button>

                          {selectedAlbumCuePath && (
                            <button
                              type="button"
                              role="menuitem"
                              onClick={() => {
                                setAlbumMoreMenuOpen(false);
                                void openCueSplitModal(selectedAlbumCuePath);
                              }}
                              className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                            >
                              <Scissors className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                              <span>CUE 分轨</span>
                            </button>
                          )}

                          {selectedAlbumIsoPath && (
                            <button
                              type="button"
                              role="menuitem"
                              disabled={isSacdExportRunning}
                              onClick={() => {
                                setAlbumMoreMenuOpen(false);
                                void extractSacdIsoToDsf(selectedAlbumIsoPath);
                              }}
                              className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors disabled:opacity-45"
                            >
                              {isSacdExportRunning ? (
                                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                              ) : (
                                <Download className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                              )}
                              <span>提取 DSF</span>
                            </button>
                          )}

                          <button
                            type="button"
                            role="menuitem"
                            disabled={!selectedAlbum.folderPath}
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openAlbumDrModal(
                                selectedAlbum.id,
                                selectedAlbum.folderPath,
                                selectedAlbum.title,
                              );
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors disabled:opacity-45"
                          >
                            <Activity className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            <span>整专声学测量</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            disabled={!selectedAlbum.folderPath}
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openIntegrityModal(
                                selectedAlbum.id,
                                selectedAlbum.folderPath,
                                selectedAlbum.title,
                              );
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors disabled:opacity-45"
                          >
                            <ShieldCheck className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            <span>无损完整性校验</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openRepackageModal(selectedAlbum.id, selectedAlbum.title);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                          >
                            <Package className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            <span>无损重封装</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openTagFilenameModal(selectedAlbum.id, selectedAlbum.title);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                          >
                            <Tags className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            <span>标签与文件名整理</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            disabled={!selectedAlbum.folderPath}
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openRipLogModal(selectedAlbum.folderPath, selectedAlbum.title);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors disabled:opacity-45"
                          >
                            <FileText className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                            <span>抓轨日志</span>
                          </button>

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              void handleOpenFolder(selectedAlbum.folderPath);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] inline-flex items-center gap-2.5 transition-colors"
                          >
                            <FolderOpen className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                            <span>打开所在目录</span>
                          </button>

                          <div className="my-1 border-t border-white/[0.07]" />

                          <button
                            type="button"
                            role="menuitem"
                            onClick={() => {
                              setAlbumMoreMenuOpen(false);
                              openDeleteAlbumModal(selectedAlbum);
                            }}
                            className="w-full px-3.5 py-2 text-left text-[12px] text-rose-300 hover:bg-rose-500/12 inline-flex items-center gap-2.5 transition-colors"
                          >
                            <Trash2 className="w-3.5 h-3.5 shrink-0" />
                            <span>删除专辑</span>
                          </button>
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              </div>

              {/* Multi-Disc Pill Filter (e.g. 64-disc box sets) */}
              {availableDiscs.length > 1 && (
                <div className="px-5 py-2.5 bg-[#121419] rounded-b-xl flex items-center gap-1.5 flex-wrap max-h-[112px] overflow-y-auto">
                  <button
                    type="button"
                    onClick={() => setSelectedDiscFilter('ALL')}
                    className={`px-2.5 py-1 rounded-md text-[11px] font-mono tabular-nums font-medium transition-colors ${
                      selectedDiscFilter === 'ALL'
                        ? 'bg-[#D4A853] text-[#111215]'
                        : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE]'
                    }`}
                  >
                    全部碟片 ({selectedTracks.length})
                  </button>
                  {availableDiscs.map((disc) => (
                    <button
                      key={disc}
                      type="button"
                      onClick={() => setSelectedDiscFilter(disc)}
                      className={`px-2 py-1 rounded-md text-[11px] font-mono tabular-nums font-medium transition-colors ${
                        selectedDiscFilter === disc
                          ? 'bg-[#D4A853]/18 text-[#D4A853]'
                          : 'bg-white/[0.03] hover:bg-white/[0.07] text-[#9BA1AE]'
                      }`}
                    >
                      D{String(disc).padStart(2, '0')}
                    </button>
                  ))}
                </div>
              )}
            </div>

            <BatchActionBar
              count={detailTrackSelection.selectedCount}
              unitLabel="首曲目"
              allSelected={detailTrackSelection.allVisibleSelected}
              onToggleSelectAll={detailTrackSelection.toggleAllVisible}
              onInvertSelection={detailTrackSelection.invertVisible}
              onClear={detailTrackSelection.clearSelection}
              actions={detailTracksBatchActions}
            />

            <LibraryTrackTable
              tracks={displayedSelectedTracks}
              loading={loadingTracksFor === selectedAlbum.id}
              currentPlayingTrackId={currentPlayingTrackId}
              isAudioPlaying={isAudioPlaying}
              dapSyncingKeys={dapSyncingKeys}
              dapLabel={dapLabel}
              albumTitleById={albumTitleById}
              albumDetailMode
              groupByDisc
              albumArtist={selectedAlbum.artist}
              resetScrollKey={`${selectedAlbum.id}-${selectedDiscFilter}`}
              scrollPositionRef={persistedLibraryVirtualScroll.detailTracks}
              className={
                displayedSelectedTracks.length > 12
                  ? 'h-[calc(100vh-370px)] min-h-[380px] max-h-[720px] overflow-auto'
                  : 'max-h-[680px] overflow-auto'
              }
              emptyMessage="暂无曲目"
              emptyHint="点击「扫描曲库」重新索引音频文件"
              selectable
              selectedTrackIds={detailTrackSelection.selectedSet}
              allSelected={detailTrackSelection.allVisibleSelected}
              someSelected={detailTrackSelection.someVisibleSelected}
              onToggleSelectTrack={(track, idx, shiftKey) =>
                detailTrackSelection.toggleItem(track.id, idx, shiftKey)
              }
              onToggleSelectAll={detailTrackSelection.toggleAllVisible}
              onPlayTrack={handlePlayDetailTrackFromTable}
              onPlayNext={handlePlayNextFromTable}
              onAppendQueue={handleAppendQueueFromTable}
              onSyncTrackToDap={handleSyncTrackFromTable}
              onToggleFavorite={handleToggleTrackFavoriteFromTable}
              onDeleteTrack={handleDeleteTrackFromTable}
              onContextMenu={handleDetailTrackContextMenu}
            />
          </section>
        )}

        <div className={isAlbumDetailActive ? 'hidden' : 'space-y-6'}>
        {tab === 'playlists' ? (
          /* Surface C — Dynamic Smart Collections & Custom Playlists Lifecycle */
          <div className="grid grid-cols-1 lg:grid-cols-[300px_1fr] gap-5 items-start">
            <div className="rounded-xl bg-[#121419] border border-white/[0.07] p-4 space-y-4">
              {/* Dynamic Smart Collections Section */}
              <div className="space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-semibold text-[#ECEEF2]">动态专题</span>
                  <button
                    type="button"
                    onClick={() => {
                      setEditingSmartPlaylist(null);
                      setSmartModalOpen(true);
                    }}
                    className="px-2 py-0.5 rounded-md bg-[#D4A853]/12 hover:bg-[#D4A853]/20 text-[#D4A853] text-[11px] font-medium transition-colors"
                  >
                    + 新建专题
                  </button>
                </div>

                <div className="space-y-1">
                  {smartPlaylists.length === 0 ? (
                    <p className="py-3 text-center text-[12px] text-[#636978]">
                      正在加载动态专题...
                    </p>
                  ) : (
                    smartPlaylists.map((sp) => {
                      const active = selectedSmartId === sp.id;
                      const isDeleting = deletingSmartId === sp.id;
                      return (
                        <div
                          key={sp.id}
                          role="button"
                          tabIndex={0}
                          onClick={() => {
                            setSelectedSmartId(sp.id);
                            setSelectedPlaylistId(null);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              setSelectedSmartId(sp.id);
                              setSelectedPlaylistId(null);
                            }
                          }}
                          className={`group flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg cursor-pointer transition-colors ${
                            active
                              ? 'bg-[#D4A853]/12 border border-[#D4A853]/25 text-[#D4A853]'
                              : 'hover:bg-white/[0.04] border border-transparent text-[#ECEEF2]'
                          }`}
                        >
                          <div className="flex-1 min-w-0 flex items-center gap-2">
                            <SlidersHorizontal className="w-3.5 h-3.5 shrink-0" />
                            <span title={sp.name} className="text-[12px] font-medium truncate">
                              {sp.name}
                            </span>
                          </div>

                          {sp.isBuiltin ? (
                            <span className="text-[11px] text-[#636978] shrink-0">内置</span>
                          ) : (
                            <div
                              className="flex items-center gap-0.5 shrink-0 opacity-0 group-hover:opacity-100 transition-opacity"
                              onClick={(e) => e.stopPropagation()}
                            >
                              <button
                                type="button"
                                onClick={() => {
                                  setEditingSmartPlaylist(sp);
                                  setSmartModalOpen(true);
                                }}
                                title="编辑专题规则"
                                aria-label={`编辑专题 ${sp.name}`}
                                className="p-1 rounded text-[#636978] hover:text-[#D4A853]"
                              >
                                <Edit3 className="w-3.5 h-3.5" />
                              </button>
                              <button
                                type="button"
                                disabled={isDeleting}
                                onClick={() => void handleDeleteSmartPlaylist(sp)}
                                title="删除专题"
                                aria-label={`删除专题 ${sp.name}`}
                                className="p-1 rounded text-[#636978] hover:text-rose-400 disabled:opacity-40"
                              >
                                {isDeleting ? (
                                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                                ) : (
                                  <Trash2 className="w-3.5 h-3.5" />
                                )}
                              </button>
                            </div>
                          )}
                        </div>
                      );
                    })
                  )}
                </div>
              </div>

              <div className="border-t border-white/[0.07]" />

              {/* Custom Playlists Section */}
              <div className="space-y-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-semibold text-[#ECEEF2]">自建歌单</span>
                  {playlists.length > 0 && (
                    <div className="flex items-center gap-2 text-[11px]">
                      <span className="font-mono tabular-nums text-[#636978]">
                        {playlists.length}
                      </span>
                      <button
                        type="button"
                        onClick={() => playlistSelection.toggleAllVisible()}
                        className="text-[#9BA1AE] hover:text-[#D4A853] transition-colors"
                      >
                        {playlistSelection.allVisibleSelected ? '取消全选' : '全选'}
                      </button>
                      {playlistSelection.selectedCount > 0 && (
                        <button
                          type="button"
                          onClick={() => playlistSelection.clearSelection()}
                          className="text-[#636978] hover:text-[#ECEEF2] transition-colors"
                        >
                          清空
                        </button>
                      )}
                    </div>
                  )}
                </div>

                <form onSubmit={handleCreatePlaylist} className="flex gap-2">
                  <input
                    type="text"
                    value={newPlaylistName}
                    onChange={(e) => setNewPlaylistName(e.target.value)}
                    placeholder="新建歌单名称..."
                    className="flex-1 min-w-0 px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                  />
                  <button
                    type="submit"
                    disabled={creatingPlaylist || !newPlaylistName.trim()}
                    className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1 disabled:opacity-40 shrink-0"
                  >
                    <Plus className="w-3.5 h-3.5" />
                    <span>新建</span>
                  </button>
                </form>

                <button
                  type="button"
                  onClick={() => void handleImportPlaylistM3u8()}
                  disabled={importingM3u8}
                  className="w-full px-3 py-1.5 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {importingM3u8 ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <Upload className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span>{importingM3u8 ? '正在导入...' : '导入 .m3u8'}</span>
                </button>

                {playlistSelection.selectedCount > 0 && (
                  <div className="rounded-lg bg-[#161920] p-2.5 space-y-2">
                    <div className="flex items-center justify-between gap-2 text-[12px]">
                      <span className="font-mono tabular-nums font-medium text-[#D4A853]">
                        已勾选 {playlistSelection.selectedCount} 个歌单
                      </span>
                      <button
                        type="button"
                        onClick={() => playlistSelection.clearSelection()}
                        className="text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2]"
                      >
                        取消
                      </button>
                    </div>

                    {confirmBatchDeletePlaylists ? (
                      <div className="rounded-md bg-rose-500/10 p-2 space-y-2">
                        <p className="text-[12px] text-rose-200 leading-snug">
                          确认删除所选 {playlistSelection.selectedCount} 个歌单？（不删除音频文件）
                        </p>
                        <div className="flex items-center justify-end gap-1.5">
                          <button
                            type="button"
                            disabled={batchPlaylistBusy}
                            onClick={() => setConfirmBatchDeletePlaylists(false)}
                            className="px-2.5 py-1 rounded bg-white/[0.06] hover:bg-white/[0.1] text-[#ECEEF2] text-[11px]"
                          >
                            返回
                          </button>
                          <button
                            type="button"
                            disabled={batchPlaylistBusy}
                            onClick={() => void handleBatchDeleteSelectedPlaylists()}
                            className="px-2.5 py-1 rounded bg-rose-600 hover:bg-rose-500 text-white text-[11px] font-medium inline-flex items-center gap-1 disabled:opacity-50"
                          >
                            {batchPlaylistBusy && <Loader2 className="w-3 h-3 animate-spin" />}
                            <span>确认删除</span>
                          </button>
                        </div>
                      </div>
                    ) : (
                      <div className="grid grid-cols-2 gap-1.5">
                        <button
                          type="button"
                          disabled={batchPlaylistBusy}
                          onClick={() => void handleBatchExportSelectedPlaylists()}
                          className="px-2.5 py-1.5 rounded-md bg-white/[0.05] hover:bg-white/[0.1] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-50"
                        >
                          {batchPlaylistBusy ? (
                            <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                          ) : (
                            <Download className="w-3 h-3 text-[#D4A853]" />
                          )}
                          <span>批量导出 .m3u8</span>
                        </button>
                        <button
                          type="button"
                          disabled={batchPlaylistBusy}
                          onClick={() => setConfirmBatchDeletePlaylists(true)}
                          className="px-2.5 py-1.5 rounded-md bg-rose-500/12 hover:bg-rose-500/20 text-rose-300 text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-50"
                        >
                          <Trash2 className="w-3 h-3" />
                          <span>批量删除</span>
                        </button>
                      </div>
                    )}
                  </div>
                )}

                <div className="space-y-1">
                  {playlists.length === 0 ? (
                    <p className="py-6 text-center text-[12px] text-[#636978]">
                      暂无自建歌单
                    </p>
                  ) : (
                    playlists.map((pl, idx) => {
                      const active = !selectedSmartId && selectedPlaylistId === pl.id;
                      const checked = playlistSelection.isSelected(pl.id);
                      return (
                        <div
                          key={pl.id}
                          onClick={(e) => {
                            if (e.ctrlKey || e.metaKey || e.shiftKey) {
                              e.preventDefault();
                              playlistSelection.toggleItem(pl.id, idx, e.shiftKey);
                              return;
                            }
                            setSelectedSmartId(null);
                            setSelectedPlaylistId(pl.id);
                          }}
                          className={`group flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg cursor-pointer transition-colors ${
                            active
                              ? 'bg-[#D4A853]/12 border border-[#D4A853]/25 text-[#D4A853]'
                              : checked
                                ? 'bg-[#161920] border border-[#D4A853]/30 text-[#ECEEF2]'
                                : 'hover:bg-white/[0.04] border border-transparent text-[#ECEEF2]'
                          }`}
                        >
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              playlistSelection.toggleItem(pl.id, idx, e.shiftKey);
                            }}
                            aria-label={checked ? `取消勾选歌单 ${pl.name}` : `勾选歌单 ${pl.name}`}
                            className={`w-4 h-4 rounded border flex items-center justify-center shrink-0 transition-colors ${
                              checked
                                ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                                : 'bg-[#0C0D10] border-white/20 text-transparent hover:border-[#D4A853]/60'
                            }`}
                          >
                            <Check className="w-2.5 h-2.5 stroke-[3]" />
                          </button>

                          <div className="flex-1 min-w-0 flex items-center gap-2">
                            <ListMusic className="w-4 h-4 shrink-0" />
                            <span title={pl.name} className="text-[13px] font-medium truncate">
                              {pl.name}
                            </span>
                            <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                              ({pl.trackCount})
                            </span>
                          </div>

                          <div
                            className="flex items-center gap-0.5 shrink-0 opacity-0 group-hover:opacity-100 transition-opacity"
                            onClick={(e) => e.stopPropagation()}
                          >
                            <button
                              type="button"
                              onClick={() => {
                                setSelectedSmartId(null);
                                setSelectedPlaylistId(pl.id);
                                startRenamePlaylist(pl.id, pl.name);
                              }}
                              title="重命名歌单"
                              className="p-1 rounded text-[#636978] hover:text-[#D4A853]"
                            >
                              <Edit3 className="w-3.5 h-3.5" />
                            </button>
                            <button
                              type="button"
                              onClick={() => void handleDeletePlaylist(pl.id, pl.name)}
                              title="删除歌单"
                              className="p-1 rounded text-[#636978] hover:text-rose-400"
                            >
                              <Trash2 className="w-3.5 h-3.5" />
                            </button>
                          </div>
                        </div>
                      );
                    })
                  )}
                </div>
              </div>
            </div>

            <div className="space-y-3 min-w-0">
              {selectedSmartId ? (
                /* Dynamic Smart Collection Evaluation Surface */
                <>
                  <div className="rounded-xl bg-[#121419] border border-white/[0.07] px-5 py-3.5 flex flex-wrap items-center justify-between gap-4">
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex items-center gap-2 min-w-0">
                        <h3
                          title={activeSmartRecord?.name || '动态专题'}
                          className="text-[15px] font-semibold text-[#ECEEF2] truncate"
                        >
                          {activeSmartRecord?.name || '动态专题'}
                        </h3>
                        {activeSmartRecord && (
                          <span className="px-1.5 py-0.5 rounded bg-white/[0.05] text-[11px] text-[#9BA1AE] shrink-0">
                            {activeSmartRecord.isBuiltin ? '内置专题' : '自定义专题'}
                          </span>
                        )}
                      </div>

                      <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        {smartEval ? (
                          <span>
                            {smartEval.albumCount} 张专辑 · {smartEval.trackCount} 首曲目 ·{' '}
                            {formatDuration(smartEval.totalDurationSecs)}
                          </span>
                        ) : smartEvalLoading ? (
                          <span className="font-sans text-[#636978]">正在检索匹配曲目...</span>
                        ) : null}
                      </div>

                      {activeSmartRecord && (
                        <p className="text-[11px] text-[#636978] truncate">
                          {summarizeSmartPlaylistRules(activeSmartRecord)}
                        </p>
                      )}
                    </div>

                    <div className="flex items-center gap-2 flex-wrap shrink-0">
                      <div
                        role="tablist"
                        aria-label="专题展示视角"
                        className="inline-flex items-center p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07]"
                      >
                        <button
                          type="button"
                          role="tab"
                          aria-selected={smartViewMode === 'tracks'}
                          onClick={() => setSmartViewMode('tracks')}
                          className={`px-2.5 py-1 rounded-md text-[11px] font-medium transition-colors ${
                            smartViewMode === 'tracks'
                              ? 'bg-[#D4A853]/15 text-[#D4A853]'
                              : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          曲目
                        </button>
                        <button
                          type="button"
                          role="tab"
                          aria-selected={smartViewMode === 'albums'}
                          onClick={() => setSmartViewMode('albums')}
                          className={`px-2.5 py-1 rounded-md text-[11px] font-medium transition-colors ${
                            smartViewMode === 'albums'
                              ? 'bg-[#D4A853]/15 text-[#D4A853]'
                              : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          专辑
                        </button>
                      </div>

                      {activeSmartRecord && !activeSmartRecord.isBuiltin && (
                        <button
                          type="button"
                          onClick={() => {
                            setEditingSmartPlaylist(activeSmartRecord);
                            setSmartModalOpen(true);
                          }}
                          className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                        >
                          <Edit3 className="w-3.5 h-3.5 text-[#D4A853]" />
                          <span>编辑规则</span>
                        </button>
                      )}

                      <button
                        type="button"
                        disabled={smartEvalLoading}
                        onClick={() => setSmartEvalTick((t) => t + 1)}
                        title="刷新专题匹配结果"
                        aria-label="刷新专题匹配结果"
                        className="p-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.08] transition-colors disabled:opacity-40"
                      >
                        <RefreshCw
                          className={`w-3.5 h-3.5 ${smartEvalLoading ? 'animate-spin text-[#D4A853]' : ''}`}
                        />
                      </button>

                      {dapConnected && (
                        <button
                          type="button"
                          onClick={() => void handleSyncSmartPlaylistToDap()}
                          disabled={
                            smartEvalLoading ||
                            syncingSmartId === selectedSmartId ||
                            Boolean(dapBatchProgress?.running) ||
                            !smartEval ||
                            smartEval.albums.length === 0
                          }
                          title={`将专题匹配的专辑同步至${dapLabel}`}
                          className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          {syncingSmartId === selectedSmartId ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : (
                            <Smartphone className="w-3.5 h-3.5 text-emerald-400" />
                          )}
                          <span>
                            {syncingSmartId === selectedSmartId ? '同步中...' : '同步至播放器'}
                          </span>
                        </button>
                      )}

                      <button
                        type="button"
                        disabled={smartEvalLoading || smartTracks.length === 0}
                        onClick={() => handlePlaySmartPlaylist(smartTracks, 0)}
                        className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                      >
                        <Play className="w-3.5 h-3.5 fill-current" />
                        <span>播放专题</span>
                      </button>
                    </div>
                  </div>

                  {smartEvalError ? (
                    <div className="rounded-xl bg-rose-500/10 border border-rose-500/25 px-5 py-4 flex items-center justify-between gap-3">
                      <div className="flex items-center gap-2.5 min-w-0 text-[12px] text-rose-200">
                        <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0" />
                        <span className="truncate">{smartEvalError}</span>
                      </div>
                      <button
                        type="button"
                        onClick={() => setSmartEvalTick((t) => t + 1)}
                        className="px-3 py-1 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] text-[12px] text-[#ECEEF2] shrink-0 transition-colors"
                      >
                        重试
                      </button>
                    </div>
                  ) : smartViewMode === 'albums' ? (
                    smartEvalLoading && !smartEval ? (
                      <div className="rounded-xl bg-[#121419] border border-white/[0.07] py-16 flex flex-col items-center justify-center gap-2 text-[#9BA1AE]">
                        <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                        <span className="text-[12px]">正在匹配本地专辑...</span>
                      </div>
                    ) : !smartEval || smartEval.albums.length === 0 ? (
                      <div className="rounded-xl bg-[#121419] border border-white/[0.07] py-16 text-center space-y-1.5 text-[#636978]">
                        <Disc3 className="w-8 h-8 mx-auto opacity-35" />
                        <p className="text-[13px] font-medium text-[#ECEEF2]">暂无匹配专辑</p>
                        <p className="text-[12px]">当前专题规则未命中本地曲库中的专辑</p>
                      </div>
                    ) : (
                      (() => {
                        const renderSmartAlbumRow = (album: LocalAlbum) => {
                          const coverSrc = resolveCoverSrc(
                            album.coverThumbPath || album.coverPath,
                            album.coverUpdatedAt,
                          );
                          const onDap = isAlbumPresentOnDapIndexed(album, dapPresenceIndex);
                          const isSyncingAlbum = Boolean(dapSyncingKeys[`album:${album.id}`]);
                          return (
                            <div
                              key={album.id}
                              data-smart-album-row="true"
                              style={{ height: 64 }}
                              onClick={() => void handleSelectAlbum(album)}
                              onContextMenu={(e) => openAlbumContextMenu(e, album)}
                              className="group px-4 h-[64px] border-b border-white/[0.05] flex items-center gap-3.5 cursor-pointer hover:bg-[#161920] transition-colors"
                            >
                              <div className="w-11 h-11 rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0">
                                {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                                  <img
                                    src={coverSrc}
                                    alt={album.title}
                                    loading="lazy"
                                    decoding="async"
                                    onError={() => markCoverFailed(coverSrc)}
                                    className="w-full h-full object-cover"
                                  />
                                ) : (
                                  <VinylCoverPlaceholder className="w-full h-full" iconSize="sm" />
                                )}
                              </div>

                              <div className="min-w-0 flex-1">
                                <div className="flex items-center gap-2 min-w-0">
                                  <p
                                    title={album.title}
                                    className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] truncate transition-colors"
                                  >
                                    {album.title}
                                  </p>
                                  {onDap && (
                                    <span className="px-1.5 py-[1px] rounded text-[11px] font-mono bg-emerald-500/12 text-emerald-300 shrink-0">
                                      已同步
                                    </span>
                                  )}
                                </div>
                                <p
                                  title={album.artist || '未知艺人'}
                                  className="text-[12px] text-[#9BA1AE] truncate"
                                >
                                  {album.artist || '未知艺人'}
                                </p>
                              </div>

                              <span className="hidden md:inline-flex items-center gap-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                                <span>
                                  {formatAudioSpec(
                                    album.sampleRate,
                                    album.bitDepth,
                                    album.formatBadge,
                                  )}
                                </span>
                                {album.officialDr != null && album.officialDr > 0 && (
                                  <span
                                    title={`实测动态范围 DR${album.officialDr}`}
                                    className={`font-medium ${resolveAlbumDrClass(album.officialDr)}`}
                                  >
                                    DR{album.officialDr}
                                  </span>
                                )}
                              </span>

                              <span className="hidden sm:inline-block w-14 text-right text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                                {album.trackCount} 首
                              </span>

                              <div
                                className="flex items-center gap-1 shrink-0"
                                onClick={(e) => e.stopPropagation()}
                              >
                                <button
                                  type="button"
                                  onClick={() => void playAlbum(album.id)}
                                  title="播放专辑"
                                  className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#111215] hover:bg-[#D4A853] transition-colors"
                                >
                                  <Play className="w-3.5 h-3.5 fill-current" />
                                </button>
                                {dapConnected && (
                                  <button
                                    type="button"
                                    disabled={isSyncingAlbum}
                                    onClick={() => void syncAlbumToDap(album.id)}
                                    title={`同步到${dapLabel}`}
                                    className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-emerald-300 hover:bg-emerald-500/10 transition-colors disabled:opacity-50"
                                  >
                                    {isSyncingAlbum ? (
                                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                                    ) : (
                                      <Smartphone className="w-3.5 h-3.5" />
                                    )}
                                  </button>
                                )}
                              </div>
                            </div>
                          );
                        };

                        return (
                          <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden">
                            {smartEval.albums.length > 20 ? (
                              <VirtualList
                                items={smartEval.albums}
                                itemHeight={64}
                                overscan={8}
                                getKey={(album) => album.id}
                                renderItem={renderSmartAlbumRow}
                                resetScrollKey={selectedSmartId || 'smart'}
                                hasFloatingBar={abCompareActive}
                                className="h-[calc(100vh-330px)] min-h-[400px] overflow-y-auto"
                              />
                            ) : (
                              smartEval.albums.map((album) => renderSmartAlbumRow(album))
                            )}
                          </div>
                        );
                      })()
                    )
                  ) : (
                    <>
                      <BatchActionBar
                        count={smartTrackSelection.selectedCount}
                        unitLabel="首曲目"
                        allSelected={smartTrackSelection.allVisibleSelected}
                        onToggleSelectAll={smartTrackSelection.toggleAllVisible}
                        onInvertSelection={smartTrackSelection.invertVisible}
                        onClear={smartTrackSelection.clearSelection}
                        actions={smartTracksBatchActions}
                      />

                      <LibraryTrackTable
                        tracks={smartTracks}
                        loading={smartEvalLoading}
                        currentPlayingTrackId={currentPlayingTrackId}
                        isAudioPlaying={isAudioPlaying}
                        dapSyncingKeys={dapSyncingKeys}
                        dapLabel={dapLabel}
                        albumTitleById={albumTitleById}
                        resetScrollKey={`smart-${selectedSmartId}-${smartEvalTick}`}
                        scrollPositionRef={persistedLibraryVirtualScroll.smartTracks}
                        className="h-[calc(100vh-310px)] min-h-[380px] overflow-auto"
                        emptyMessage="暂无匹配曲目"
                        emptyHint="当前动态专题规则未命中本地曲库曲目，可调整规则或完成整专声学测量后重试"
                        selectable
                        selectedTrackIds={smartTrackSelection.selectedSet}
                        allSelected={smartTrackSelection.allVisibleSelected}
                        someSelected={smartTrackSelection.someVisibleSelected}
                        onToggleSelectTrack={(track, idx, shiftKey) =>
                          smartTrackSelection.toggleItem(track.id, idx, shiftKey)
                        }
                        onToggleSelectAll={smartTrackSelection.toggleAllVisible}
                        onPlayTrack={handlePlaySmartTrackFromTable}
                        onPlayNext={handlePlayNextFromTable}
                        onAppendQueue={handleAppendQueueFromTable}
                        onSyncTrackToDap={handleSyncTrackFromTable}
                        onToggleFavorite={handleToggleTrackFavoriteFromTable}
                        onDeleteTrack={handleDeleteTrackFromTable}
                        onContextMenu={handleSmartTrackContextMenu}
                      />
                    </>
                  )}
                </>
              ) : !selectedPlaylistId ? (
                <div className="rounded-xl bg-[#121419] border border-white/[0.07] py-20 text-center space-y-2 text-[#636978]">
                  <ListMusic className="w-8 h-8 mx-auto opacity-35" />
                  <p className="text-[15px] font-medium text-[#ECEEF2]">未选择歌单</p>
                  <p className="text-[12px] text-[#636978]">从左侧选择或新建歌单</p>
                </div>
              ) : (
                <>
                  <div className="rounded-xl bg-[#121419] border border-white/[0.07] px-5 py-3.5 flex flex-wrap items-center justify-between gap-4">
                    <div className="min-w-0 flex-1">
                      {renamingPlaylistId === selectedPlaylistId ? (
                        <form
                          onSubmit={handleSubmitRenamePlaylist}
                          className="flex items-center gap-2 max-w-[420px]"
                        >
                          <input
                            type="text"
                            autoFocus
                            value={renamePlaylistDraft}
                            onChange={(e) => setRenamePlaylistDraft(e.target.value)}
                            disabled={savingPlaylistRename}
                            placeholder="输入歌单新名称..."
                            className="flex-1 min-w-0 px-3 py-1 rounded-lg bg-[#161920] border border-[#D4A853]/60 focus:outline-none text-[13px] font-medium text-[#ECEEF2]"
                          />
                          <button
                            type="submit"
                            disabled={savingPlaylistRename || !renamePlaylistDraft.trim()}
                            className="px-2.5 py-1 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1 disabled:opacity-50"
                          >
                            {savingPlaylistRename ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                              <Check className="w-3.5 h-3.5" />
                            )}
                            <span>保存</span>
                          </button>
                          <button
                            type="button"
                            disabled={savingPlaylistRename}
                            onClick={() => setRenamingPlaylistId(null)}
                            className="p-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.1] text-[#9BA1AE] hover:text-[#ECEEF2]"
                            title="取消重命名"
                          >
                            <X className="w-3.5 h-3.5" />
                          </button>
                        </form>
                      ) : (
                        <div className="flex items-center gap-2 min-w-0">
                          <h3
                            title={activePlaylistObj?.name || '歌单'}
                            className="text-[15px] font-semibold text-[#ECEEF2] truncate"
                          >
                            {activePlaylistObj?.name || '歌单'}
                          </h3>
                          <button
                            type="button"
                            onClick={() =>
                              startRenamePlaylist(
                                selectedPlaylistId,
                                activePlaylistObj?.name || '',
                              )
                            }
                            title="内联重命名歌单"
                            className="p-1 rounded-md text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.05] transition-colors shrink-0"
                          >
                            <Edit3 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      )}
                      <div className="flex items-center gap-1.5 mt-0.5 text-[12px] font-mono tabular-nums text-[#636978]">
                        <span>{playlistTracks.length} 首曲目</span>
                        {playlistDuplicateCount > 0 && (
                          <span className="text-amber-300">
                            · 含 {playlistDuplicateCount} 首疑似重复
                          </span>
                        )}
                      </div>
                    </div>

                    <div className="flex items-center gap-2 flex-wrap shrink-0">
                      <button
                        type="button"
                        onClick={() => void handleDeduplicateActivePlaylist()}
                        disabled={deduplicatingPlaylist || playlistTracks.length === 0}
                        title="清理歌单内重复曲目"
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                      >
                        {deduplicatingPlaylist ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                        ) : (
                          <Eraser className="w-3.5 h-3.5 text-[#D4A853]" />
                        )}
                        <span>{deduplicatingPlaylist ? '去重中...' : '歌单去重'}</span>
                        {playlistDuplicateCount > 0 && (
                          <span className="px-1.5 py-[1px] rounded bg-amber-500/18 text-amber-300 font-mono text-[11px] tabular-nums">
                            {playlistDuplicateCount}
                          </span>
                        )}
                      </button>

                      <button
                        type="button"
                        onClick={() =>
                          void handleExportPlaylistM3u8(
                            selectedPlaylistId,
                            activePlaylistObj?.name || '歌单',
                          )
                        }
                        disabled={exportingM3u8 || playlistTracks.length === 0}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                      >
                        {exportingM3u8 ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                        ) : (
                          <Download className="w-3.5 h-3.5 text-[#9BA1AE]" />
                        )}
                        <span>{exportingM3u8 ? '导出中...' : '导出 .m3u8'}</span>
                      </button>

                      {dapConnected && (
                        <button
                          type="button"
                          onClick={() => void handleSyncPlaylistToDap(selectedPlaylistId)}
                          disabled={
                            syncingPlaylistId === selectedPlaylistId ||
                            playlistTracks.length === 0
                          }
                          title={`将歌单同步至${dapLabel}`}
                          className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          {syncingPlaylistId === selectedPlaylistId ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : (
                            <Smartphone className="w-3.5 h-3.5 text-emerald-400" />
                          )}
                          <span>
                            {syncingPlaylistId === selectedPlaylistId ? '同步中...' : '同步到播放器'}
                          </span>
                        </button>
                      )}

                      {playlistTracks.length > 0 && (
                        <button
                          type="button"
                          onClick={() => void playTrack(playlistTracks[0].id, playlistTrackIds)}
                          className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5"
                        >
                          <Play className="w-3.5 h-3.5 fill-current" />
                          <span>播放全部</span>
                        </button>
                      )}
                    </div>
                  </div>

                  <BatchActionBar
                    count={playlistTrackSelection.selectedCount}
                    unitLabel="首曲目"
                    allSelected={playlistTrackSelection.allVisibleSelected}
                    onToggleSelectAll={playlistTrackSelection.toggleAllVisible}
                    onInvertSelection={playlistTrackSelection.invertVisible}
                    onClear={playlistTrackSelection.clearSelection}
                    actions={playlistTracksBatchActions}
                  />

                  <LibraryTrackTable
                    tracks={playlistTracks}
                    loading={playlistLoading}
                    currentPlayingTrackId={currentPlayingTrackId}
                    isAudioPlaying={isAudioPlaying}
                    dapSyncingKeys={dapSyncingKeys}
                    dapLabel={dapLabel}
                    albumTitleById={albumTitleById}
                    resetScrollKey={`playlist-${selectedPlaylistId}`}
                    scrollPositionRef={persistedLibraryVirtualScroll.playlistTracks}
                    className="h-[calc(100vh-310px)] min-h-[380px] overflow-auto"
                    emptyMessage="歌单为空"
                    emptyHint="从专辑或单曲列表中选择曲目加入"
                    selectable
                    selectedTrackIds={playlistTrackSelection.selectedSet}
                    allSelected={playlistTrackSelection.allVisibleSelected}
                    someSelected={playlistTrackSelection.someVisibleSelected}
                    onToggleSelectTrack={(track, idx, shiftKey) =>
                      playlistTrackSelection.toggleItem(track.id, idx, shiftKey)
                    }
                    onToggleSelectAll={playlistTrackSelection.toggleAllVisible}
                    reorderable
                    onMoveTrackOrder={(idx, dir) => void handleMovePlaylistTrackOrder(idx, dir)}
                    onPlayTrack={handlePlayPlaylistTrackFromTable}
                    onPlayNext={handlePlayNextFromTable}
                    onAppendQueue={handleAppendQueueFromTable}
                    onSyncTrackToDap={handleSyncTrackFromTable}
                    onToggleFavorite={handleToggleTrackFavoriteFromTable}
                    onDeleteTrack={handleDeleteTrackFromTable}
                    onContextMenu={handlePlaylistTrackContextMenu}
                  />
                </>
              )}
            </div>
          </div>
        ) : tab === 'tracks' ? (
          /* Surface B (1) — All Local Tracks Virtualized View (26,000+ tracks @ 120 FPS) */
          <div className="space-y-3.5">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                <span>
                  共 <strong className="text-[#ECEEF2]">{filteredAllTracks.length.toLocaleString()}</strong> 首单曲
                </span>
                {(formatFilter !== 'ALL' || highResOnly || deferredQuery.trim() !== '') && (
                  <span className="text-[#636978]">
                    / 曲库总计 {allLocalTracks.length.toLocaleString()} 首
                  </span>
                )}
              </div>

              <div className="flex items-center gap-2">
                {(formatFilter !== 'ALL' || highResOnly || query.trim() !== '') && (
                  <button
                    type="button"
                    onClick={() => {
                      setFormatFilter('ALL');
                      setHighResOnly(false);
                      setQuery('');
                    }}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium transition-colors"
                  >
                    清除筛选
                  </button>
                )}

                <button
                  type="button"
                  onClick={() => void refreshAllLocalTracks()}
                  disabled={allTracksLoading}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw className={`w-3.5 h-3.5 text-[#9BA1AE] ${allTracksLoading ? 'animate-spin' : ''}`} />
                  <span>刷新列表</span>
                </button>

                {filteredAllTracks.length > 0 && (
                  <button
                    type="button"
                    onClick={() => handlePlayAllTracksItem(filteredAllTracks[0], 0)}
                    className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                  >
                    <Play className="w-3.5 h-3.5 fill-current" />
                    <span>播放全部</span>
                  </button>
                )}
              </div>
            </div>

            <BatchActionBar
              count={allTrackSelection.selectedCount}
              unitLabel="首曲目"
              allSelected={allTrackSelection.allVisibleSelected}
              onToggleSelectAll={allTrackSelection.toggleAllVisible}
              onInvertSelection={allTrackSelection.invertVisible}
              onClear={allTrackSelection.clearSelection}
              actions={allTracksBatchActions}
            />

            <LibraryTrackTable
              tracks={filteredAllTracks}
              loading={allTracksLoading}
              currentPlayingTrackId={currentPlayingTrackId}
              isAudioPlaying={isAudioPlaying}
              dapSyncingKeys={dapSyncingKeys}
              dapLabel={dapLabel}
              albumTitleById={albumTitleById}
              favoriteOverrides={trackFavoriteOverrides}
              resetScrollKey={`tracks-${formatFilter}-${highResOnly ? 'hr' : 'all'}-${deferredQuery}`}
              scrollPositionRef={persistedLibraryVirtualScroll.allTracks}
              emptyMessage={
                allLocalTracks.length > 0 &&
                (formatFilter !== 'ALL' || highResOnly || deferredQuery.trim() !== '')
                  ? '无匹配单曲'
                  : '暂无单曲'
              }
              emptyHint={
                allLocalTracks.length > 0 &&
                (formatFilter !== 'ALL' || highResOnly || deferredQuery.trim() !== '')
                  ? '当前筛选条件下没有符合条件的单曲，请调整筛选条件'
                  : '添加音乐目录并扫描曲库后将显示所有单曲'
              }
              selectable
              selectedTrackIds={allTrackSelection.selectedSet}
              allSelected={allTrackSelection.allVisibleSelected}
              someSelected={allTrackSelection.someVisibleSelected}
              onToggleSelectTrack={(track, idx, shiftKey) =>
                allTrackSelection.toggleItem(track.id, idx, shiftKey)
              }
              onToggleSelectAll={allTrackSelection.toggleAllVisible}
              onPlayTrack={handlePlayAllTracksItem}
              onPlayNext={handlePlayNextFromTable}
              onAppendQueue={handleAppendQueueFromTable}
              onSyncTrackToDap={handleSyncTrackFromTable}
              onToggleFavorite={handleToggleTrackFavoriteFromTable}
              onDeleteTrack={handleDeleteTrackFromTable}
              onContextMenu={handleTrackTableContextMenu}
            />
          </div>
        ) : tab === 'artists' ? (
          /* v8.0 Artists Dimension — Alpha-Indexed Artist Grid & Level-2 Artist Discography */
          selectedArtistGroup ? (
            <div className="space-y-5">
              <div className="rounded-xl bg-[#121419] border border-white/[0.07] p-5 flex flex-wrap items-center justify-between gap-4">
                <div className="flex items-center gap-4 min-w-0">
                  <div className="w-20 h-20 rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0">
                    {(() => {
                      const artistCover = resolveCoverSrc(
                        selectedArtistGroup.coverThumbPath || selectedArtistGroup.coverPath,
                        selectedArtistGroup.coverUpdatedAt,
                      );
                      return artistCover && !failedCoverUrls.has(artistCover) ? (
                        <img
                          src={artistCover}
                          alt={selectedArtistGroup.name}
                          decoding="async"
                          onError={() => markCoverFailed(artistCover)}
                          className="w-full h-full object-cover"
                        />
                      ) : (
                        <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                      );
                    })()}
                  </div>

                  <div className="min-w-0 space-y-1">
                    <h3
                      title={selectedArtistGroup.name}
                      className="text-[18px] font-semibold text-[#ECEEF2] truncate"
                    >
                      {selectedArtistGroup.name}
                    </h3>
                    <p className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                      {selectedArtistGroup.albumCount} 张专辑 · {selectedArtistGroup.trackCount}{' '}
                      首曲目 · {formatDuration(selectedArtistGroup.totalDurationSecs)}
                    </p>
                  </div>
                </div>

                <button
                  type="button"
                  onClick={() => void handlePlayArtistAll(selectedArtistGroup)}
                  disabled={playingArtistKey === selectedArtistGroup.key}
                  className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 shrink-0"
                >
                  {playingArtistKey === selectedArtistGroup.key ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Play className="w-3.5 h-3.5 fill-current" />
                  )}
                  <span>{playingArtistKey === selectedArtistGroup.key ? '加载中...' : '播放全部'}</span>
                </button>
              </div>

              {selectedArtistAlbums.length === 0 ? (
                <div className="py-16 text-center space-y-2 rounded-xl bg-[#121419] border border-white/[0.07]">
                  <Disc3 className="w-8 h-8 text-[#636978] opacity-40 mx-auto" />
                  <p className="text-[15px] font-medium text-[#ECEEF2]">无匹配专辑</p>
                  <p className="text-[12px] text-[#636978]">请尝试清除筛选词</p>
                </div>
              ) : (
                <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4">
                  {selectedArtistAlbums.map((album) => {
                    const coverSrc = resolveCoverSrc(
                      album.coverThumbPath || album.coverPath,
                      album.coverUpdatedAt,
                    );
                    const onDap = isAlbumPresentOnDapIndexed(album, dapPresenceIndex);
                    const isSyncingAlbum = Boolean(dapSyncingKeys[`album:${album.id}`]);
                    const editionTag = extractAlbumEditionTag(
                      album.title,
                      album.folderPath,
                      album.formatBadge,
                    );
                    return (
                      <div
                        key={album.id}
                        role="button"
                        tabIndex={0}
                        onClick={() => void handleSelectAlbum(album)}
                        onContextMenu={(e) => openAlbumContextMenu(e, album)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            void handleSelectAlbum(album);
                          }
                        }}
                        className="group h-full flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920] transition-colors overflow-hidden cursor-pointer"
                      >
                        <div className="relative aspect-square bg-[#0C0D10] overflow-hidden shrink-0">
                          {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                            <img
                              src={coverSrc}
                              alt={album.title}
                              loading="lazy"
                              decoding="async"
                              onError={() => markCoverFailed(coverSrc)}
                              className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
                            />
                          ) : (
                            <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                          )}

                          <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/70 to-transparent opacity-0 group-hover:opacity-100 transition-opacity" />

                          <div className="absolute right-2.5 bottom-2.5 flex items-center gap-1.5">
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                void syncAlbumToDap(album.id);
                              }}
                              disabled={isSyncingAlbum}
                              className={`w-8 h-8 rounded-full flex items-center justify-center transition-all ${
                                isSyncingAlbum
                                  ? 'bg-[#D4A853] text-[#111215] opacity-100'
                                  : onDap
                                    ? 'bg-emerald-500/90 text-[#08150F] opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 hover:bg-emerald-400'
                                    : 'bg-[#0C0D10]/90 border border-white/[0.15] text-[#ECEEF2] opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 hover:bg-[#1C2029]'
                              }`}
                              title={onDap ? `已在${dapLabel} · 重新同步` : `同步到${dapLabel}`}
                            >
                              {isSyncingAlbum ? (
                                <Loader2 className="w-3.5 h-3.5 animate-spin" />
                              ) : (
                                <Smartphone className="w-3.5 h-3.5" />
                              )}
                            </button>

                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                void playAlbum(album.id);
                              }}
                              className="w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center shadow-lg opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 transition-all"
                              title="播放专辑"
                            >
                              <Play className="w-4 h-4 fill-current ml-0.5" />
                            </button>
                          </div>
                        </div>

                        <div className="p-3 space-y-1 flex-1 flex flex-col justify-between">
                          <div className="space-y-1 min-w-0">
                            <div className="flex items-center justify-between gap-1.5">
                              <h3
                                title={album.title}
                                className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors line-clamp-1 flex-1 min-w-0"
                              >
                                {album.title}
                              </h3>
                              {onDap && (
                                <span
                                  title={`已同步至${dapLabel}`}
                                  className="px-1.5 py-[1px] rounded text-[11px] font-mono bg-emerald-500/12 text-emerald-300 shrink-0"
                                >
                                  已同步
                                </span>
                              )}
                            </div>
                            {artistDimension !== 'performer' && album.artist?.trim() && (
                              <p
                                title={album.artist}
                                className="text-[12px] text-[#9BA1AE] truncate"
                              >
                                {album.artist}
                              </p>
                            )}
                          </div>
                          <div className="flex items-center justify-between gap-1.5 pt-0.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                            <span
                              title={`${formatAudioSpec(album.sampleRate, album.bitDepth, album.formatBadge)}${editionTag ? ` · ${editionTag}` : ''}${album.officialDr && album.officialDr > 0 ? ` · DR${album.officialDr}` : ''}`}
                              className="truncate"
                            >
                              {formatAudioSpec(
                                album.sampleRate,
                                album.bitDepth,
                                album.formatBadge,
                              )}
                              {editionTag ? ` · ${editionTag}` : ''}
                            </span>
                            <span className="inline-flex items-center gap-1.5 shrink-0">
                              {album.officialDr != null && album.officialDr > 0 && (
                                <span
                                  title={`实测动态范围 DR${album.officialDr}`}
                                  className={`font-medium ${resolveAlbumDrClass(album.officialDr)}`}
                                >
                                  DR{album.officialDr}
                                </span>
                              )}
                              <span className="text-[#636978]">{album.trackCount}首</span>
                            </span>
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          ) : (
            <div className="space-y-3.5">
              {/* Classical / Label 3-Dimension Segmented Switcher */}
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div
                  role="tablist"
                  aria-label="曲库多维索引"
                  className="inline-flex items-center gap-1 p-1 rounded-xl bg-[#121419] border border-white/[0.07]"
                >
                  {(
                    [
                      { id: 'performer', label: '演出者' },
                      { id: 'composer', label: '作曲家' },
                      { id: 'label', label: '厂牌' },
                    ] as const
                  ).map((dim) => {
                    const active = artistDimension === dim.id;
                    return (
                      <button
                        key={dim.id}
                        type="button"
                        role="tab"
                        aria-selected={active}
                        onClick={() => handleSwitchArtistDimension(dim.id)}
                        className={`px-3.5 py-1.5 rounded-lg text-[12px] font-medium transition-colors ${
                          active
                            ? 'bg-[#D4A853]/15 text-[#D4A853]'
                            : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                        }`}
                      >
                        {dim.label}
                      </button>
                    );
                  })}
                </div>

                {!localLoading && artistGroups.length > 0 && (
                  <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                    共 <strong className="text-[#ECEEF2]">{artistGroups.length}</strong>{' '}
                    {artistDimension === 'label'
                      ? '家厂牌'
                      : artistDimension === 'composer'
                        ? '位作曲家'
                        : '位艺人'}
                  </span>
                )}
              </div>

              {localLoading ? (
                <div className="py-16 flex justify-center">
                  <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                </div>
              ) : artistGroups.length === 0 ? (
                <div className="py-20 text-center space-y-2.5 rounded-xl bg-[#121419] border border-white/[0.07]">
                  <Users className="w-9 h-9 text-[#636978] opacity-40 mx-auto" />
                  <p className="text-[15px] font-medium text-[#ECEEF2]">
                    {artistDimension === 'composer' && !hasAnyComposerMeta
                      ? '暂无作曲家索引'
                      : artistDimension === 'label' && !hasAnyLabelMeta
                        ? '暂无厂牌索引'
                        : localAlbums.length === 0
                          ? '本地曲库为空'
                          : `无匹配${artistDimensionLabel}`}
                  </p>
                  <p className="text-[12px] text-[#636978]">
                    {artistDimension === 'composer' && !hasAnyComposerMeta
                      ? '曲库内暂未解析到 Composer 标签'
                      : artistDimension === 'label' && !hasAnyLabelMeta
                        ? '曲库内暂未解析到 Label / Publisher 标签'
                        : localAlbums.length === 0
                          ? '添加音乐文件夹并扫描曲库后将按艺人归档'
                          : unplayedOnly &&
                              !highResOnly &&
                              formatFilter === 'ALL' &&
                              !query.trim()
                            ? '当前视图中的所有专辑均已播放'
                            : '请尝试调整筛选条件或搜索词'}
                  </p>
                  {localAlbums.length > 0 &&
                    (artistDimension === 'performer' ||
                      (artistDimension === 'composer' && hasAnyComposerMeta) ||
                      (artistDimension === 'label' && hasAnyLabelMeta)) &&
                    (formatFilter !== 'ALL' ||
                      highResOnly ||
                      unplayedOnly ||
                      query.trim() !== '') && (
                      <div className="pt-1.5 flex items-center justify-center">
                        <button
                          type="button"
                          onClick={() => {
                            setFormatFilter('ALL');
                            setHighResOnly(false);
                            setUnplayedOnly(false);
                            setQuery('');
                          }}
                          className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium"
                        >
                          清除筛选
                        </button>
                      </div>
                    )}
                </div>
              ) : (
                (() => {
                  const renderArtistCard = (group: ArtistGroup) => {
                    const coverSrc = resolveCoverSrc(
                      group.coverThumbPath || group.coverPath,
                      group.coverUpdatedAt,
                    );
                    const alphaBucket = getInitialBucket(group.name);
                    const isPlayingThisArtist = playingArtistKey === group.key;
                    return (
                      <div
                        key={group.key}
                        data-artist-key={group.key}
                        data-alpha-bucket={alphaBucket}
                        role="button"
                        tabIndex={0}
                        onClick={() => handleSelectArtist(group)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            handleSelectArtist(group);
                          }
                        }}
                        className="group h-full flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920] transition-colors overflow-hidden cursor-pointer"
                      >
                        <div className="relative aspect-square bg-[#0C0D10] overflow-hidden shrink-0">
                          {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                            <img
                              src={coverSrc}
                              alt={group.name}
                              loading="lazy"
                              decoding="async"
                              onError={() => markCoverFailed(coverSrc)}
                              className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
                            />
                          ) : (
                            <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                          )}

                          <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/70 to-transparent opacity-0 group-hover:opacity-100 transition-opacity" />

                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void handlePlayArtistAll(group);
                            }}
                            disabled={isPlayingThisArtist}
                            title={`播放 ${group.name} 全部曲目`}
                            className="absolute right-2.5 bottom-2.5 w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center shadow-lg opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 transition-all disabled:opacity-100"
                          >
                            {isPlayingThisArtist ? (
                              <Loader2 className="w-4 h-4 animate-spin" />
                            ) : (
                              <Play className="w-4 h-4 fill-current ml-0.5" />
                            )}
                          </button>
                        </div>

                        <div className="p-3 space-y-1 flex-1 flex flex-col justify-between">
                          <h3
                            title={group.name}
                            className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors truncate"
                          >
                            {group.name}
                          </h3>
                          <div className="flex items-center justify-between gap-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                            <span className="truncate">
                              {group.albumCount} 专辑 · {group.trackCount} 首
                            </span>
                            <span className="text-[#636978] shrink-0">
                              {formatDuration(group.totalDurationSecs)}
                            </span>
                          </div>
                        </div>
                      </div>
                    );
                  };

                  if (isVirtualizedArtistGrid) {
                    return (
                      <div ref={artistGridWrapperRef} className="relative">
                        <VirtualGrid
                          items={artistGroups}
                          minItemWidth={185}
                          gap={16}
                          minColumns={2}
                          maxColumns={6}
                          metaHeight={82}
                          overscanRows={3}
                          getKey={(g) => g.key}
                          renderItem={(g) => renderArtistCard(g)}
                          resetScrollKey={`artists-${artistDimension}-${formatFilter}-${highResOnly ? 'hr' : 'all'}-${unplayedOnly ? 'unp' : 'all'}-${deferredQuery}`}
                          scrollPositionRef={artistsGridScrollRef}
                          restoreScrollToken={restoreArtistsScrollToken}
                          hasFloatingBar={abCompareActive}
                          className={`h-[calc(100vh-280px)] min-h-[440px] overflow-y-auto ${
                            showAlphaRail ? 'pr-6' : 'pr-1'
                          }`}
                        />
                      </div>
                    );
                  }

                  return (
                    <div
                      ref={artistGridWrapperRef}
                      className={`grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4 ${
                        showAlphaRail ? 'pr-5' : ''
                      }`}
                    >
                      {artistGroups.map(renderArtistCard)}
                    </div>
                  );
                })()
              )}
            </div>
          )
        ) : tab === 'folders' ? (
          /* v8.0 Physical Folder Hierarchy Browser */
          <div className="space-y-4">
            {/* Breadcrumb & Folder Action Bar */}
            <div className="rounded-xl bg-[#121419] border border-white/[0.07] px-4 py-3 flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2 min-w-0 flex-wrap">
                {currentFolderPath !== null && (
                  <button
                    type="button"
                    onClick={() => handleNavigateFolder(folderBrowseData?.parentPath ?? null)}
                    className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-[#1C2029] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1 shrink-0 transition-colors"
                  >
                    <ArrowLeft className="w-3.5 h-3.5 text-[#D4A853]" />
                    <span>返回上级</span>
                  </button>
                )}

                <nav
                  aria-label="目录路径"
                  className="flex items-center gap-1 flex-wrap text-[12px] min-w-0"
                >
                  {folderBreadcrumbs.map((crumb, idx) => {
                    const isLast = idx === folderBreadcrumbs.length - 1;
                    return (
                      <React.Fragment key={`${crumb.path ?? 'root'}-${idx}`}>
                        {idx > 0 && <ChevronRight className="w-3.5 h-3.5 text-[#636978] shrink-0" />}
                        {isLast ? (
                          <span
                            title={crumb.path || crumb.label}
                            className="text-[#ECEEF2] font-medium truncate max-w-[260px]"
                          >
                            {crumb.label}
                          </span>
                        ) : (
                          <button
                            type="button"
                            onClick={() => handleNavigateFolder(crumb.path)}
                            title={crumb.path || crumb.label}
                            className="text-[#9BA1AE] hover:text-[#D4A853] transition-colors truncate max-w-[200px]"
                          >
                            {crumb.label}
                          </button>
                        )}
                      </React.Fragment>
                    );
                  })}
                </nav>
              </div>

              <div className="flex items-center gap-2 shrink-0 flex-wrap">
                {currentFolderPath !== null && (
                  <>
                    <button
                      type="button"
                      onClick={() => void handlePlayFolder(currentFolderPath)}
                      disabled={playingFolderPath !== null}
                      className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                    >
                      {playingFolderPath === currentFolderPath ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin" />
                      ) : (
                        <Play className="w-3.5 h-3.5 fill-current" />
                      )}
                      <span>
                        {playingFolderPath === currentFolderPath ? '加载中...' : '播放此目录'}
                      </span>
                    </button>

                    <button
                      type="button"
                      onClick={() => void handleOpenFolder(currentFolderPath)}
                      className="px-2.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors"
                    >
                      <FolderOpen className="w-3.5 h-3.5 text-[#9BA1AE]" />
                      <span>打开目录</span>
                    </button>
                  </>
                )}

                <button
                  type="button"
                  onClick={() => void loadFolderBrowse(currentFolderPath, true)}
                  disabled={folderBrowseLoading}
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 text-[#9BA1AE] ${folderBrowseLoading ? 'animate-spin' : ''}`}
                  />
                  <span>刷新</span>
                </button>
              </div>
            </div>

            {folderBrowseError && !folderBrowseLoading ? (
              <div className="rounded-xl bg-rose-500/10 border border-rose-500/25 px-4 py-3 flex items-center justify-between gap-3 text-[12px] text-rose-200">
                <span className="truncate">{folderBrowseError}</span>
                <button
                  type="button"
                  onClick={() => void loadFolderBrowse(currentFolderPath, true)}
                  className="px-3 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] text-[#ECEEF2] shrink-0"
                >
                  重试
                </button>
              </div>
            ) : folderBrowseLoading && !folderBrowseData ? (
              <div className="py-16 flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
                <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                <span className="text-[13px]">正在加载目录结构...</span>
              </div>
            ) : filteredFolderSubfolders.length === 0 && filteredFolderTracks.length === 0 ? (
              <div className="py-20 text-center space-y-2.5 rounded-xl bg-[#121419] border border-white/[0.07]">
                <FolderTree className="w-9 h-9 text-[#636978] opacity-40 mx-auto" />
                <p className="text-[15px] font-medium text-[#ECEEF2]">
                  {currentFolderPath === null ? '尚未配置音乐目录' : '当前目录无音频文件'}
                </p>
                <p className="text-[12px] text-[#636978]">
                  {currentFolderPath === null
                    ? '添加本地音乐目录并扫描后即可按文件夹结构浏览'
                    : '调整筛选条件或返回上级目录'}
                </p>
              </div>
            ) : (
              <>
                {filteredFolderSubfolders.length > 0 && (
                  <section className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                      <span>
                        {currentFolderPath === null ? '曲库根目录' : '子目录'} (
                        {filteredFolderSubfolders.length})
                      </span>
                    </div>

                    <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden divide-y divide-white/[0.05]">
                      {filteredFolderSubfolders.map((folder) => {
                        const coverSrc = resolveCoverSrc(
                          folder.coverThumbPath || folder.coverPath,
                        );
                        const specLabel = folder.formatSummary
                          ? normalizeCardFormatSpec(folder.formatSummary) || folder.formatSummary
                          : '';
                        const isPlayingThisFolder = playingFolderPath === folder.path;
                        return (
                          <div
                            key={folder.path}
                            role="button"
                            tabIndex={0}
                            onClick={() => handleNavigateFolder(folder.path)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                handleNavigateFolder(folder.path);
                              }
                            }}
                            className="group px-4 py-3 flex items-center gap-3.5 hover:bg-[#161920] transition-colors cursor-pointer"
                          >
                            <div className="w-11 h-11 rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0 flex items-center justify-center">
                              {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                                <img
                                  src={coverSrc}
                                  alt={folder.name}
                                  loading="lazy"
                                  decoding="async"
                                  onError={() => markCoverFailed(coverSrc)}
                                  className="w-full h-full object-cover"
                                />
                              ) : (
                                <Folder className="w-5 h-5 text-[#D4A853]/80" />
                              )}
                            </div>

                            <div className="min-w-0 flex-1 space-y-0.5">
                              <div className="flex items-center gap-2 min-w-0">
                                <p
                                  title={folder.name}
                                  className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] truncate transition-colors"
                                >
                                  {folder.name}
                                </p>
                                {folder.isRoot && (
                                  <span className="px-1.5 py-[1px] rounded text-[11px] font-mono bg-white/[0.06] text-[#9BA1AE] shrink-0">
                                    根目录
                                  </span>
                                )}
                              </div>
                              <div className="flex items-center gap-2 flex-wrap text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                                {folder.subfolderCount > 0 && (
                                  <span>{folder.subfolderCount} 个子目录</span>
                                )}
                                {folder.subfolderCount > 0 && (
                                  <span className="text-[#636978]">·</span>
                                )}
                                <span>{folder.totalTrackCount} 首曲目</span>
                                {specLabel && (
                                  <>
                                    <span className="text-[#636978]">·</span>
                                    <span className="truncate max-w-[260px]">{specLabel}</span>
                                  </>
                                )}
                              </div>
                              {folder.isRoot && (
                                <p
                                  title={folder.path}
                                  className="text-[11px] font-mono text-[#636978] truncate"
                                >
                                  {folder.path}
                                </p>
                              )}
                            </div>

                            <div
                              className="flex items-center gap-2 shrink-0"
                              onClick={(e) => e.stopPropagation()}
                            >
                              <button
                                type="button"
                                onClick={() => void handlePlayFolder(folder.path)}
                                disabled={
                                  playingFolderPath !== null || folder.totalTrackCount === 0
                                }
                                title="播放此目录下全部音轨"
                                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215] border border-white/[0.08] hover:border-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                              >
                                {isPlayingThisFolder ? (
                                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                                ) : (
                                  <Play className="w-3.5 h-3.5 fill-current" />
                                )}
                                <span>{isPlayingThisFolder ? '加载中...' : '播放此目录'}</span>
                              </button>
                              <ChevronRight className="w-4 h-4 text-[#636978] group-hover:text-[#9BA1AE] transition-colors" />
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </section>
                )}

                {filteredFolderTracks.length > 0 && (
                  <section className="space-y-3">
                    <div className="flex items-center justify-between gap-3">
                      <div className="flex items-center gap-2">
                        <Music2 className="w-4 h-4 text-[#D4A853]" />
                        <h3 className="text-[15px] font-semibold text-[#ECEEF2]">当前目录曲目</h3>
                        <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                          {filteredFolderTracks.length} 首
                        </span>
                      </div>
                      <button
                        type="button"
                        onClick={() =>
                          void playTrack(filteredFolderTracks[0].id, folderTrackIds)
                        }
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                      >
                        <Play className="w-3.5 h-3.5 fill-current text-[#D4A853]" />
                        <span>播放当前曲目</span>
                      </button>
                    </div>

                    <BatchActionBar
                      count={folderTrackSelection.selectedCount}
                      unitLabel="首曲目"
                      allSelected={folderTrackSelection.allVisibleSelected}
                      onToggleSelectAll={folderTrackSelection.toggleAllVisible}
                      onInvertSelection={folderTrackSelection.invertVisible}
                      onClear={folderTrackSelection.clearSelection}
                      actions={folderTracksBatchActions}
                    />

                    <LibraryTrackTable
                      tracks={filteredFolderTracks}
                      loading={folderBrowseLoading}
                      currentPlayingTrackId={currentPlayingTrackId}
                      isAudioPlaying={isAudioPlaying}
                      dapSyncingKeys={dapSyncingKeys}
                      dapLabel={dapLabel}
                      albumTitleById={albumTitleById}
                      resetScrollKey={`folder-${currentFolderPath ?? 'root'}-${formatFilter}-${deferredQuery}`}
                      scrollPositionRef={persistedLibraryVirtualScroll.folderTracks}
                      className={
                        filteredFolderTracks.length > 12
                          ? 'h-[calc(100vh-360px)] min-h-[360px] max-h-[680px] overflow-auto'
                          : 'max-h-[640px] overflow-auto'
                      }
                      selectable
                      selectedTrackIds={folderTrackSelection.selectedSet}
                      allSelected={folderTrackSelection.allVisibleSelected}
                      someSelected={folderTrackSelection.someVisibleSelected}
                      onToggleSelectTrack={(track, idx, shiftKey) =>
                        folderTrackSelection.toggleItem(track.id, idx, shiftKey)
                      }
                      onToggleSelectAll={folderTrackSelection.toggleAllVisible}
                      onPlayTrack={handlePlayFolderTrackFromTable}
                      onPlayNext={handlePlayNextFromTable}
                      onAppendQueue={handleAppendQueueFromTable}
                      onSyncTrackToDap={handleSyncTrackFromTable}
                      onToggleFavorite={handleToggleTrackFavoriteFromTable}
                      onDeleteTrack={handleDeleteTrackFromTable}
                      onContextMenu={handleFolderTrackContextMenu}
                    />
                  </section>
                )}
              </>
            )}
          </div>
        ) : tab === 'history' ? (
          /* v8.0 Play History — Recently Played & Most Played Rankings */
          <div className="space-y-5">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="inline-flex items-center gap-1 p-1 rounded-xl bg-[#121419] border border-white/[0.07]">
                <button
                  type="button"
                  onClick={() => setHistoryMode('recent')}
                  className={`px-3.5 py-1.5 rounded-lg text-[12px] font-medium transition-colors ${
                    historyMode === 'recent'
                      ? 'bg-[#D4A853]/15 text-[#D4A853]'
                      : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                  }`}
                >
                  最近播放
                </button>
                <button
                  type="button"
                  onClick={() => setHistoryMode('top')}
                  className={`px-3.5 py-1.5 rounded-lg text-[12px] font-medium transition-colors ${
                    historyMode === 'top'
                      ? 'bg-[#D4A853]/15 text-[#D4A853]'
                      : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                  }`}
                >
                  常听排行
                </button>
              </div>

              <div className="flex items-center gap-2.5">
                <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                  {historyAlbums.length} 张专辑 · {historyTracks.length} 首单曲
                </span>
                <button
                  type="button"
                  onClick={() => {
                    setHistoryLoading(true);
                    void refreshPlayHistory().finally(() => setHistoryLoading(false));
                  }}
                  disabled={historyLoading}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 text-[#9BA1AE] ${historyLoading ? 'animate-spin' : ''}`}
                  />
                  <span>刷新</span>
                </button>
              </div>
            </div>

            {historyLoading && historyAlbums.length === 0 && historyTracks.length === 0 ? (
              <div className="py-16 flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
                <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                <span className="text-[13px]">正在加载播放历史...</span>
              </div>
            ) : historyAlbums.length === 0 && historyTracks.length === 0 ? (
              <div className="py-20 text-center space-y-2.5 rounded-xl bg-[#121419] border border-white/[0.07]">
                <Clock className="w-9 h-9 text-[#636978] opacity-40 mx-auto" />
                <p className="text-[15px] font-medium text-[#ECEEF2]">暂无播放记录</p>
                <p className="text-[12px] text-[#636978]">
                  播放本地专辑或单曲后，收听记录与播放次数将自动统计在此
                </p>
              </div>
            ) : (
              <>
                {historyAlbums.length > 0 && (
                  <section className="space-y-3">
                    <div className="flex items-center gap-2">
                      <Disc3 className="w-4 h-4 text-[#D4A853]" />
                      <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                        {historyMode === 'recent' ? '最近播放专辑' : '常听专辑排行'}
                      </h3>
                      <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                        {historyAlbums.length} 张
                      </span>
                    </div>

                    {(() => {
                      const renderHistoryAlbumCard = (
                        {
                          album,
                          playCount,
                          lastPlayedAt,
                        }: (typeof historyAlbums)[number],
                        idx: number,
                      ) => {
                        const coverSrc = resolveCoverSrc(
                          album.coverThumbPath || album.coverPath,
                          album.coverUpdatedAt,
                        );
                        return (
                          <div
                            key={album.id}
                            data-history-album-card="true"
                            role="button"
                            tabIndex={0}
                            onClick={() => void handleSelectAlbum(album)}
                            onContextMenu={(e) => openAlbumContextMenu(e, album)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                void handleSelectAlbum(album);
                              }
                            }}
                            className="group h-full flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920] transition-colors overflow-hidden cursor-pointer"
                          >
                            <div className="relative aspect-square bg-[#0C0D10] overflow-hidden shrink-0">
                              {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                                <img
                                  src={coverSrc}
                                  alt={album.title}
                                  loading="lazy"
                                  decoding="async"
                                  onError={() => markCoverFailed(coverSrc)}
                                  className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
                                />
                              ) : (
                                <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                              )}

                              {historyMode === 'top' && (
                                <span className="absolute top-2 left-2 px-1.5 py-0.5 rounded bg-[#0C0D10]/85 border border-white/[0.1] font-mono text-[11px] tabular-nums text-[#D4A853]">
                                  #{String(idx + 1).padStart(2, '0')}
                                </span>
                              )}

                              <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/70 to-transparent opacity-0 group-hover:opacity-100 transition-opacity" />

                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void playAlbum(album.id);
                                }}
                                className="absolute right-2.5 bottom-2.5 w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center shadow-lg opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 transition-all"
                                title="播放专辑"
                              >
                                <Play className="w-4 h-4 fill-current ml-0.5" />
                              </button>
                            </div>

                            <div className="p-3 space-y-1 flex-1 flex flex-col justify-between">
                              <div className="space-y-0.5 min-w-0">
                                <h4
                                  title={album.title}
                                  className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors truncate"
                                >
                                  {album.title}
                                </h4>
                                <p
                                  title={album.artist || '未知艺人'}
                                  className="text-[12px] text-[#9BA1AE] truncate"
                                >
                                  {album.artist || '未知艺人'}
                                </p>
                              </div>

                              <div className="flex items-center justify-between gap-1.5 pt-0.5 text-[11px] font-mono tabular-nums">
                                {historyMode === 'top' ? (
                                  <>
                                    <span className="text-[#D4A853]">播放 {playCount} 次</span>
                                    <span className="text-[#636978] truncate">
                                      {formatRelativeTime(lastPlayedAt)}
                                    </span>
                                  </>
                                ) : (
                                  <>
                                    <span className="text-[#9BA1AE] truncate">
                                      {formatRelativeTime(lastPlayedAt)}
                                    </span>
                                    <span className="text-[#636978] shrink-0">
                                      播放 {playCount} 次
                                    </span>
                                  </>
                                )}
                              </div>
                            </div>
                          </div>
                        );
                      };

                      if (historyAlbums.length > 24) {
                        return (
                          <VirtualGrid
                            items={historyAlbums}
                            minItemWidth={185}
                            gap={16}
                            minColumns={2}
                            maxColumns={6}
                            metaHeight={86}
                            overscanRows={2}
                            getKey={(item) => item.album.id}
                            renderItem={renderHistoryAlbumCard}
                            resetScrollKey={`hist-alb-${historyMode}-${formatFilter}-${deferredQuery}`}
                            hasFloatingBar={abCompareActive}
                            className="h-[480px] overflow-y-auto pr-1"
                          />
                        );
                      }

                      return (
                        <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4">
                          {historyAlbums.map(renderHistoryAlbumCard)}
                        </div>
                      );
                    })()}
                  </section>
                )}

                {historyTracks.length > 0 && (
                  <section className="space-y-3">
                    <div className="flex items-center justify-between gap-3">
                      <div className="flex items-center gap-2">
                        <Music2 className="w-4 h-4 text-[#D4A853]" />
                        <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                          {historyMode === 'recent' ? '最近播放单曲' : '常听单曲排行'}
                        </h3>
                        <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                          {historyTracks.length} 首
                        </span>
                      </div>

                      <button
                        type="button"
                        onClick={() =>
                          void playTrack(historyTracks[0].track.id, historyTrackIds)
                        }
                        className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                      >
                        <Play className="w-3.5 h-3.5 fill-current" />
                        <span>播放全部</span>
                      </button>
                    </div>

                    {(() => {
                      const renderHistoryTrackRow = (
                        {
                          track,
                          playCount,
                          lastPlayedAt,
                        }: (typeof historyTracks)[number],
                        idx: number,
                      ) => {
                        const isCurrent = currentPlayingTrackId === track.id;
                        const matchedAlbum = albumById.get(track.albumId);
                        const specText = formatAudioSpec(
                          track.sampleRate,
                          track.bitDepth,
                          track.format,
                          track.bitrateKbps,
                        );
                        return (
                          <div
                            key={track.id}
                            data-history-track-row="true"
                            style={{ height: 56 }}
                            onDoubleClick={() => void playTrack(track.id, historyTrackIds)}
                            onContextMenu={(e) =>
                              openTrackContextMenu(e, track, {
                                playAction: () => void playTrack(track.id, historyTrackIds),
                                albumTitle: matchedAlbum?.title,
                                folderPath: matchedAlbum?.folderPath,
                              })
                            }
                            className={`group px-4 h-[56px] border-b border-white/[0.05] flex items-center gap-3 transition-colors cursor-pointer ${
                              isCurrent ? 'bg-[#D4A853]/10' : 'hover:bg-white/[0.03]'
                            }`}
                          >
                            {historyMode === 'top' && (
                              <span className="w-7 text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0">
                                {String(idx + 1).padStart(2, '0')}
                              </span>
                            )}

                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                void playTrack(track.id, historyTrackIds);
                              }}
                              title="播放此曲"
                              className={`w-7 h-7 rounded-full flex items-center justify-center shrink-0 transition-colors ${
                                isCurrent
                                  ? 'bg-[#D4A853] text-[#111215]'
                                  : 'bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215]'
                              }`}
                            >
                              <Play className="w-3 h-3 fill-current ml-0.5" />
                            </button>

                            <div className="min-w-0 flex-1">
                              <p
                                title={track.title}
                                className={`text-[13px] font-medium truncate ${
                                  isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                                }`}
                              >
                                {track.title}
                              </p>
                              <p
                                title={`${track.artist || '未知艺人'}${matchedAlbum ? ` · ${matchedAlbum.title}` : ''}`}
                                className="text-[11px] text-[#9BA1AE] truncate"
                              >
                                {track.artist || '未知艺人'}
                                {matchedAlbum ? ` · ${matchedAlbum.title}` : ''}
                              </p>
                            </div>

                            <span
                              title={specText}
                              className="hidden xl:inline-block text-[11px] font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap shrink-0"
                            >
                              {specText}
                            </span>

                            <span
                              className={`font-mono text-[12px] tabular-nums shrink-0 ${
                                historyMode === 'top' ? 'text-[#D4A853] font-medium' : 'text-[#9BA1AE]'
                              }`}
                            >
                              播放 {playCount} 次
                            </span>

                            <span className="hidden sm:inline-block w-24 text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0">
                              {formatRelativeTime(lastPlayedAt)}
                            </span>

                            <span className="w-12 text-right font-mono text-[12px] tabular-nums text-[#636978] shrink-0">
                              {formatDuration(track.durationSecs)}
                            </span>
                          </div>
                        );
                      };

                      return (
                        <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden">
                          {historyTracks.length > 24 ? (
                            <VirtualList
                              items={historyTracks}
                              itemHeight={56}
                              overscan={8}
                              getKey={(item) => item.track.id}
                              renderItem={renderHistoryTrackRow}
                              resetScrollKey={`hist-trk-${historyMode}-${formatFilter}-${deferredQuery}`}
                              hasFloatingBar={abCompareActive}
                              className="h-[calc(100vh-340px)] min-h-[380px] max-h-[600px] overflow-y-auto"
                            />
                          ) : (
                            historyTracks.map(renderHistoryTrackRow)
                          )}
                        </div>
                      );
                    })()}
                  </section>
                )}
              </>
            )}
          </div>
        ) : (
          /* Albums & Favorites View */
          <>
            {/* Surface B (2) — Favorite Tracks Section (Level-1 only) */}
            {!selectedAlbum && tab === 'favorites' && filteredFavoriteTracks.length > 0 && (
              <section className="space-y-3">
                <div className="flex items-center justify-between gap-4">
                  <div className="flex items-center gap-2">
                    <Heart className="w-4 h-4 text-rose-400 fill-current" />
                    <h3 className="text-[15px] font-semibold text-[#ECEEF2]">我喜欢的单曲</h3>
                    <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                      {filteredFavoriteTracks.length} 首
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() =>
                      void playTrack(filteredFavoriteTracks[0].id, favoriteTrackIds)
                    }
                    className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5"
                  >
                    <Play className="w-3.5 h-3.5 fill-current" />
                    <span>播放全部</span>
                  </button>
                </div>

                <BatchActionBar
                  count={favTrackSelection.selectedCount}
                  unitLabel="首曲目"
                  allSelected={favTrackSelection.allVisibleSelected}
                  onToggleSelectAll={favTrackSelection.toggleAllVisible}
                  onInvertSelection={favTrackSelection.invertVisible}
                  onClear={favTrackSelection.clearSelection}
                  actions={favTracksBatchActions}
                />

                <LibraryTrackTable
                  tracks={filteredFavoriteTracks}
                  currentPlayingTrackId={currentPlayingTrackId}
                  isAudioPlaying={isAudioPlaying}
                  dapSyncingKeys={dapSyncingKeys}
                  dapLabel={dapLabel}
                  albumTitleById={albumTitleById}
                  resetScrollKey={`fav-tracks-${formatFilter}-${highResOnly ? 'hr' : 'all'}-${unplayedOnly ? 'unp' : 'all'}-${deferredQuery}`}
                  scrollPositionRef={persistedLibraryVirtualScroll.favTracks}
                  className={
                    filteredFavoriteTracks.length > 7
                      ? 'h-[360px] overflow-auto'
                      : 'max-h-[380px] overflow-auto'
                  }
                  selectable
                  selectedTrackIds={favTrackSelection.selectedSet}
                  allSelected={favTrackSelection.allVisibleSelected}
                  someSelected={favTrackSelection.someVisibleSelected}
                  onToggleSelectTrack={(track, idx, shiftKey) => {
                    if (albumSelection.selectedCount > 0) {
                      albumSelection.clearSelection();
                      setAlbumBatchMode(false);
                    }
                    favTrackSelection.toggleItem(track.id, idx, shiftKey);
                  }}
                  onToggleSelectAll={() => {
                    if (albumSelection.selectedCount > 0) {
                      albumSelection.clearSelection();
                      setAlbumBatchMode(false);
                    }
                    favTrackSelection.toggleAllVisible();
                  }}
                  onPlayTrack={handlePlayFavoriteTrackFromTable}
                  onPlayNext={handlePlayNextFromTable}
                  onAppendQueue={handleAppendQueueFromTable}
                  onSyncTrackToDap={handleSyncTrackFromTable}
                  onToggleFavorite={handleToggleTrackFavoriteFromTable}
                  onDeleteTrack={handleDeleteTrackFromTable}
                  onContextMenu={handleFavoriteTrackContextMenu}
                />
              </section>
            )}

            {/* Surface A — Level-1 Albums Grid / List */}
            <div>
              {localLoading ? (
                <div className="py-16 flex justify-center">
                  <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                </div>
              ) : filteredAlbums.length === 0 &&
                (tab !== 'favorites' || filteredFavoriteTracks.length === 0) ? (
                localAlbums.length === 0 && isScanBarVisible ? (
                  <div className="py-16 px-6 text-center space-y-4 rounded-xl bg-[#121419] border border-[#D4A853]/25">
                    <Loader2 className="w-9 h-9 text-[#D4A853] animate-spin mx-auto" />
                    <div className="space-y-1">
                      <p className="text-[15px] font-medium text-[#ECEEF2]">
                        {isScanDiscovering
                          ? '正在遍历所选音乐目录...'
                          : '正在导入本地音乐曲库...'}
                      </p>
                      <p className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        {isScanDiscovering
                          ? `已发现 ${scanFilesTotal} 个音频文件 · ${scanDirsTotal} 个目录`
                          : `${scanFilesDone} / ${scanFilesTotal} 文件 · 已入库 ${scanAlbumsIndexed} 张专辑 (${scanTracksIndexed} 首)${scanEtaText ? ` · 预计剩余 ${scanEtaText}` : ''}`}
                      </p>
                      {scanCurrentDir && (
                        <p className="text-[11px] font-mono text-[#636978] truncate max-w-[460px] mx-auto">
                          {scanCurrentDir}
                        </p>
                      )}
                    </div>
                    <div className="max-w-[420px] mx-auto space-y-1.5">
                      <div className="w-full h-1.5 rounded-full bg-white/[0.08] overflow-hidden">
                        <div
                          className={`h-full bg-[#D4A853] transition-all duration-200 ${
                            isScanDiscovering ? 'animate-pulse' : ''
                          }`}
                          style={{ width: isScanDiscovering ? '18%' : `${Math.max(3, scanPct)}%` }}
                        />
                      </div>
                      {!isScanDiscovering && (
                        <p className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                          {scanPct}%
                        </p>
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="py-20 text-center space-y-2.5 rounded-xl bg-[#121419] border border-white/[0.07]">
                    <Music2 className="w-9 h-9 text-[#636978] opacity-40 mx-auto" />
                    <p className="text-[15px] font-medium text-[#ECEEF2]">
                      {localAlbums.length === 0
                        ? '本地曲库为空'
                        : tab === 'favorites' &&
                            formatFilter === 'ALL' &&
                            !highResOnly &&
                            !unplayedOnly &&
                            query.trim() === ''
                          ? '暂无收藏内容'
                          : '无匹配专辑'}
                    </p>
                    <p className="text-[12px] text-[#636978]">
                      {localAlbums.length === 0
                        ? '添加音乐文件夹或将目录拖入窗口'
                        : tab === 'favorites' &&
                            formatFilter === 'ALL' &&
                            !highResOnly &&
                            !unplayedOnly &&
                            query.trim() === ''
                          ? '收藏的专辑与单曲将显示在此处'
                          : unplayedOnly &&
                              !highResOnly &&
                              formatFilter === 'ALL' &&
                              query.trim() === ''
                            ? '当前视图中的所有专辑均已播放'
                            : '请尝试调整筛选条件或搜索词'}
                    </p>
                    {localAlbums.length === 0 ? (
                      <div className="pt-1.5 flex items-center justify-center flex-wrap gap-2">
                        <button
                          type="button"
                          onClick={() => void handleAddFolder()}
                          className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium"
                        >
                          添加目录
                        </button>
                        <button
                          type="button"
                          onClick={() => void scanLibraryAll()}
                          disabled={localScanning}
                          className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] disabled:opacity-50"
                        >
                          扫描曲库
                        </button>
                        <button
                          type="button"
                          onClick={() => void refreshLibrary()}
                          className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
                        >
                          刷新
                        </button>
                      </div>
                    ) : formatFilter !== 'ALL' ||
                      highResOnly ||
                      unplayedOnly ||
                      query.trim() !== '' ? (
                      <div className="pt-1.5 flex items-center justify-center flex-wrap gap-2">
                        <button
                          type="button"
                          onClick={() => {
                            setFormatFilter('ALL');
                            setHighResOnly(false);
                            setUnplayedOnly(false);
                            setQuery('');
                          }}
                          className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium"
                        >
                          清除筛选
                        </button>
                        <button
                          type="button"
                          onClick={() => void scanLibraryAll()}
                          disabled={localScanning}
                          className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] disabled:opacity-50"
                        >
                          扫描曲库
                        </button>
                      </div>
                    ) : null}
                  </div>
                )
              ) : filteredAlbums.length > 0 ? (
                <div className="space-y-3.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    {tab === 'favorites' ? (
                      <h3 className="text-[15px] font-semibold tabular-nums text-[#ECEEF2]">
                        收藏的专辑 ({filteredAlbums.length})
                      </h3>
                    ) : isAlbumBatchActive && albumSelection.selectedCount === 0 ? (
                      <div className="w-full rounded-xl bg-[#121419] border border-[#D4A853]/30 px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-[12px]">
                        <span className="text-[#ECEEF2]">
                          已进入批量管理模式：点击专辑卡片勾选，支持{' '}
                          <kbd className="px-1.5 py-0.5 rounded bg-white/[0.07] font-mono text-[11px] text-[#D4A853]">
                            Shift + 点击
                          </kbd>{' '}
                          连续区间选择
                        </span>
                        <div className="flex items-center gap-2">
                          <button
                            type="button"
                            onClick={() => albumSelection.selectAllVisible()}
                            className="px-2.5 py-1 rounded-md bg-white/[0.06] hover:bg-white/[0.11] text-[#ECEEF2] text-[12px] font-medium tabular-nums"
                          >
                            全选当前 ({filteredAlbums.length})
                          </button>
                          <button
                            type="button"
                            onClick={() => setAlbumBatchMode(false)}
                            className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] text-[12px]"
                          >
                            退出 (Esc)
                          </button>
                        </div>
                      </div>
                    ) : null}
                  </div>

                  <BatchActionBar
                    count={albumSelection.selectedCount}
                    unitLabel="张专辑"
                    summaryText={`共 ${selectedAlbumsTrackCount} 首曲目`}
                    allSelected={albumSelection.allVisibleSelected}
                    onToggleSelectAll={albumSelection.toggleAllVisible}
                    onInvertSelection={albumSelection.invertVisible}
                    onClear={() => {
                      albumSelection.clearSelection();
                      setAlbumBatchMode(false);
                    }}
                    actions={albumBatchActions}
                  />

                  {viewMode === 'grid' ? (
                    (() => {
                      const renderLocalAlbumCard = (album: LocalAlbum, index: number) => {
                        const coverSrc = resolveCoverSrc(
                          album.coverThumbPath || album.coverPath,
                          album.coverUpdatedAt,
                        );
                        const isBatchSelected = albumSelection.isSelected(album.id);
                        const isSelected = selectedAlbumId === album.id;
                        const isLastViewed =
                          !isSelected && !isBatchSelected && lastViewedAlbumId === album.id;
                        const onDap = isAlbumPresentOnDapIndexed(album, dapPresenceIndex);
                        const isSyncingAlbum = Boolean(dapSyncingKeys[`album:${album.id}`]);
                        const editionTag = extractAlbumEditionTag(
                          album.title,
                          album.folderPath,
                          album.formatBadge,
                        );
                        const alphaBucket = getInitialBucket(getAlbumAlphaKey(album));
                        return (
                          <div
                            key={album.id}
                            data-album-id={album.id}
                            data-alpha-bucket={alphaBucket}
                            role="button"
                            tabIndex={0}
                            onClick={(e) => handleAlbumCardOrRowClick(e, album, index)}
                            onContextMenu={(e) => openAlbumContextMenu(e, album)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                if (albumBatchMode) {
                                  albumSelection.toggleItem(album.id, index, e.shiftKey);
                                } else {
                                  void handleSelectAlbum(album);
                                }
                              }
                            }}
                            className={`group h-full flex flex-col rounded-xl bg-[#121419] border transition-colors overflow-hidden cursor-pointer ${
                              isBatchSelected
                                ? 'border-[#D4A853] ring-1 ring-[#D4A853]/35 bg-[#161920]'
                                : isSelected
                                  ? 'border-[#D4A853]/70 bg-[#161920]'
                                  : isLastViewed
                                    ? 'border-[#D4A853]/55 ring-1 ring-[#D4A853]/25 bg-[#161920]'
                                    : 'border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920]'
                            }`}
                          >
                            <div className="relative aspect-square bg-[#0C0D10] overflow-hidden shrink-0">
                              {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                                <img
                                  src={coverSrc}
                                  alt={album.title}
                                  loading="lazy"
                                  decoding="async"
                                  onError={() => markCoverFailed(coverSrc)}
                                  className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
                                />
                              ) : (
                                <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                              )}

                              <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/70 to-transparent opacity-0 group-hover:opacity-100 transition-opacity" />

                              {/* Top-left hover controls: Favorite & Change Cover */}
                              <div className="absolute top-2 left-2 flex items-center gap-1.5">
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void toggleAlbumFavorite(album.id);
                                  }}
                                  className={`p-1.5 rounded-full bg-[#0C0D10]/90 transition-all ${
                                    album.isFavorite
                                      ? 'text-rose-400'
                                      : 'text-white/75 opacity-0 group-hover:opacity-100 hover:text-rose-300'
                                  }`}
                                  title={album.isFavorite ? '取消收藏' : '收藏专辑'}
                                >
                                  <Heart
                                    className={`w-3.5 h-3.5 ${album.isFavorite ? 'fill-current' : ''}`}
                                  />
                                </button>
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    setCoverTarget({ kind: 'local', album });
                                  }}
                                  className="p-1.5 rounded-full bg-[#0C0D10]/90 text-white/80 opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] transition-all"
                                  title="更换封面"
                                >
                                  <ImageIcon className="w-3.5 h-3.5" />
                                </button>
                              </div>

                              {/* Top-right batch selection checkbox */}
                              {isAlbumBatchActive && (
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    if (!albumBatchMode) {
                                      setAlbumBatchMode(true);
                                    }
                                    albumSelection.toggleItem(album.id, index, e.shiftKey);
                                  }}
                                  aria-label={isBatchSelected ? '取消勾选专辑' : '勾选专辑'}
                                  className={`absolute top-2 right-2 z-10 w-6 h-6 rounded-md border flex items-center justify-center transition-all ${
                                    isBatchSelected
                                      ? 'bg-[#D4A853] border-[#D4A853] text-[#111215] shadow-md'
                                      : 'bg-black/65 border-white/30 text-transparent hover:border-[#D4A853]/80'
                                  }`}
                                >
                                  <Check className="w-3.5 h-3.5 stroke-[3]" />
                                </button>
                              )}

                              {/* Bottom-right hover controls: Sync Player & Play */}
                              <div className="absolute right-2.5 bottom-2.5 flex items-center gap-1.5">
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void syncAlbumToDap(album.id);
                                  }}
                                  disabled={isSyncingAlbum}
                                  className={`w-8 h-8 rounded-full flex items-center justify-center transition-all ${
                                    isSyncingAlbum
                                      ? 'bg-[#D4A853] text-[#111215] opacity-100'
                                      : onDap
                                        ? 'bg-emerald-500/90 text-[#08150F] opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 hover:bg-emerald-400'
                                        : 'bg-[#0C0D10]/90 border border-white/[0.15] text-[#ECEEF2] opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 hover:bg-[#1C2029]'
                                  }`}
                                  title={
                                    onDap
                                      ? `已在${dapLabel} · 重新同步`
                                      : `同步到${dapLabel}`
                                  }
                                >
                                  {isSyncingAlbum ? (
                                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                                  ) : (
                                    <Smartphone className="w-3.5 h-3.5" />
                                  )}
                                </button>

                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void playAlbum(album.id);
                                  }}
                                  className="w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center shadow-lg opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 transition-all"
                                  title="播放专辑"
                                >
                                  <Play className="w-4 h-4 fill-current ml-0.5" />
                                </button>
                              </div>
                            </div>

                            <div className="p-3 space-y-1 flex-1 flex flex-col justify-between">
                              <div className="space-y-1 min-w-0">
                                <div className="flex items-center justify-between gap-1.5">
                                  <h3
                                    title={album.title}
                                    className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors line-clamp-1 flex-1 min-w-0"
                                  >
                                    {album.title}
                                  </h3>
                                  {onDap && (
                                    <span
                                      title={`已同步至${dapLabel}`}
                                      className="px-1.5 py-[1px] rounded text-[11px] font-mono bg-emerald-500/12 text-emerald-300 shrink-0"
                                    >
                                      已同步
                                    </span>
                                  )}
                                </div>
                                <p
                                  title={album.artist || '未知艺人'}
                                  className="text-[12px] text-[#9BA1AE] truncate"
                                >
                                  {album.artist || '未知艺人'}
                                </p>
                              </div>
                              <div className="flex items-center justify-between gap-1.5 pt-0.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                                <span
                                  title={`${formatAudioSpec(album.sampleRate, album.bitDepth, album.formatBadge)}${editionTag ? ` · ${editionTag}` : ''}${album.officialDr && album.officialDr > 0 ? ` · DR${album.officialDr}` : ''}`}
                                  className="truncate"
                                >
                                  {formatAudioSpec(
                                    album.sampleRate,
                                    album.bitDepth,
                                    album.formatBadge,
                                  )}
                                  {editionTag ? ` · ${editionTag}` : ''}
                                </span>
                                <span className="inline-flex items-center gap-1.5 shrink-0">
                                  {album.officialDr != null && album.officialDr > 0 && (
                                    <span
                                      title={`实测动态范围 DR${album.officialDr}`}
                                      className={`font-medium ${resolveAlbumDrClass(album.officialDr)}`}
                                    >
                                      DR{album.officialDr}
                                    </span>
                                  )}
                                  <span className="text-[#636978]">{album.trackCount}首</span>
                                </span>
                              </div>
                            </div>
                          </div>
                        );
                      };

                      if (isVirtualizedAlbumGrid) {
                        return (
                          <div ref={albumGridWrapperRef} className="relative">
                            <VirtualGrid
                              items={filteredAlbums}
                              minItemWidth={185}
                              gap={16}
                              minColumns={2}
                              maxColumns={6}
                              metaHeight={98}
                              overscanRows={3}
                              getKey={(album) => album.id}
                              renderItem={renderLocalAlbumCard}
                              resetScrollKey={`${tab}-${formatFilter}-${highResOnly ? 'hr' : 'all'}-${unplayedOnly ? 'unp' : 'all'}-${sortBy}-${deferredQuery}`}
                              scrollPositionRef={gridScrollRef}
                              restoreScrollToken={restoreScrollToken}
                              hasFloatingBar={albumSelection.selectedCount > 0 || abCompareActive}
                              className={`h-[calc(100vh-280px)] min-h-[440px] overflow-y-auto ${
                                showAlphaRail ? 'pr-6' : 'pr-1'
                              }`}
                            />
                          </div>
                        );
                      }

                      return (
                        <div
                          ref={albumGridWrapperRef}
                          className={`grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5 2xl:grid-cols-6 gap-4 ${
                            showAlphaRail ? 'pr-5' : ''
                          }`}
                        >
                          {filteredAlbums.map(renderLocalAlbumCard)}
                        </div>
                      );
                    })()
                  ) : (
                    /* Compact List View (Virtualized) */
                    <div
                      ref={albumListWrapperRef}
                      data-compact-album-list="true"
                      className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden"
                    >
                      <VirtualList
                        items={filteredAlbums}
                        itemHeight={64}
                        overscan={8}
                        getKey={(album) => album.id}
                        resetScrollKey={`${tab}-${formatFilter}-${highResOnly ? 'hr' : 'all'}-${unplayedOnly ? 'unp' : 'all'}-${sortBy}-${viewMode}-${deferredQuery}`}
                        scrollPositionRef={listScrollRef}
                        restoreScrollToken={restoreScrollToken}
                        hasFloatingBar={albumSelection.selectedCount > 0 || abCompareActive}
                        className={`h-[calc(100vh-280px)] min-h-[440px] overflow-y-auto ${
                          showAlphaRail ? 'pr-6' : ''
                        }`}
                        renderItem={(album, index) => {
                          const coverSrc = resolveCoverSrc(
                            album.coverThumbPath || album.coverPath,
                            album.coverUpdatedAt,
                          );
                          const isBatchSelected = albumSelection.isSelected(album.id);
                          const isSelected = selectedAlbumId === album.id;
                          const onDap = isAlbumPresentOnDapIndexed(album, dapPresenceIndex);
                          const isSyncingAlbum = Boolean(dapSyncingKeys[`album:${album.id}`]);
                          const editionTag = extractAlbumEditionTag(
                            album.title,
                            album.folderPath,
                            album.formatBadge,
                          );
                          const alphaBucket = getInitialBucket(getAlbumAlphaKey(album));
                          return (
                            <div
                              key={album.id}
                              data-compact-album-row="true"
                              data-album-id={album.id}
                              data-alpha-bucket={alphaBucket}
                              style={{ height: 64 }}
                              onClick={(e) => handleAlbumCardOrRowClick(e, album, index)}
                              onContextMenu={(e) => openAlbumContextMenu(e, album)}
                              className={`group px-4 h-[64px] border-b border-white/[0.05] flex items-center gap-3.5 cursor-pointer transition-colors ${
                                isBatchSelected
                                  ? 'bg-[#D4A853]/[0.09]'
                                  : isSelected
                                    ? 'bg-[#1C2029]'
                                    : 'hover:bg-[#161920]'
                              }`}
                            >
                              {isAlbumBatchActive && (
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    if (!albumBatchMode) {
                                      setAlbumBatchMode(true);
                                    }
                                    albumSelection.toggleItem(album.id, index, e.shiftKey);
                                  }}
                                  aria-label={isBatchSelected ? '取消勾选专辑' : '勾选专辑'}
                                  className={`w-5 h-5 rounded border flex items-center justify-center shrink-0 transition-colors ${
                                    isBatchSelected
                                      ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                                      : 'bg-[#0C0D10] border-white/25 text-transparent hover:border-[#D4A853]/70'
                                  }`}
                                >
                                  <Check className="w-3 h-3 stroke-[3]" />
                                </button>
                              )}

                              <div className="w-11 h-11 rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0 flex items-center justify-center">
                                {coverSrc && !failedCoverUrls.has(coverSrc) ? (
                                  <img
                                    src={coverSrc}
                                    alt={album.title}
                                    loading="lazy"
                                    decoding="async"
                                    onError={() => markCoverFailed(coverSrc)}
                                    className="w-full h-full object-cover"
                                  />
                                ) : (
                                  <VinylCoverPlaceholder className="w-full h-full" iconSize="sm" />
                                )}
                              </div>

                              <div className="min-w-0 flex-1">
                                <div className="flex items-center gap-2 min-w-0">
                                  <p
                                    title={album.title}
                                    className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] truncate transition-colors"
                                  >
                                    {album.title}
                                  </p>
                                  {onDap && (
                                    <span
                                      title={`已同步至${dapLabel}`}
                                      className="px-1.5 py-[1px] rounded text-[11px] font-mono bg-emerald-500/12 text-emerald-300 shrink-0"
                                    >
                                      已同步
                                    </span>
                                  )}
                                </div>
                                <p
                                  title={album.artist || '未知艺人'}
                                  className="text-[12px] text-[#9BA1AE] truncate"
                                >
                                  {album.artist || '未知艺人'}
                                </p>
                              </div>

                              <span className="hidden md:inline-flex items-center gap-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                                <span>
                                  {formatAudioSpec(album.sampleRate, album.bitDepth, album.formatBadge)}
                                  {editionTag ? ` · ${editionTag}` : ''}
                                </span>
                                {album.officialDr != null && album.officialDr > 0 && (
                                  <span
                                    title={`实测动态范围 DR${album.officialDr}`}
                                    className={`font-medium ${resolveAlbumDrClass(album.officialDr)}`}
                                  >
                                    DR{album.officialDr}
                                  </span>
                                )}
                              </span>

                              <span className="hidden sm:inline-block w-14 text-right text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                                {album.trackCount} 首
                              </span>

                              <span className="hidden lg:inline-block w-14 text-right text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                                {formatDuration(album.totalDurationSecs)}
                              </span>

                              <div
                                className="flex items-center gap-1 shrink-0"
                                onClick={(e) => e.stopPropagation()}
                              >
                                <button
                                  type="button"
                                  onClick={() => void playAlbum(album.id)}
                                  title="播放专辑"
                                  className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#111215] hover:bg-[#D4A853] transition-colors"
                                >
                                  <Play className="w-3.5 h-3.5 fill-current" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() => setCoverTarget({ kind: 'local', album })}
                                  title="更换封面"
                                  className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#D4A853] hover:bg-white/[0.06] transition-colors"
                                >
                                  <ImageIcon className="w-3.5 h-3.5" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() => openEditAlbumMetaModal(album)}
                                  title="编辑信息"
                                  className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                                >
                                  <Edit3 className="w-3.5 h-3.5" />
                                </button>
                                <button
                                  type="button"
                                  onClick={() => void syncAlbumToDap(album.id)}
                                  disabled={isSyncingAlbum}
                                  title={`同步到${dapLabel}`}
                                  className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-emerald-300 hover:bg-emerald-500/10 transition-colors disabled:opacity-50"
                                >
                                  {isSyncingAlbum ? (
                                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                                  ) : (
                                    <Smartphone className="w-3.5 h-3.5" />
                                  )}
                                </button>
                                <button
                                  type="button"
                                  onClick={() => openDeleteAlbumModal(album)}
                                  title="永久删除"
                                  className="p-1.5 rounded-lg text-[#636978] hover:text-rose-400 hover:bg-rose-500/10 transition-colors"
                                >
                                  <Trash2 className="w-3.5 h-3.5" />
                                </button>
                              </div>
                            </div>
                          );
                        }}
                      />
                    </div>
                  )}
                </div>
              ) : null}
            </div>
          </>
        )}
        </div>
      </div>

      {/* Floating A-Z / Pinyin Album & Artist Index Rail */}
      {showAlphaRail && (
        <AlphaIndexRail
          activeBuckets={currentAlphaBuckets}
          currentBucket={
            activeAlphaBucket && currentAlphaBuckets.has(activeAlphaBucket)
              ? activeAlphaBucket
              : null
          }
          onSelectBucket={handleJumpToAlphaBucket}
          className="fixed right-2.5 top-1/2 -translate-y-1/2 z-20"
        />
      )}

      {/* Cover Manager Modal */}
      {coverTarget && (
        <Suspense fallback={null}>
          <CoverManagerModal target={coverTarget} onClose={() => setCoverTarget(null)} />
        </Suspense>
      )}

      {/* v4.0 Batch Metadata & Folder Template Modal */}
      {batchMetaModalOpen && (
        <Suspense fallback={null}>
          <BatchMetaModal
            open={batchMetaModalOpen}
            albums={batchMetaTargetAlbums}
            onClose={() => setBatchMetaModalOpen(false)}
            onCompleted={() => {
              albumSelection.clearSelection();
              setAlbumBatchMode(false);
              if (tab === 'tracks') {
                void refreshAllLocalTracks();
              }
            }}
          />
        </Suspense>
      )}

      {/* Batch Audio Inspection Modal */}
      {batchPurityModalOpen && (
        <Suspense fallback={null}>
          <BatchPurityModal
            open={batchPurityModalOpen}
            albumIds={purityScopeAlbumIds}
            titleHint={
              purityScopeAlbumIds && purityScopeAlbumIds.length > 0
                ? `已选 ${purityScopeAlbumIds.length} 张专辑`
                : undefined
            }
            onClose={() => {
              setBatchPurityModalOpen(false);
              setPurityScopeAlbumIds(null);
            }}
            onLocateAlbum={(albumId) => {
              setBatchPurityModalOpen(false);
              setPurityScopeAlbumIds(null);
              setFocusLibraryAlbumId(albumId);
            }}
          />
        </Suspense>
      )}

      {/* Library Deduplication Modal */}
      {duplicateEditionsModalOpen && (
        <Suspense fallback={null}>
          <DuplicateEditionsModal
            open={duplicateEditionsModalOpen}
            onClose={() => {
              void tauriApi.libraryCancelDedupScan().catch(() => {});
              setDuplicateEditionsModalOpen(false);
            }}
            onLocateAlbum={(albumId) => {
              void tauriApi.libraryCancelDedupScan().catch(() => {});
              setDuplicateEditionsModalOpen(false);
              setFocusLibraryAlbumId(albumId);
            }}
          />
        </Suspense>
      )}

      {/* Batch Album Cover Match Modal */}
      {coverRematchModalOpen && (
        <Suspense fallback={null}>
          <BatchCoverRematchModal
            open={coverRematchModalOpen}
            onClose={() => setCoverRematchModalOpen(false)}
            selectedAlbums={selectedAlbumsList}
            totalAlbumCount={localAlbums.length}
            missingCoverCount={missingCoverCount}
          />
        </Suspense>
      )}

      {/* Dynamic Smart Collection Modal */}
      {smartModalOpen && (
        <Suspense fallback={null}>
          <SmartPlaylistModal
            open={smartModalOpen}
            editingPlaylist={editingSmartPlaylist}
            onClose={() => {
              setSmartModalOpen(false);
              setEditingSmartPlaylist(null);
            }}
            onSaved={(saved) => {
              setSelectedSmartId(saved.id);
              setSelectedPlaylistId(null);
              setSmartEvalTick((t) => t + 1);
            }}
          />
        </Suspense>
      )}

      {/* Quick Batch Add-To-Playlist Modal */}
      {playlistPickerTrackIds && (
        <div
          ref={playlistPickerModalRef}
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          aria-labelledby="library-batch-playlist-picker-title"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !pickerSubmitting) {
              setPlaylistPickerTrackIds(null);
            }
          }}
        >
          <div className="w-full max-w-[420px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden">
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3">
              <div>
                <h3
                  id="library-batch-playlist-picker-title"
                  className="text-[15px] font-semibold text-[#ECEEF2]"
                >
                  加入歌单
                </h3>
                <p className="text-[12px] font-mono tabular-nums text-[#9BA1AE] mt-0.5">
                  已选 <span className="text-[#D4A853]">{playlistPickerTrackIds.length}</span> 首曲目
                </p>
              </div>
              <button
                type="button"
                disabled={pickerSubmitting}
                onClick={() => setPlaylistPickerTrackIds(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07]"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-4 space-y-3.5">
              <form onSubmit={handleCreateAndBatchAddPlaylist} className="flex gap-2">
                <input
                  type="text"
                  autoFocus
                  value={pickerNewPlaylistName}
                  onChange={(e) => setPickerNewPlaylistName(e.target.value)}
                  disabled={pickerSubmitting}
                  placeholder="新建歌单并直接加入..."
                  className="flex-1 min-w-0 px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                />
                <button
                  type="submit"
                  disabled={pickerSubmitting || !pickerNewPlaylistName.trim()}
                  className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1 shrink-0 disabled:opacity-45"
                >
                  {pickerSubmitting ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <Plus className="w-3.5 h-3.5" />
                  )}
                  <span>新建并加入</span>
                </button>
              </form>

              <div className="space-y-1 max-h-[260px] overflow-y-auto pr-0.5">
                {playlists.length === 0 ? (
                  <p className="py-6 text-center text-[12px] text-[#636978]">
                    暂无现有歌单，请在上方输入名称直接创建
                  </p>
                ) : (
                  playlists.map((pl) => (
                    <button
                      key={pl.id}
                      type="button"
                      disabled={pickerSubmitting}
                      onClick={() => void handlePickExistingPlaylistForBatch(pl.id)}
                      className="w-full px-3 py-2 rounded-lg bg-[#161920]/70 hover:bg-[#161920] border border-white/[0.06] hover:border-[#D4A853]/40 flex items-center justify-between gap-3 text-left transition-colors disabled:opacity-50"
                    >
                      <div className="flex items-center gap-2.5 min-w-0">
                        <ListMusic className="w-4 h-4 text-[#D4A853] shrink-0" />
                        <span
                          title={pl.name}
                          className="text-[13px] font-medium text-[#ECEEF2] truncate"
                        >
                          {pl.name}
                        </span>
                      </div>
                      <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                        {pl.trackCount} 首
                      </span>
                    </button>
                  ))
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Right-Click Context Menu */}
      {contextMenu && (
        <ContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          items={contextMenu.items}
          onClose={() => setContextMenu(null)}
        />
      )}

      {/* Single Local Album Metadata & Folder Rename Modal */}
      {editingAlbum && (
        <div
          ref={editMetaModalRef}
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          aria-labelledby="library-edit-meta-title"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !savingMeta) {
              setEditingAlbum(null);
            }
          }}
        >
          <form
            onSubmit={handleSubmitEditAlbumMeta}
            className="w-full max-w-[500px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="min-w-0">
                <h3
                  id="library-edit-meta-title"
                  className="text-[15px] font-semibold text-[#ECEEF2]"
                >
                  编辑专辑信息
                </h3>
                <p
                  title={editingAlbum.folderPath}
                  className="text-[11px] font-mono text-[#636978] truncate max-w-[380px] mt-0.5"
                >
                  {editingAlbum.folderPath}
                </p>
              </div>
              <button
                type="button"
                disabled={savingMeta}
                onClick={() => setEditingAlbum(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07]"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-4 overflow-y-auto flex-1 min-h-0">
              <div className="space-y-1.5">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">专辑标题</label>
                <input
                  type="text"
                  value={metaForm.title}
                  onChange={(e) => setMetaForm((f) => ({ ...f, title: e.target.value }))}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                />
              </div>

              <div className="space-y-1.5">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">艺人</label>
                <input
                  type="text"
                  value={metaForm.artist}
                  onChange={(e) => setMetaForm((f) => ({ ...f, artist: e.target.value }))}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                />
              </div>

              <div className="rounded-lg bg-[#161920] p-3.5 space-y-3">
                <label className="flex items-start gap-2.5 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={metaForm.renameFolder}
                    onChange={(e) =>
                      setMetaForm((f) => ({ ...f, renameFolder: e.target.checked }))
                    }
                    className="mt-0.5 w-4 h-4 accent-[#D4A853] shrink-0"
                  />
                  <div className="space-y-0.5">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      同时重命名本地专辑文件夹
                    </span>
                    <span className="block text-[11px] text-[#636978]">
                      将同步更新曲库索引与播放路径
                    </span>
                  </div>
                </label>

                {metaForm.renameFolder && (
                  <div className="space-y-1.5 pt-1">
                    <div className="flex items-center justify-between gap-2">
                      <label className="text-[12px] text-[#9BA1AE]">新文件夹名称</label>
                      <button
                        type="button"
                        onClick={() => {
                          const suggested = sanitizeWindowsName(
                            [metaForm.artist.trim(), metaForm.title.trim()]
                              .filter(Boolean)
                              .join(' - '),
                          );
                          if (suggested) {
                            setMetaForm((f) => ({ ...f, newFolderName: suggested }));
                          }
                        }}
                        className="text-[11px] text-[#D4A853] hover:underline"
                      >
                        按「艺人 - 专辑」填充
                      </button>
                    </div>
                    <input
                      type="text"
                      value={metaForm.newFolderName}
                      onChange={(e) =>
                        setMetaForm((f) => ({ ...f, newFolderName: e.target.value }))
                      }
                      className="w-full px-3 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono text-[#ECEEF2]"
                    />
                  </div>
                )}
              </div>

              <label className="flex items-start gap-2.5 p-3.5 rounded-lg bg-[#161920] cursor-pointer select-none">
                <input
                  type="checkbox"
                  checked={metaForm.updateEmbeddedTags}
                  onChange={(e) =>
                    setMetaForm((f) => ({ ...f, updateEmbeddedTags: e.target.checked }))
                  }
                  className="mt-0.5 w-4 h-4 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5">
                  <span className="block text-[13px] font-medium text-[#ECEEF2]">
                    同时更新音频文件内嵌标签
                  </span>
                  <span className="block text-[11px] tabular-nums text-[#636978]">
                    批量回写专辑内 {editingAlbum.trackCount} 首曲目的专辑名与艺人标签
                  </span>
                </div>
              </label>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2 shrink-0">
              <button
                type="button"
                disabled={savingMeta}
                onClick={() => setEditingAlbum(null)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={savingMeta}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {savingMeta ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Check className="w-3.5 h-3.5" />
                )}
                <span>{savingMeta ? '保存中...' : '保存修改'}</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* Unified Single & Batch Permanent Delete Confirmation Modal */}
      {deleteTarget && (
        <div
          ref={deleteModalRef}
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          aria-labelledby="library-delete-modal-title"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !deleting) {
              setDeleteTarget(null);
            }
          }}
        >
          <div className="relative w-full max-w-[490px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden">
            {/* Header */}
            <div className="px-5 py-4 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3">
              <div className="flex items-center gap-3 min-w-0">
                <div
                  className={`w-9 h-9 rounded-lg border flex items-center justify-center shrink-0 ${
                    alsoDeleteFiles
                      ? 'bg-rose-500/12 border-rose-500/30 text-rose-400'
                      : 'bg-amber-500/12 border-amber-500/30 text-amber-300'
                  }`}
                >
                  <AlertTriangle className="w-4 h-4" />
                </div>
                <div className="min-w-0">
                  <h3
                    id="library-delete-modal-title"
                    className="text-[15px] font-semibold text-[#ECEEF2] tabular-nums"
                  >
                    {deleteTarget.kind === 'album'
                      ? '删除专辑'
                      : deleteTarget.kind === 'track'
                        ? '删除单曲'
                        : deleteTarget.kind === 'batch-albums'
                          ? `批量删除 ${deleteTarget.albums.length} 张专辑`
                          : `批量删除 ${deleteTarget.tracks.length} 首曲目`}
                  </h3>
                  <p className="text-[12px] text-[#9BA1AE]">
                    {alsoDeleteFiles
                      ? '将从曲库移除并永久清理本地音频文件'
                      : '仅从曲库索引移除，保留磁盘原始文件'}
                  </p>
                </div>
              </div>
              <button
                type="button"
                disabled={deleting}
                onClick={() => setDeleteTarget(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40"
                aria-label="关闭确认弹窗"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            {/* Body */}
            <div className="p-5 space-y-4 overflow-y-auto">
              {deleteTarget.kind === 'album' || deleteTarget.kind === 'track' ? (
                <div className="rounded-lg bg-[#161920] p-3.5 space-y-2.5">
                  <div className="space-y-1">
                    <p className="text-[15px] font-semibold text-[#ECEEF2] leading-snug break-words">
                      {deleteTarget.kind === 'album'
                        ? deleteTarget.album.title
                        : deleteTarget.track.title}
                    </p>
                    <div className="flex items-center flex-wrap gap-x-2 gap-y-1 text-[12px] text-[#9BA1AE]">
                      <span>
                        {deleteTarget.kind === 'album'
                          ? deleteTarget.album.artist || '未知艺人'
                          : deleteTarget.track.artist || '未知艺人'}
                      </span>
                      {deleteTarget.kind === 'album' ? (
                        <>
                          <span className="text-white/20">·</span>
                          <span className="font-mono text-[12px] tabular-nums text-[#9BA1AE]">
                            {deleteTarget.album.trackCount} 首曲目
                          </span>
                          <span className="text-white/20">·</span>
                          <span className="font-mono text-[12px] tabular-nums text-[#636978]">
                            {formatDuration(deleteTarget.album.totalDurationSecs)}
                          </span>
                        </>
                      ) : (
                        <>
                          {deleteTarget.albumTitle && (
                            <>
                              <span className="text-white/20">·</span>
                              <span className="truncate max-w-[240px]">
                                {deleteTarget.albumTitle}
                              </span>
                            </>
                          )}
                          <span className="text-white/20">·</span>
                          <span className="font-mono text-[11px] tabular-nums text-[#9BA1AE]">
                            {formatAudioSpec(
                              deleteTarget.track.sampleRate,
                              deleteTarget.track.bitDepth,
                              deleteTarget.track.format,
                            )}
                          </span>
                        </>
                      )}
                    </div>
                  </div>

                  <div className="rounded-md bg-[#0C0D10] px-3 py-2 space-y-0.5">
                    <span className="block text-[11px] text-[#636978]">
                      {deleteTarget.kind === 'album' ? '本地目录路径' : '本地文件路径'}
                    </span>
                    <p className="text-[12px] font-mono text-[#9BA1AE] break-all leading-relaxed select-all">
                      {deleteTarget.kind === 'album'
                        ? deleteTarget.album.folderPath
                        : deleteTarget.track.filePath}
                    </p>
                  </div>
                </div>
              ) : (
                <div className="rounded-lg bg-[#161920] p-3.5 space-y-3">
                  <div className="flex items-center justify-between gap-2 text-[12px] font-mono tabular-nums">
                    <span className="text-[#ECEEF2] font-sans font-medium">
                      {deleteTarget.kind === 'batch-albums'
                        ? `已选 ${deleteSummaryStats.albumCount} 张本地专辑`
                        : `已选 ${deleteSummaryStats.trackCount} 首本地曲目`}
                    </span>
                    <span className="text-[#9BA1AE]">
                      共 {deleteSummaryStats.trackCount} 首曲目 ·{' '}
                      {formatDuration(deleteSummaryStats.durationSecs)}
                    </span>
                  </div>

                  <div className="rounded-md bg-[#0C0D10] px-3 py-2 space-y-1 max-h-[144px] overflow-y-auto">
                    {(deleteTarget.kind === 'batch-albums'
                      ? deleteTarget.albums.slice(0, 6).map((a) => ({
                          id: a.id,
                          title: a.title,
                          sub: `${a.artist || '未知艺人'} · ${a.trackCount} 首`,
                        }))
                      : deleteTarget.tracks.slice(0, 6).map((t) => ({
                          id: t.id,
                          title: t.title,
                          sub: t.artist || '未知艺人',
                        }))
                    ).map((entry) => (
                      <div
                        key={entry.id}
                        className="flex items-center justify-between gap-2 text-[12px]"
                      >
                        <span className="text-[#ECEEF2] truncate">{entry.title}</span>
                        <span className="text-[#636978] font-mono tabular-nums shrink-0 truncate max-w-[160px]">
                          {entry.sub}
                        </span>
                      </div>
                    ))}
                    {(deleteTarget.kind === 'batch-albums'
                      ? deleteTarget.albums.length
                      : deleteTarget.tracks.length) > 6 && (
                      <p className="text-[11px] font-mono tabular-nums text-[#636978] pt-0.5">
                        … 等共{' '}
                        {deleteTarget.kind === 'batch-albums'
                          ? `${deleteTarget.albums.length} 张专辑`
                          : `${deleteTarget.tracks.length} 首曲目`}
                      </p>
                    )}
                  </div>
                </div>
              )}

              <label
                className={`flex items-start gap-3 p-3.5 rounded-lg border cursor-pointer transition-colors select-none ${
                  alsoDeleteFiles
                    ? 'bg-rose-500/[0.08] border-rose-500/35'
                    : 'bg-[#161920] border-white/[0.08]'
                } ${deleting ? 'opacity-60 pointer-events-none' : ''}`}
              >
                <input
                  type="checkbox"
                  checked={alsoDeleteFiles}
                  disabled={deleting}
                  onChange={(e) => setAlsoDeleteFiles(e.target.checked)}
                  className="sr-only"
                />
                <span
                  className={`mt-0.5 w-[18px] h-[18px] rounded border flex items-center justify-center shrink-0 transition-colors ${
                    alsoDeleteFiles
                      ? 'bg-rose-500 border-rose-400 text-white'
                      : 'bg-[#0C0D10] border-white/20 text-transparent'
                  }`}
                >
                  <Check className="w-3 h-3 stroke-[3]" />
                </span>
                <div className="space-y-1 min-w-0">
                  <span
                    className={`block text-[13px] font-medium leading-snug ${
                      alsoDeleteFiles ? 'text-rose-200' : 'text-[#ECEEF2]'
                    }`}
                  >
                    {deleteTarget.kind === 'album' || deleteTarget.kind === 'batch-albums'
                      ? '同时删除本地音频文件与专辑文件夹（不可恢复）'
                      : '同时删除本地音频文件（不可恢复）'}
                  </span>
                  <span className="block text-[11px] text-[#9BA1AE] leading-relaxed">
                    {alsoDeleteFiles
                      ? '勾选后将直接从磁盘移除文件，不进入回收站。'
                      : '未勾选：仅从曲库列表与歌单中移除记录，保留原始文件。'}
                  </span>
                </div>
              </label>

              {deleteSummaryStats.hasCueOrIso && (
                <div className="rounded-lg bg-sky-500/[0.08] px-3.5 py-2.5 text-[12px] text-sky-200/90 leading-relaxed">
                  若所选单曲属于 .cue 或 SACD ISO 整轨镜像且同专辑仍有其他分轨，底层整轨文件会自动保留。
                </div>
              )}
            </div>

            {/* Footer */}
            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={deleting}
                onClick={() => setDeleteTarget(null)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium transition-colors disabled:opacity-40"
              >
                取消
              </button>
              <button
                type="button"
                disabled={deleting}
                onClick={() => void handleConfirmDelete()}
                className={`px-4 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-60 ${
                  alsoDeleteFiles
                    ? 'bg-rose-600 hover:bg-rose-500 text-white'
                    : 'bg-[#D4A853] hover:bg-[#DFB968] text-[#111215]'
                }`}
              >
                {deleting ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Trash2 className="w-3.5 h-3.5" />
                )}
                <span>
                  {deleting
                    ? '正在删除...'
                    : alsoDeleteFiles
                      ? '确认永久删除'
                      : '仅从曲库移除'}
                </span>
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
