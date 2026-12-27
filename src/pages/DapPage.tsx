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
  AlertTriangle,
  ArrowDown,
  ArrowDownLeft,
  ArrowDownToLine,
  ArrowLeft,
  ArrowLeftRight,
  ArrowUp,
  ArrowUpDown,
  ArrowUpRight,
  Check,
  CheckCircle2,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Copy,
  Crosshair,
  Disc3,
  Edit3,
  FileAudio,
  FileText,
  Folder,
  FolderOpen,
  FolderPlus,
  GitCompare,
  HardDrive,
  Heart,
  Image as ImageIcon,
  ListMusic,
  ListPlus,
  ListStart,
  Loader2,
  MemoryStick,
  MoreHorizontal,
  Music2,
  Play,
  Plus,
  Radio,
  RefreshCw,
  Search,
  Smartphone,
  Square,
  Trash2,
  Unlink,
  Upload,
  Usb,
  Volume2,
  Wifi,
  WifiOff,
  Wrench,
  X,
} from 'lucide-react';
import type {
  DapAlbum,
  DapDeviceInfo,
  DapFolderEntry,
  DapStorageInfo,
  DapStorageKind,
  DapSyncRequest,
  DapTrack,
  DapTransport,
  LanDiscoveredDap,
  LocalTrack,
  PcLanServerStatus,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  formatRelativeTime,
  formatSpeed,
  parseIpcError,
  pickAudioFiles,
  pickFolder,
  resolveCoverSrc,
  tauriApi,
} from '../api/tauri';
import { VinylCoverPlaceholder } from '../components/AlbumCard';
import { AlphaIndexRail } from '../components/AlphaIndexRail';
import { BatchActionBar, type BatchActionItem } from '../components/BatchActionBar';
import { ContextMenu, type ContextMenuItem } from '../components/ContextMenu';
import type { CoverManagerTarget } from '../components/CoverManagerModal';
import { DapMaintenancePopover } from '../components/dap/DapMaintenancePopover';
import { VirtualGrid, VirtualTable } from '../components/VirtualList';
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
const DapBatchCoverRematchModal = React.lazy(() =>
  import('../components/dap/DapBatchCoverRematchModal').then((m) => ({
    default: m.DapBatchCoverRematchModal,
  })),
);
const DapDedupModal = React.lazy(() =>
  import('../components/dap/DapDedupModal').then((m) => ({ default: m.DapDedupModal })),
);
const DapDiffSyncModal = React.lazy(() =>
  import('../components/dap/DapDiffSyncModal').then((m) => ({ default: m.DapDiffSyncModal })),
);
const WirelessRemoteDrawer = React.lazy(() =>
  import('../components/dap/WirelessRemoteDrawer').then((m) => ({
    default: m.WirelessRemoteDrawer,
  })),
);

type DapSubTab = 'albums' | 'tracks' | 'folders';
type FormatFilter = 'ALL' | 'FLAC' | 'WAV' | 'DSD';
type DapSortKey =
  | 'default'
  | 'title'
  | 'artist'
  | 'quality'
  | 'bitrate'
  | 'size'
  | 'duration';
type SortDir = 'asc' | 'desc';

function computeAudioQualityScore(
  sampleRate?: number | null,
  bitDepth?: number | null,
  format?: string | null,
): number {
  const upper = (format || '').toUpperCase();
  const sr = sampleRate || 0;
  const bd = bitDepth || 0;
  if (upper.includes('DSD') || upper.includes('DSF') || upper.includes('DFF') || sr >= 2_800_000) {
    return 100_000_000 + sr;
  }
  return bd * 1_000_000 + sr;
}

interface BreadcrumbItem {
  objectId: string | null;
  name: string;
  relativePath: string;
}

interface DeleteConfirmState {
  title: string;
  trackCount?: number;
  objectIds: string[];
  freedBytes: number;
  paths: string[];
  refreshFolderAfter?: boolean;
}

interface ContextMenuState {
  x: number;
  y: number;
  items: ContextMenuItem[];
}

interface PersistedDapBrowseState {
  deviceId: string | null;
  subTab: DapSubTab;
  formatFilter: FormatFilter;
  storageFilterId: string | null;
  sortKey: DapSortKey;
  sortDir: SortDir;
  query: string;
  selectedAlbumId: string | null;
  lastViewedAlbumId: string | null;
  selectedDiscFilter: number | 'ALL';
  browseStorageId: string | null;
  breadcrumbs: BreadcrumbItem[];
  mainScrollTop: number;
  level2MainScrollTop: number;
}

const persistedDapState: PersistedDapBrowseState = {
  deviceId: null,
  subTab: 'albums',
  formatFilter: 'ALL',
  storageFilterId: null,
  sortKey: 'default',
  sortDir: 'desc',
  query: '',
  selectedAlbumId: null,
  lastViewedAlbumId: null,
  selectedDiscFilter: 'ALL',
  browseStorageId: null,
  breadcrumbs: [{ objectId: null, name: '根目录', relativePath: '' }],
  mainScrollTop: 0,
  level2MainScrollTop: 0,
};

const persistedDapVirtualScroll = {
  albumGrid: { current: 0 },
  allTracks: { current: 0 },
  detailTracks: { current: 0 },
};

function getStorageKindLabel(kind: DapStorageKind): string {
  switch (kind) {
    case 'internal':
      return '机身内置存储';
    case 'sdCard':
      return 'TF 扩展卡';
    case 'customFolder':
      return '本地目录';
  }
}

function getStorageBadgeShort(kind: DapStorageKind): string {
  switch (kind) {
    case 'internal':
      return '机身';
    case 'sdCard':
      return 'TF卡';
    case 'customFolder':
      return '目录';
  }
}

function getTransportShortLabel(transport: DapTransport): string {
  switch (transport) {
    case 'lanWifi':
      return 'Wi-Fi';
    case 'wpdMtp':
      return 'USB · MTP';
    case 'filesystem':
      return 'USB / TF';
  }
}

function extractLanEndpointFromDevice(
  dev: DapDeviceInfo | null,
  discovered: readonly LanDiscoveredDap[],
  fallback: { ip: string; port: number; deviceName: string } | null,
): { ip: string; port: number; deviceName: string } | null {
  if (dev) {
    const matched = discovered.find((d) => d.deviceId === dev.deviceId);
    if (matched) {
      return {
        ip: matched.ip,
        port: matched.httpPort || 28920,
        deviceName: matched.deviceName || dev.name,
      };
    }
    const candidates = [dev.rootPathHint || '', dev.deviceId || ''];
    for (const raw of candidates) {
      const m = raw.match(/(\d{1,3}(?:\.\d{1,3}){3})(?::(\d{2,5}))?/);
      if (m) {
        const parsedPort = m[2] ? Number.parseInt(m[2], 10) : 28920;
        return {
          ip: m[1],
          port: Number.isFinite(parsedPort) && parsedPort > 0 ? parsedPort : 28920,
          deviceName: dev.name,
        };
      }
    }
  }
  return fallback;
}

function matchesFormatFilter(formatStr: string, filter: FormatFilter): boolean {
  if (filter === 'ALL') return true;
  const upper = (formatStr || '').toUpperCase();
  if (filter === 'DSD') {
    return upper.includes('DSD') || upper.includes('DSF') || upper.includes('DFF');
  }
  return upper.includes(filter);
}

function dapTrackToQueueItem(
  track: DapTrack,
  albumCoverPath?: string | null,
  albumCoverThumbPath?: string | null,
): LocalTrack {
  return {
    id: track.id.startsWith('dap::') ? track.id : `dap::${track.id}`,
    albumId: track.albumId
      ? track.albumId.startsWith('dap::')
        ? track.albumId
        : `dap::${track.albumId}`
      : '',
    discNo: track.discNo,
    trackNo: track.trackNo,
    title: track.title || track.fileName,
    artist: track.artist || '',
    filePath: `dap-pending://${track.deviceId}/${track.objectId}`,
    cuePath: null,
    startSecs: 0,
    endSecs: null,
    durationSecs: track.durationSecs,
    format: track.format,
    sampleRate: track.sampleRate,
    bitDepth: track.bitDepth,
    channels: track.channels,
    bitrateKbps: track.bitrateKbps,
    isFavorite: false,
    coverPath: albumCoverPath ?? null,
    coverThumbPath: albumCoverThumbPath ?? null,
  };
}

function resolveDapTrackDiscNo(track: DapTrack): number {
  if (track.discNo && track.discNo > 1) return track.discNo;
  const pathText = track.relativePath || track.fileName || '';
  const match = pathText.match(/(?:^|[\\/])(?:disc|cd)[\s._-]*0*(\d+)[\\/]/i);
  if (match) {
    const parsed = Number.parseInt(match[1], 10);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return track.discNo && track.discNo > 0 ? track.discNo : 1;
}

type Level2DapTrackListItem =
  | { kind: 'disc'; discNo: number; trackCount: number; key: string }
  | { kind: 'track'; track: DapTrack; trackIndex: number };

interface PcLanShareCardProps {
  status: PcLanServerStatus | null;
  busy: boolean;
  defaultExpanded?: boolean;
  onToggle: (enabled: boolean) => void;
  onRegeneratePin: () => void;
  onCopyFailed?: () => void;
}

const PcLanShareCard: React.FC<PcLanShareCardProps> = ({
  status,
  busy,
  defaultExpanded = true,
  onToggle,
  onRegeneratePin,
  onCopyFailed,
}) => {
  const [expanded, setExpanded] = useState(defaultExpanded);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const enabled = Boolean(status?.running || status?.enabled);
  const running = Boolean(status?.running);
  const port = status?.httpPort || 28930;
  const address = status?.localIp ? `${status.localIp}:${port}` : '';

  const handleCopyAddress = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!address) return;
    try {
      await navigator.clipboard.writeText(address);
      setCopied(true);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopied(false);
        copyTimerRef.current = null;
      }, 1800);
    } catch {
      onCopyFailed?.();
    }
  };

  return (
    <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden text-left">
      <div className="px-4 py-3 flex items-center justify-between gap-3">
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="flex items-center gap-2 min-w-0 flex-1 text-left"
        >
          <Wifi
            className={`w-4 h-4 shrink-0 ${
              running ? 'text-[#D4A853]' : 'text-[#636978]'
            }`}
          />
          <span className="text-[13px] font-medium text-[#ECEEF2] shrink-0">
            家庭局域网共享
          </span>
          {running ? (
            <span className="inline-flex items-center gap-1 text-[11px] text-emerald-300/90 shrink-0">
              <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
              <span>运行中</span>
            </span>
          ) : enabled && !status?.error ? (
            <span className="text-[11px] text-[#D4A853] shrink-0">启动中</span>
          ) : (
            <span className="text-[11px] text-[#636978] shrink-0">未开启</span>
          )}
          {!expanded && running && address && (
            <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] truncate hidden sm:inline">
              · {address} · PIN {status?.pin || '----'}
            </span>
          )}
        </button>

        <div className="flex items-center gap-2 shrink-0">
          {busy && <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />}
          <button
            type="button"
            role="switch"
            aria-checked={enabled}
            aria-label="开关家庭局域网共享"
            disabled={busy}
            onClick={(e) => {
              e.stopPropagation();
              if (!enabled) setExpanded(true);
              onToggle(!enabled);
            }}
            className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 ${
              enabled
                ? 'bg-[#D4A853] border-[#D4A853]'
                : 'bg-white/[0.08] border-white/[0.12] hover:border-white/[0.2]'
            }`}
          >
            <span
              className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                enabled
                  ? 'translate-x-[18px] bg-[#111215]'
                  : 'translate-x-[2px] bg-[#9BA1AE]'
              }`}
            />
          </button>
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            aria-label={expanded ? '收起家庭局域网共享' : '展开家庭局域网共享'}
            className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
          >
            {expanded ? (
              <ChevronUp className="w-3.5 h-3.5" />
            ) : (
              <ChevronDown className="w-3.5 h-3.5" />
            )}
          </button>
        </div>
      </div>

      {expanded && (
        <div className="px-4 pb-3.5 pt-2.5 border-t border-white/[0.06] space-y-2.5">
          {status?.error && <p className="text-[12px] text-rose-300">{status.error}</p>}

          {running || (enabled && status) ? (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 min-w-0">
                  <span className="text-[12px] font-mono tabular-nums text-[#ECEEF2] truncate">
                    {address || `等待局域网地址:${port}`}
                  </span>
                  <button
                    type="button"
                    disabled={!address}
                    onClick={(e) => void handleCopyAddress(e)}
                    title="复制局域网服务地址"
                    className="px-2 py-0.5 rounded bg-white/[0.05] hover:bg-white/[0.09] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.08] text-[11px] inline-flex items-center gap-1 transition-colors shrink-0 disabled:opacity-40"
                  >
                    {copied ? (
                      <Check className="w-3 h-3 text-emerald-400" />
                    ) : (
                      <Copy className="w-3 h-3" />
                    )}
                    <span>{copied ? '已复制' : '复制'}</span>
                  </button>
                </div>

                <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                  {status?.albumCount ?? 0} 张专辑 · {status?.trackCount ?? 0} 首曲目
                </span>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                <div className="flex items-center gap-2.5">
                  <span className="text-[12px] text-[#9BA1AE]">配对码</span>
                  <span className="text-[15px] font-mono font-semibold tabular-nums tracking-widest text-[#D4A853]">
                    {status?.pin || '----'}
                  </span>
                </div>

                <button
                  type="button"
                  disabled={busy}
                  onClick={(e) => {
                    e.stopPropagation();
                    onRegeneratePin();
                  }}
                  className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw
                    className={`w-3 h-3 text-[#D4A853] ${busy ? 'animate-spin' : ''}`}
                  />
                  <span>刷新配对码</span>
                </button>
              </div>
            </>
          ) : (
            <p className="text-[12px] text-[#9BA1AE]">
              开启后，局域网内便携播放器可直接浏览并直拉本机曲库
            </p>
          )}
        </div>
      )}
    </div>
  );
};

export const DapPage: React.FC = () => {
  const dapSnapshot = useAppStore((s) => s.dapSnapshot);
  const dapLoading = useAppStore((s) => s.dapLoading);
  const dapScanning = useAppStore((s) => s.dapScanning);
  const dapSyncProgress = useAppStore((s) => s.dapSyncProgress);
  const dapBatchProgress = useAppStore((s) => s.dapBatchProgress);
  const dapEnrichProgress = useAppStore((s) => s.dapEnrichProgress);
  const dapJunkProgress = useAppStore((s) => s.dapJunkProgress);
  const lanDiscoveredDaps = useAppStore((s) => s.lanDiscoveredDaps);
  const lanDiscovering = useAppStore((s) => s.lanDiscovering);
  const pcLanStatus = useAppStore((s) => s.pcLanStatus);
  const pcLanBusy = useAppStore((s) => s.pcLanBusy);
  const dapFavSyncing = useAppStore((s) => s.dapFavSyncing);
  const handoffBusy = useAppStore((s) => s.handoffBusy);
  const journalSyncing = useAppStore((s) => s.journalSyncing);
  const settings = useAppStore((s) => s.settings);
  const currentPlayingTrackId = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.id ?? null),
  );
  const currentPlayingFilePath = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.filePath ?? null),
  );
  const isAudioPlaying = useAppStore((s) => s.playback.isPlaying);
  const abCompareActive = useAppStore((s) => s.abCompare.active);

  const scanDapLibrary = useAppStore((s) => s.scanDapLibrary);
  const fixDapUsbConflict = useAppStore((s) => s.fixDapUsbConflict);
  const selectDapDevice = useAppStore((s) => s.selectDapDevice);
  const discoverLanDaps = useAppStore((s) => s.discoverLanDaps);
  const pairLanDap = useAppStore((s) => s.pairLanDap);
  const disconnectLanDap = useAppStore((s) => s.disconnectLanDap);
  const refreshPcLanStatus = useAppStore((s) => s.refreshPcLanStatus);
  const setPcLanShareEnabled = useAppStore((s) => s.setPcLanShareEnabled);
  const regeneratePcLanPin = useAppStore((s) => s.regeneratePcLanPin);
  const syncDapFavorites = useAppStore((s) => s.syncDapFavorites);
  const syncDapJournal = useAppStore((s) => s.syncDapJournal);
  const pushHandoffToPlayer = useAppStore((s) => s.pushHandoffToPlayer);
  const pullHandoffFromPlayer = useAppStore((s) => s.pullHandoffFromPlayer);
  const loadDapLanAlbumTracks = useAppStore((s) => s.loadDapLanAlbumTracks);
  const bindDapCustomFolder = useAppStore((s) => s.bindDapCustomFolder);
  const unbindDapCustomFolder = useAppStore((s) => s.unbindDapCustomFolder);
  const updateDapTrack = useAppStore((s) => s.updateDapTrack);
  const updateDapAlbum = useAppStore((s) => s.updateDapAlbum);
  const deleteDapItems = useAppStore((s) => s.deleteDapItems);
  const cleanDapJunkFiles = useAppStore((s) => s.cleanDapJunkFiles);
  const cancelDapJunkCleanup = useAppStore((s) => s.cancelDapJunkCleanup);
  const triggerDapEnrich = useAppStore((s) => s.triggerDapEnrich);
  const syncLocalPathsToDap = useAppStore((s) => s.syncLocalPathsToDap);
  const playDapAlbum = useAppStore((s) => s.playDapAlbum);
  const playDapQueue = useAppStore((s) => s.playDapQueue);
  const playDapTrack = useAppStore((s) => s.playDapTrack);
  const playNextInQueue = useAppStore((s) => s.playNextInQueue);
  const appendTracksToQueue = useAppStore((s) => s.appendTracksToQueue);
  const focusDapAlbumId = useAppStore((s) => s.focusDapAlbumId);
  const setFocusDapAlbumId = useAppStore((s) => s.setFocusDapAlbumId);
  const pendingDapToolModal = useAppStore((s) => s.pendingDapToolModal);
  const setPendingDapToolModal = useAppStore((s) => s.setPendingDapToolModal);
  const importDapItemsToLocal = useAppStore((s) => s.importDapItemsToLocal);
  const batchImportDapItemsToLocal = useAppStore((s) => s.batchImportDapItemsToLocal);
  const batchUpdateDapAlbumsArtist = useAppStore((s) => s.batchUpdateDapAlbumsArtist);
  const cancelDapBatch = useAppStore((s) => s.cancelDapBatch);
  const updateSettings = useAppStore((s) => s.updateSettings);
  const pushToast = useAppStore((s) => s.pushToast);

  const device = dapSnapshot.device;
  const deviceLabel = device?.name || '播放器';
  const isConnected = Boolean(device && device.connected);
  const isLanWifi = device?.transport === 'lanWifi';
  const customRoots = settings.dapCustomRoots ?? [];

  // UI state (persisted across workspace switches for the same connected DAP)
  const samePersistedDevice = persistedDapState.deviceId === (device?.deviceId ?? null);
  const [subTab, setSubTab] = useState<DapSubTab>(() =>
    samePersistedDevice ? persistedDapState.subTab : 'albums',
  );
  const [formatFilter, setFormatFilter] = useState<FormatFilter>(() =>
    samePersistedDevice ? persistedDapState.formatFilter : 'ALL',
  );
  const [storageFilterId, setStorageFilterId] = useState<string | null>(() =>
    samePersistedDevice ? persistedDapState.storageFilterId : null,
  );
  const [sortKey, setSortKey] = useState<DapSortKey>(() =>
    samePersistedDevice ? persistedDapState.sortKey : 'default',
  );
  const [sortDir, setSortDir] = useState<SortDir>(() =>
    samePersistedDevice ? persistedDapState.sortDir : 'desc',
  );
  const [query, setQuery] = useState(() => (samePersistedDevice ? persistedDapState.query : ''));
  const deferredQuery = useDeferredValue(query);
  const [selectedAlbumId, setSelectedAlbumId] = useState<string | null>(() =>
    samePersistedDevice ? persistedDapState.selectedAlbumId : null,
  );
  const [lastViewedAlbumId, setLastViewedAlbumId] = useState<string | null>(() =>
    samePersistedDevice ? persistedDapState.lastViewedAlbumId : null,
  );
  const [selectedDiscFilter, setSelectedDiscFilter] = useState<number | 'ALL'>(() =>
    samePersistedDevice ? persistedDapState.selectedDiscFilter : 'ALL',
  );
  const [restoreScrollToken, setRestoreScrollToken] = useState(0);
  const [activeAlphaBucket, setActiveAlphaBucket] = useState<AlphaBucket | null>(null);
  const pageRootRef = useRef<HTMLDivElement | null>(null);
  const albumGridWrapperRef = useRef<HTMLDivElement | null>(null);
  const lastAlphaJumpAtRef = useRef<number>(0);
  const albumGridScrollRef = persistedDapVirtualScroll.albumGrid;
  const mainScrollRef = useRef<number>(
    samePersistedDevice ? persistedDapState.mainScrollTop : 0,
  );
  const level2MainScrollRef = useRef<number>(
    samePersistedDevice ? persistedDapState.level2MainScrollTop : 0,
  );
  const selectedAlbumIdRef = useRef<string | null>(selectedAlbumId);
  selectedAlbumIdRef.current = selectedAlbumId;
  const isRestoringMainScrollRef = useRef<boolean>(true);
  const prevDeviceIdRef = useRef<string | null>(
    samePersistedDevice ? persistedDapState.deviceId : (device?.deviceId ?? null),
  );
  const prevBrowseFilterKeyRef = useRef<string>(
    `${subTab}|${formatFilter}|${storageFilterId ?? ''}|${sortKey}|${sortDir}|${query}`,
  );
  const [albumBatchMode, setAlbumBatchMode] = useState(false);
  const [cancellingBatch, setCancellingBatch] = useState(false);
  const [batchArtistModalOpen, setBatchArtistModalOpen] = useState(false);
  const [batchArtistInput, setBatchArtistInput] = useState('');
  const [batchArtistUpdateEmbedded, setBatchArtistUpdateEmbedded] = useState(true);
  const [savingBatchArtist, setSavingBatchArtist] = useState(false);
  const [importMenuOpen, setImportMenuOpen] = useState(false);
  const [handoffMenuOpen, setHandoffMenuOpen] = useState(false);
  const [remoteDrawerOpen, setRemoteDrawerOpen] = useState(false);
  const [maintenanceOpen, setMaintenanceOpen] = useState(false);
  const [diffSyncOpen, setDiffSyncOpen] = useState(false);
  const [dapDedupOpen, setDapDedupOpen] = useState(false);
  const [dapCoverRematchOpen, setDapCoverRematchOpen] = useState(false);
  const [rematchingDapAlbumIds, setRematchingDapAlbumIds] = useState<Record<string, boolean>>({});
  const [targetRootInput, setTargetRootInput] = useState(
    settings.dapTargetRootDir || 'Music',
  );
  const [savingTargetRoot, setSavingTargetRoot] = useState(false);
  const [startingKey, setStartingKey] = useState<string | null>(null);
  const [exportingBusy, setExportingBusy] = useState(false);
  const [triggeringEnrich, setTriggeringEnrich] = useState(false);
  const [cleaningJunk, setCleaningJunk] = useState(false);
  const [cancellingJunk, setCancellingJunk] = useState(false);

  // Cover Manager & Context Menu
  const [coverTarget, setCoverTarget] = useState<CoverManagerTarget | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  // Folder browser state
  const [browseStorageId, setBrowseStorageId] = useState<string | null>(() =>
    samePersistedDevice ? persistedDapState.browseStorageId : null,
  );
  const [breadcrumbs, setBreadcrumbs] = useState<BreadcrumbItem[]>(() =>
    samePersistedDevice && persistedDapState.breadcrumbs.length > 0
      ? persistedDapState.breadcrumbs
      : [{ objectId: null, name: '根目录', relativePath: '' }],
  );
  const [folderEntries, setFolderEntries] = useState<DapFolderEntry[]>([]);
  const [folderLoading, setFolderLoading] = useState(false);
  const [folderError, setFolderError] = useState<string | null>(null);
  const [newFolderModalOpen, setNewFolderModalOpen] = useState(false);
  const [newFolderName, setNewFolderName] = useState('');
  const [creatingFolder, setCreatingFolder] = useState(false);

  // Modals: Edit Track / Edit Album / Delete Confirm
  const [editingTrack, setEditingTrack] = useState<DapTrack | null>(null);
  const [trackForm, setTrackForm] = useState({
    newFileName: '',
    title: '',
    artist: '',
    album: '',
    trackNo: '',
    discNo: '',
  });
  const [savingTrack, setSavingTrack] = useState(false);

  const [editingAlbum, setEditingAlbum] = useState<DapAlbum | null>(null);
  const [albumForm, setAlbumForm] = useState({
    newFolderName: '',
    albumTitle: '',
    artist: '',
    updateEmbeddedTags: true,
  });
  const [savingAlbum, setSavingAlbum] = useState(false);

  const [deleteConfirm, setDeleteConfirm] = useState<DeleteConfirmState | null>(null);
  const [deleting, setDeleting] = useState(false);

  // Pillar 1: Cover fallback & Level-2 "更多" dropdown state
  const [failedCoverUrls, setFailedCoverUrls] = useState<Record<string, boolean>>({});
  const markCoverFailed = useCallback((url: string) => {
    setFailedCoverUrls((prev) => (prev[url] ? prev : { ...prev, [url]: true }));
  }, []);
  const [albumMoreMenuOpen, setAlbumMoreMenuOpen] = useState(false);

  // Pillar 2: Wireless LAN DAP discovery, 4-digit PIN pairing & disconnect state
  const [lanModalOpen, setLanModalOpen] = useState(false);
  const [lanIpInput, setLanIpInput] = useState('');
  const [lanPortInput, setLanPortInput] = useState('28920');
  const [lanPinInput, setLanPinInput] = useState('');
  const [lanDeviceNameInput, setLanDeviceNameInput] = useState('');
  const [lanSelectedDeviceId, setLanSelectedDeviceId] = useState<string | null>(null);
  const [lanPairing, setLanPairing] = useState(false);
  const [lanConnectingId, setLanConnectingId] = useState<string | null>(null);
  const [lanError, setLanError] = useState<string | null>(null);
  const [lanPinPromptHint, setLanPinPromptHint] = useState<string | null>(null);
  const [disconnectingLan, setDisconnectingLan] = useState(false);
  const [lanScanBusy, setLanScanBusy] = useState(false);
  const [lanSyncBusy, setLanSyncBusy] = useState(false);
  const [lanAlbumTracksCache, setLanAlbumTracksCache] = useState<Record<string, DapTrack[]>>({});
  const [lanAlbumTracksLoadingId, setLanAlbumTracksLoadingId] = useState<string | null>(null);
  const [lanTracksHydratingProgress, setLanTracksHydratingProgress] = useState<{
    done: number;
    total: number;
  } | null>(null);
  const lanAlbumTracksAttemptedRef = useRef<Set<string>>(new Set());
  const lastDapToolTriggerRef = useRef<{
    kind: 'dedup' | 'coverRematch';
    at: number;
  } | null>(null);
  const latestDapAlbumsRef = useRef(dapSnapshot.albums);
  latestDapAlbumsRef.current = dapSnapshot.albums;
  const latestDapTracksRef = useRef(dapSnapshot.tracks);
  latestDapTracksRef.current = dapSnapshot.tracks;
  const latestLanAlbumTracksCacheRef = useRef(lanAlbumTracksCache);
  latestLanAlbumTracksCacheRef.current = lanAlbumTracksCache;
  const lanPinInputRef = useRef<HTMLInputElement | null>(null);
  const lanIpInputRef = useRef<HTMLInputElement | null>(null);
  const lastLanEndpointRef = useRef<{ ip: string; port: number; deviceName: string } | null>(null);
  const lastPinPromptJobIdRef = useRef<string | null>(null);

  const activeLanEndpoint = useMemo(
    () =>
      isLanWifi
        ? extractLanEndpointFromDevice(device, lanDiscoveredDaps, lastLanEndpointRef.current)
        : null,
    [isLanWifi, device, lanDiscoveredDaps],
  );

  useEffect(() => {
    if (isLanWifi && activeLanEndpoint) {
      lastLanEndpointRef.current = activeLanEndpoint;
    }
  }, [isLanWifi, activeLanEndpoint]);

  useEffect(() => {
    setAlbumMoreMenuOpen(false);
  }, [selectedAlbumId, device?.deviceId]);

  useEffect(() => {
    if (!isConnected || !isLanWifi) {
      setRemoteDrawerOpen(false);
    }
  }, [isConnected, isLanWifi]);

  const openLanModal = useCallback(
    (prefill?: {
      ip?: string;
      port?: number;
      deviceName?: string;
      deviceId?: string | null;
      focusPin?: boolean;
      hint?: string | null;
    }) => {
      setImportMenuOpen(false);
      setHandoffMenuOpen(false);
      setRemoteDrawerOpen(false);
      setMaintenanceOpen(false);
      setAlbumMoreMenuOpen(false);
      setLanError(null);
      setLanPinPromptHint(prefill?.hint ?? null);
      if (prefill?.ip !== undefined) {
        setLanIpInput(prefill.ip);
      }
      if (prefill?.port !== undefined) {
        setLanPortInput(String(prefill.port || 28920));
      } else if (!lanPortInput.trim()) {
        setLanPortInput('28920');
      }
      if (prefill?.deviceName !== undefined) {
        setLanDeviceNameInput(prefill.deviceName);
      }
      if (prefill?.deviceId !== undefined) {
        setLanSelectedDeviceId(prefill.deviceId);
      }
      setLanPinInput('');
      setLanModalOpen(true);
      if (prefill?.focusPin) {
        window.requestAnimationFrame(() => {
          lanPinInputRef.current?.focus();
          lanPinInputRef.current?.select();
        });
      }
    },
    [lanPortInput],
  );

  const openLanPinRepairForDevice = useCallback(
    (targetDev: DapDeviceInfo | null, hint?: string) => {
      const endpoint = extractLanEndpointFromDevice(
        targetDev,
        lanDiscoveredDaps,
        lastLanEndpointRef.current,
      );
      openLanModal({
        ip: endpoint?.ip ?? '',
        port: endpoint?.port ?? 28920,
        deviceName: endpoint?.deviceName ?? targetDev?.name ?? '',
        deviceId: targetDev?.deviceId ?? null,
        focusPin: true,
        hint: hint || '无线播放器配对码已更新，请输入新的 4 位配对码',
      });
    },
    [lanDiscoveredDaps, openLanModal],
  );

  const handlePossibleLanPinError = useCallback(
    (err: unknown, targetDev?: DapDeviceInfo | null): boolean => {
      const parsed = parseIpcError(err);
      if (!parsed.isLanPinRequired && !/\b401\b/.test(parsed.message)) return false;
      openLanPinRepairForDevice(
        targetDev ?? device,
        parsed.message || '无线播放器配对码已更新，请输入新的 4 位配对码',
      );
      return true;
    },
    [device, openLanPinRepairForDevice],
  );

  useEffect(() => {
    void refreshPcLanStatus();
  }, [refreshPcLanStatus]);

  useEffect(() => {
    if (!lanModalOpen) return;
    void discoverLanDaps();
    void refreshPcLanStatus();
  }, [lanModalOpen, discoverLanDaps, refreshPcLanStatus]);

  useEffect(() => {
    if (!isLanWifi || !dapSyncProgress || dapSyncProgress.stage !== 'Failed') return;
    if (lastPinPromptJobIdRef.current === dapSyncProgress.jobId) return;
    const parsed = parseIpcError(dapSyncProgress.message);
    if (!parsed.isLanPinRequired && !/\b401\b/.test(parsed.message)) return;
    lastPinPromptJobIdRef.current = dapSyncProgress.jobId;
    openLanPinRepairForDevice(
      device,
      parsed.message || '无线播放器配对码已更新，请输入新的 4 位配对码',
    );
  }, [isLanWifi, dapSyncProgress, device, openLanPinRepairForDevice]);

  useEffect(() => {
    setTargetRootInput(settings.dapTargetRootDir || 'Music');
  }, [settings.dapTargetRootDir]);

  useEffect(() => {
    persistedDapState.deviceId = device?.deviceId ?? null;
    persistedDapState.subTab = subTab;
    persistedDapState.formatFilter = formatFilter;
    persistedDapState.storageFilterId = storageFilterId;
    persistedDapState.sortKey = sortKey;
    persistedDapState.sortDir = sortDir;
    persistedDapState.query = query;
    persistedDapState.selectedAlbumId = selectedAlbumId;
    persistedDapState.lastViewedAlbumId = lastViewedAlbumId;
    persistedDapState.selectedDiscFilter = selectedDiscFilter;
    persistedDapState.browseStorageId = browseStorageId;
    persistedDapState.breadcrumbs = breadcrumbs;
  }, [
    device?.deviceId,
    subTab,
    formatFilter,
    storageFilterId,
    sortKey,
    sortDir,
    query,
    selectedAlbumId,
    lastViewedAlbumId,
    selectedDiscFilter,
    browseStorageId,
    breadcrumbs,
  ]);

  // Persist & restore #hiresdesk-main-scroll across workspace switches
  useEffect(() => {
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (!mainEl) return;

    const onMainScroll = () => {
      if (useAppStore.getState().activeWorkspace !== 'dap') return;
      if (isRestoringMainScrollRef.current) return;
      const top = mainEl.scrollTop;
      if (selectedAlbumIdRef.current) {
        level2MainScrollRef.current = top;
        persistedDapState.level2MainScrollTop = top;
      } else {
        mainScrollRef.current = top;
        persistedDapState.mainScrollTop = top;
      }
    };

    mainEl.addEventListener('scroll', onMainScroll, { passive: true });

    let innerRaf = 0;
    let outerRaf = 0;
    if (!useAppStore.getState().focusDapAlbumId) {
      const targetTop = Math.max(
        0,
        selectedAlbumIdRef.current
          ? persistedDapState.level2MainScrollTop
          : persistedDapState.mainScrollTop,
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

  // Scroll #hiresdesk-main-scroll cleanly to top when user explicitly changes sub-tab/filter/sort/query
  useEffect(() => {
    const nextKey = `${subTab}|${formatFilter}|${storageFilterId ?? ''}|${sortKey}|${sortDir}|${deferredQuery}`;
    if (prevBrowseFilterKeyRef.current === nextKey) return;
    prevBrowseFilterKeyRef.current = nextKey;
    mainScrollRef.current = 0;
    persistedDapState.mainScrollTop = 0;
    albumGridScrollRef.current = 0;
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl && !selectedAlbumIdRef.current) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
      if (mainEl.scrollTop !== 0) mainEl.scrollTop = 0;
    }
  }, [subTab, formatFilter, storageFilterId, sortKey, sortDir, deferredQuery, albumGridScrollRef]);

  const handleOpenAlbum = useCallback((album: DapAlbum) => {
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      mainScrollRef.current = mainEl.scrollTop;
      persistedDapState.mainScrollTop = mainEl.scrollTop;
    }
    level2MainScrollRef.current = 0;
    persistedDapState.level2MainScrollTop = 0;
    persistedDapVirtualScroll.detailTracks.current = 0;
    setSelectedAlbumId(album.id);
    setLastViewedAlbumId(album.id);
    setSelectedDiscFilter('ALL');
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
  }, []);

  const handleBackToAlbums = useCallback(() => {
    setSelectedAlbumId(null);
    setSelectedDiscFilter('ALL');
    level2MainScrollRef.current = 0;
    persistedDapState.level2MainScrollTop = 0;
    persistedDapVirtualScroll.detailTracks.current = 0;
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

  // Reset storage filter & browser storage ONLY when connected device actually changes
  useEffect(() => {
    const currentDeviceId = device?.deviceId ?? null;
    const deviceChanged = prevDeviceIdRef.current !== currentDeviceId;
    prevDeviceIdRef.current = currentDeviceId;

    if (deviceChanged) {
      setHandoffMenuOpen(false);
      setMaintenanceOpen(false);
      setDiffSyncOpen(false);
      setDapDedupOpen(false);
      setDapCoverRematchOpen(false);
      setAlbumBatchMode(false);
      setBatchArtistModalOpen(false);
      setSelectedAlbumId(null);
      setLastViewedAlbumId(null);
      setSelectedDiscFilter('ALL');
      setLanAlbumTracksCache({});
      setLanAlbumTracksLoadingId(null);
      setLanTracksHydratingProgress(null);
      lanAlbumTracksAttemptedRef.current.clear();
      albumGridScrollRef.current = 0;
      persistedDapVirtualScroll.allTracks.current = 0;
      persistedDapVirtualScroll.detailTracks.current = 0;
      mainScrollRef.current = 0;
      level2MainScrollRef.current = 0;
      persistedDapState.mainScrollTop = 0;
      persistedDapState.level2MainScrollTop = 0;
    }

    if (!device || device.storages.length === 0) {
      setStorageFilterId(null);
      setBrowseStorageId(null);
      setBreadcrumbs([{ objectId: null, name: '根目录', relativePath: '' }]);
      setFolderEntries([]);
      return;
    }

    if (storageFilterId && !device.storages.some((st) => st.storageId === storageFilterId)) {
      setStorageFilterId(null);
    }

    if (!browseStorageId || !device.storages.some((st) => st.storageId === browseStorageId)) {
      const preferred =
        device.storages.find((st) => st.storageId === settings.dapTargetStorageId) ||
        device.storages.find((st) => st.kind === 'sdCard' && !st.readOnly) ||
        device.storages[0];
      setBrowseStorageId(preferred?.storageId ?? null);
      setBreadcrumbs([{ objectId: null, name: '根目录', relativePath: '' }]);
    }
  }, [device?.deviceId, device?.storages.length]);

  useEffect(() => {
    if (!selectedAlbumId) return;
    if (
      !dapScanning &&
      dapSnapshot.albums.length > 0 &&
      !dapSnapshot.albums.some((a) => a.id === selectedAlbumId)
    ) {
      setSelectedAlbumId(null);
    }
  }, [selectedAlbumId, dapScanning, dapSnapshot.albums]);

  // External 1-click locate DAP album (e.g. from PlayerBar / NowPlayingDrawer)
  useEffect(() => {
    if (!focusDapAlbumId) return;
    const stripped = focusDapAlbumId.replace(/^dap::/, '');
    const matched = dapSnapshot.albums.find(
      (a) =>
        a.id === focusDapAlbumId ||
        `dap::${a.id}` === focusDapAlbumId ||
        a.id === stripped,
    );
    if (!matched) {
      if (!dapScanning && !dapLoading) {
        setFocusDapAlbumId(null);
      }
      return;
    }
    setSubTab('albums');
    setSelectedAlbumId(matched.id);
    setLastViewedAlbumId(matched.id);
    setSelectedDiscFilter('ALL');
    level2MainScrollRef.current = 0;
    persistedDapState.level2MainScrollTop = 0;
    persistedDapVirtualScroll.detailTracks.current = 0;
    const mainEl = document.getElementById('hiresdesk-main-scroll');
    if (mainEl) {
      mainEl.scrollTo({ top: 0, behavior: 'instant' });
    }
    setFocusDapAlbumId(null);
  }, [focusDapAlbumId, dapSnapshot.albums, dapScanning, dapLoading, setFocusDapAlbumId]);

  const effectiveTargetStorageId = useMemo(() => {
    if (!device || device.storages.length === 0) return null;
    if (
      settings.dapTargetStorageId &&
      device.storages.some((s) => s.storageId === settings.dapTargetStorageId && !s.readOnly)
    ) {
      return settings.dapTargetStorageId;
    }
    const writableSd = device.storages
      .filter((s) => s.kind === 'sdCard' && !s.readOnly)
      .sort((a, b) => b.totalBytes - a.totalBytes)[0];
    if (writableSd) return writableSd.storageId;
    const anyWritable = device.storages.find((s) => !s.readOnly);
    return anyWritable?.storageId ?? device.storages[0]?.storageId ?? null;
  }, [device, settings.dapTargetStorageId]);

  const currentBreadcrumb = breadcrumbs[breadcrumbs.length - 1] || {
    objectId: null,
    name: '根目录',
    relativePath: '',
  };

  const loadFolderContents = useCallback(
    async (devId: string, storageId: string, parentObjectId: string | null) => {
      setFolderLoading(true);
      setFolderError(null);
      try {
        const entries = await tauriApi.dapBrowseFolder(devId, storageId, parentObjectId);
        const sorted = [...entries].sort((a, b) => {
          if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
          return a.name.localeCompare(b.name, 'zh-CN');
        });
        setFolderEntries(sorted);
      } catch (err) {
        setFolderEntries([]);
        const parsed = parseIpcError(err);
        setFolderError(parsed.message);
        handlePossibleLanPinError(err);
      } finally {
        setFolderLoading(false);
      }
    },
    [handlePossibleLanPinError],
  );

  useEffect(() => {
    if (subTab !== 'folders' || !isConnected || !device || !browseStorageId) return;
    void loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
  }, [
    subTab,
    isConnected,
    device?.deviceId,
    browseStorageId,
    currentBreadcrumb.objectId,
    loadFolderContents,
  ]);

  // Global Ctrl+K Command Palette triggers for DAP Full Dedup & Batch Cover Re-Match
  useEffect(() => {
    if (!pendingDapToolModal) return;
    const requested = pendingDapToolModal;
    setPendingDapToolModal(null);
    lastDapToolTriggerRef.current = { kind: requested, at: Date.now() };
    setImportMenuOpen(false);
    setHandoffMenuOpen(false);
    setMaintenanceOpen(false);
    if (!isConnected || !device) {
      pushToast({
        tone: 'warning',
        title: '请先连接便携播放器或绑定 TF 存储卡',
      });
      return;
    }
    if (requested === 'dedup') {
      setDapCoverRematchOpen(false);
      setDapDedupOpen(true);
    } else if (requested === 'coverRematch') {
      setDapDedupOpen(false);
      setDapCoverRematchOpen(true);
    }
  }, [pendingDapToolModal, setPendingDapToolModal, isConnected, device, pushToast]);

  useEffect(() => {
    const handleOpenDedup = () => {
      if (
        lastDapToolTriggerRef.current?.kind === 'dedup' &&
        Date.now() - lastDapToolTriggerRef.current.at < 500
      ) {
        return;
      }
      setImportMenuOpen(false);
      setHandoffMenuOpen(false);
      setMaintenanceOpen(false);
      if (!isConnected || !device) {
        pushToast({
          tone: 'warning',
          title: '请先连接便携播放器或绑定 TF 存储卡',
        });
        return;
      }
      setDapCoverRematchOpen(false);
      setDapDedupOpen(true);
    };

    const handleOpenCoverRematch = () => {
      if (
        lastDapToolTriggerRef.current?.kind === 'coverRematch' &&
        Date.now() - lastDapToolTriggerRef.current.at < 500
      ) {
        return;
      }
      setImportMenuOpen(false);
      setHandoffMenuOpen(false);
      setMaintenanceOpen(false);
      if (!isConnected || !device) {
        pushToast({
          tone: 'warning',
          title: '请先连接便携播放器或绑定 TF 存储卡',
        });
        return;
      }
      setDapDedupOpen(false);
      setDapCoverRematchOpen(true);
    };

    window.addEventListener('hiresdesk:open-dap-dedup', handleOpenDedup);
    window.addEventListener('hiresdesk:open-dap-cover-rematch', handleOpenCoverRematch);
    return () => {
      window.removeEventListener('hiresdesk:open-dap-dedup', handleOpenDedup);
      window.removeEventListener('hiresdesk:open-dap-cover-rematch', handleOpenCoverRematch);
    };
  }, [isConnected, device, pushToast]);

  const missingCoverCount = useMemo(
    () => dapSnapshot.albums.filter((a) => !a.coverPath || !a.coverPath.trim()).length,
    [dapSnapshot.albums],
  );

  const handleLocateDapAlbumFromModal = useCallback(
    (albumId: string) => {
      setDapDedupOpen(false);
      const stripped = albumId.replace(/^dap::/, '');
      const matched = dapSnapshot.albums.find(
        (a) => a.id === albumId || `dap::${a.id}` === albumId || a.id === stripped,
      );
      setSubTab('albums');
      if (matched) {
        handleOpenAlbum(matched);
      } else {
        setFocusDapAlbumId(albumId);
      }
    },
    [dapSnapshot.albums, handleOpenAlbum, setFocusDapAlbumId],
  );

  const albumById = useMemo(() => {
    const map = new Map<string, DapAlbum>();
    for (const album of dapSnapshot.albums) {
      map.set(album.id, album);
    }
    return map;
  }, [dapSnapshot.albums]);

  const effectiveAllDapTracks = useMemo(() => {
    if (!isLanWifi || !device) {
      return dapSnapshot.tracks;
    }
    const prefix = `${device.deviceId}::`;
    const cacheKeys = Object.keys(lanAlbumTracksCache);
    const hasDeviceCache = cacheKeys.some((k) => k.startsWith(prefix));
    if (!hasDeviceCache) {
      return dapSnapshot.tracks;
    }
    const seen = new Set<string>();
    const merged: DapTrack[] = [];
    for (const tr of dapSnapshot.tracks) {
      if (!seen.has(tr.id)) {
        seen.add(tr.id);
        merged.push(tr);
      }
    }
    for (const key of cacheKeys) {
      if (!key.startsWith(prefix)) continue;
      const list = lanAlbumTracksCache[key];
      if (!list) continue;
      for (const tr of list) {
        if (!seen.has(tr.id)) {
          seen.add(tr.id);
          merged.push(tr);
        }
      }
    }
    return merged;
  }, [isLanWifi, device, dapSnapshot.tracks, lanAlbumTracksCache]);

  const isLanTracksFullyHydrated = useMemo(() => {
    if (!isLanWifi) return true;
    if (!device) return false;
    if (dapSnapshot.albums.length === 0) return true;
    const snapshotAlbumIds = new Set<string>();
    for (const tr of dapSnapshot.tracks) {
      snapshotAlbumIds.add(tr.albumId);
    }
    const deviceId = device.deviceId;
    return dapSnapshot.albums.every(
      (album) =>
        (album.trackCount || 0) === 0 ||
        snapshotAlbumIds.has(album.id) ||
        Object.prototype.hasOwnProperty.call(
          lanAlbumTracksCache,
          `${deviceId}::${album.id}`,
        ),
    );
  }, [isLanWifi, device, dapSnapshot.albums, dapSnapshot.tracks, lanAlbumTracksCache]);

  const trackByObjectId = useMemo(() => {
    const map = new Map<string, DapTrack>();
    for (const tr of effectiveAllDapTracks) {
      map.set(tr.objectId, tr);
    }
    return map;
  }, [effectiveAllDapTracks]);

  const handleSortKeyChange = useCallback((nextKey: DapSortKey) => {
    setSortKey(nextKey);
    if (nextKey === 'title' || nextKey === 'artist') {
      setSortDir('asc');
    } else if (nextKey !== 'default') {
      setSortDir('desc');
    }
  }, []);

  const handleColumnSortToggle = useCallback((colKey: DapSortKey) => {
    setSortKey((prevKey) => {
      if (prevKey === colKey) {
        setSortDir((prevDir) => (prevDir === 'asc' ? 'desc' : 'asc'));
        return prevKey;
      }
      setSortDir(colKey === 'title' || colKey === 'artist' ? 'asc' : 'desc');
      return colKey;
    });
  }, []);

  const filteredAlbums = useMemo(() => {
    const q = deferredQuery.trim().toLowerCase();
    const list = dapSnapshot.albums.filter((album) => {
      if (storageFilterId && album.storageId !== storageFilterId) return false;
      if (!matchesFormatFilter(album.formatBadge, formatFilter)) return false;
      if (q) {
        const hay =
          `${album.title} ${album.artist} ${album.folderName} ${album.relativePath} ${album.formatBadge}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (sortKey === 'default') return list;
    const dir = sortDir === 'asc' ? 1 : -1;
    const sorted = [...list];
    sorted.sort((a, b) => {
      let cmp = 0;
      switch (sortKey) {
        case 'title':
          cmp = compareByAlphaKey(a.title, b.title);
          break;
        case 'artist':
          cmp =
            compareByAlphaKey(a.artist || '', b.artist || '') ||
            compareByAlphaKey(a.title, b.title);
          break;
        case 'quality':
          cmp =
            computeAudioQualityScore(a.sampleRate, a.bitDepth, a.formatBadge) -
            computeAudioQualityScore(b.sampleRate, b.bitDepth, b.formatBadge);
          break;
        case 'bitrate':
          cmp = (a.bitrateKbps || 0) - (b.bitrateKbps || 0);
          break;
        case 'size':
          cmp = (a.totalBytes || 0) - (b.totalBytes || 0);
          break;
        case 'duration':
          cmp = (a.totalDurationSecs || 0) - (b.totalDurationSecs || 0);
          break;
      }
      return cmp !== 0 ? cmp * dir : compareByAlphaKey(a.title, b.title);
    });
    return sorted;
  }, [dapSnapshot.albums, storageFilterId, formatFilter, deferredQuery, sortKey, sortDir]);

  const getDapAlbumAlphaKey = useCallback(
    (album: DapAlbum) => (sortKey === 'artist' ? album.artist || album.title : album.title),
    [sortKey],
  );

  const alphaJumpMap = useMemo(
    () => buildAlphaJumpMap(filteredAlbums, getDapAlbumAlphaKey),
    [filteredAlbums, getDapAlbumAlphaKey],
  );

  const activeAlphaBuckets = useMemo(
    () => new Set<string>(alphaJumpMap.keys()),
    [alphaJumpMap],
  );

  useEffect(() => {
    setActiveAlphaBucket(null);
  }, [device?.deviceId, subTab, formatFilter, storageFilterId, sortKey, sortDir, deferredQuery]);

  const handleJumpToAlphaBucket = useCallback(
    (bucket: AlphaBucket) => {
      const targetIdx = alphaJumpMap.get(bucket);
      if (targetIdx === undefined) return;
      setActiveAlphaBucket(bucket);

      const now = performance.now();
      const scrollBehavior: ScrollBehavior =
        now - lastAlphaJumpAtRef.current < 180 ? 'auto' : 'smooth';
      lastAlphaJumpAtRef.current = now;

      const wrapper = albumGridWrapperRef.current;
      const scrollEl = wrapper?.firstElementChild as HTMLElement | null;
      if (scrollEl) {
        const contentEl = scrollEl.firstElementChild as HTMLElement | null;
        const effectiveWidth = contentEl?.clientWidth || scrollEl.clientWidth || 960;
        const minItemWidth = 185;
        const gap = 16;
        const minColumns = 2;
        const maxColumns = 6;
        const metaHeight = 146;
        const rawCols = Math.floor((effectiveWidth + gap) / (minItemWidth + gap));
        const cols = Math.max(minColumns, Math.min(maxColumns, rawCols || minColumns));
        const colWidth = Math.max(120, (effectiveWidth - gap * (cols - 1)) / cols);
        const cardHeight = Math.ceil(colWidth + metaHeight);
        const rowStride = cardHeight + gap;
        const targetRow = Math.floor(targetIdx / cols);
        const maxScroll = Math.max(0, scrollEl.scrollHeight - scrollEl.clientHeight);
        const targetTop = Math.min(maxScroll, Math.max(0, targetRow * rowStride));
        albumGridScrollRef.current = targetTop;
        scrollEl.scrollTo({ top: targetTop, behavior: scrollBehavior });

        const mainEl = document.getElementById('hiresdesk-main-scroll');
        if (mainEl && wrapper) {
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

      const targetAlbum = filteredAlbums[targetIdx];
      const mainEl = document.getElementById('hiresdesk-main-scroll');
      let cardEl: HTMLElement | null = null;
      if (targetAlbum) {
        const cards = (wrapper ?? document).querySelectorAll<HTMLElement>('[data-album-id]');
        for (let i = 0; i < cards.length; i += 1) {
          if (cards[i].dataset.albumId === targetAlbum.id) {
            cardEl = cards[i];
            break;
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
      }
    },
    [alphaJumpMap, filteredAlbums],
  );

  const filteredTracks = useMemo(() => {
    const q = deferredQuery.trim().toLowerCase();
    const list = effectiveAllDapTracks.filter((tr) => {
      if (storageFilterId && tr.storageId !== storageFilterId) return false;
      if (!matchesFormatFilter(tr.format, formatFilter)) return false;
      if (q) {
        const hay =
          `${tr.title} ${tr.artist} ${tr.albumTitle} ${tr.fileName} ${tr.relativePath} ${tr.format}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (sortKey === 'default') return list;
    const dir = sortDir === 'asc' ? 1 : -1;
    const sorted = [...list];
    sorted.sort((a, b) => {
      let cmp = 0;
      switch (sortKey) {
        case 'title':
          cmp = (a.title || a.fileName).localeCompare(b.title || b.fileName, 'zh-CN');
          break;
        case 'artist':
          cmp =
            (a.artist || '').localeCompare(b.artist || '', 'zh-CN') ||
            (a.albumTitle || '').localeCompare(b.albumTitle || '', 'zh-CN');
          break;
        case 'quality':
          cmp =
            computeAudioQualityScore(a.sampleRate, a.bitDepth, a.format) -
            computeAudioQualityScore(b.sampleRate, b.bitDepth, b.format);
          break;
        case 'bitrate':
          cmp = (a.bitrateKbps || 0) - (b.bitrateKbps || 0);
          break;
        case 'size':
          cmp = (a.sizeBytes || 0) - (b.sizeBytes || 0);
          break;
        case 'duration':
          cmp = (a.durationSecs || 0) - (b.durationSecs || 0);
          break;
      }
      return cmp !== 0
        ? cmp * dir
        : (a.title || a.fileName).localeCompare(b.title || b.fileName, 'zh-CN');
    });
    return sorted;
  }, [effectiveAllDapTracks, storageFilterId, formatFilter, deferredQuery, sortKey, sortDir]);

  const tracksTabCount = useMemo(() => {
    if (isLanTracksFullyHydrated) {
      return filteredTracks.length;
    }
    if (!storageFilterId && formatFilter === 'ALL' && !deferredQuery.trim()) {
      return (
        dapSnapshot.totalTracks ||
        dapSnapshot.albums.reduce((sum, a) => sum + (a.trackCount || 0), 0)
      );
    }
    return filteredAlbums.reduce((sum, a) => sum + (a.trackCount || 0), 0);
  }, [
    isLanTracksFullyHydrated,
    filteredTracks.length,
    storageFilterId,
    formatFilter,
    deferredQuery,
    dapSnapshot.totalTracks,
    dapSnapshot.albums,
    filteredAlbums,
  ]);

  const lanAlbumsRosterKey = useMemo(() => {
    if (!isLanWifi || !device) return '';
    return `${device.deviceId}|${dapSnapshot.scannedAt}|${dapSnapshot.albums
      .map((a) => a.id)
      .join(',')}`;
  }, [isLanWifi, device, dapSnapshot.scannedAt, dapSnapshot.albums]);

  useEffect(() => {
    const activeDeviceId = device?.deviceId ?? null;
    if (subTab !== 'tracks' || !isConnected || !isLanWifi || !activeDeviceId) {
      setLanTracksHydratingProgress(null);
      return;
    }
    const albumsSnapshot = latestDapAlbumsRef.current;
    if (albumsSnapshot.length === 0) {
      setLanTracksHydratingProgress(null);
      return;
    }
    const snapshotAlbumIds = new Set<string>();
    for (const tr of latestDapTracksRef.current) {
      snapshotAlbumIds.add(tr.albumId);
    }
    const existingCache = latestLanAlbumTracksCacheRef.current;
    const uncachedAlbums = albumsSnapshot.filter((album) => {
      if ((album.trackCount || 0) === 0) return false;
      if (snapshotAlbumIds.has(album.id)) return false;
      const cacheKey = `${activeDeviceId}::${album.id}`;
      return !Object.prototype.hasOwnProperty.call(existingCache, cacheKey);
    });

    if (uncachedAlbums.length === 0) {
      setLanTracksHydratingProgress(null);
      return;
    }

    let cancelled = false;
    const totalCount = albumsSnapshot.length;
    let doneCount = totalCount - uncachedAlbums.length;
    setLanTracksHydratingProgress({ done: doneCount, total: totalCount });

    let nextIndex = 0;
    let pendingBatch: Record<string, DapTrack[]> = {};
    let pendingBatchSize = 0;
    const flushBatch = () => {
      if (pendingBatchSize === 0) return;
      const batchToCommit = pendingBatch;
      pendingBatch = {};
      pendingBatchSize = 0;
      setLanAlbumTracksCache((prev) => ({ ...prev, ...batchToCommit }));
    };

    const CONCURRENCY = 4;
    const runWorker = async () => {
      while (!cancelled) {
        const currentIdx = nextIndex;
        if (currentIdx >= uncachedAlbums.length) break;
        nextIndex += 1;
        const album = uncachedAlbums[currentIdx];
        const cacheKey = `${activeDeviceId}::${album.id}`;
        try {
          const tracks = await loadDapLanAlbumTracks(activeDeviceId, album.id);
          if (cancelled) break;
          pendingBatch[cacheKey] = Array.isArray(tracks) ? tracks : [];
          pendingBatchSize += 1;
        } catch {
          if (cancelled) break;
          pendingBatch[cacheKey] = [];
          pendingBatchSize += 1;
        }
        doneCount += 1;
        if (pendingBatchSize >= CONCURRENCY || doneCount >= totalCount) {
          flushBatch();
        }
        if (!cancelled) {
          setLanTracksHydratingProgress({
            done: Math.min(doneCount, totalCount),
            total: totalCount,
          });
        }
      }
    };

    const workerCount = Math.min(CONCURRENCY, uncachedAlbums.length);
    void Promise.all(Array.from({ length: workerCount }, () => runWorker())).finally(() => {
      if (!cancelled) {
        flushBatch();
        setLanTracksHydratingProgress(null);
      }
    });

    return () => {
      cancelled = true;
    };
  }, [
    subTab,
    isConnected,
    isLanWifi,
    device?.deviceId,
    lanAlbumsRosterKey,
    loadDapLanAlbumTracks,
  ]);

  const filteredTrackIds = useMemo(
    () => filteredTracks.map((t) => t.id),
    [filteredTracks],
  );

  const selectedAlbum = useMemo(
    () => dapSnapshot.albums.find((a) => a.id === selectedAlbumId) || null,
    [dapSnapshot.albums, selectedAlbumId],
  );

  const selectedAlbumHasSnapshotTracks = useMemo(
    () =>
      Boolean(
        selectedAlbumId && dapSnapshot.tracks.some((t) => t.albumId === selectedAlbumId),
      ),
    [selectedAlbumId, dapSnapshot.tracks],
  );

  useEffect(() => {
    const activeDeviceId = device?.deviceId ?? null;
    if (!isLanWifi || !activeDeviceId || !selectedAlbumId) {
      setLanAlbumTracksLoadingId(null);
      return;
    }
    const cacheKey = `${activeDeviceId}::${selectedAlbumId}`;
    if (selectedAlbumHasSnapshotTracks || (lanAlbumTracksCache[cacheKey]?.length ?? 0) > 0) {
      setLanAlbumTracksLoadingId((cur) => (cur === selectedAlbumId ? null : cur));
      return;
    }
    if (lanAlbumTracksAttemptedRef.current.has(cacheKey)) {
      return;
    }
    lanAlbumTracksAttemptedRef.current.add(cacheKey);
    let cancelled = false;
    setLanAlbumTracksLoadingId(selectedAlbumId);
    void loadDapLanAlbumTracks(activeDeviceId, selectedAlbumId)
      .then((tracks) => {
        if (Array.isArray(tracks) && tracks.length > 0) {
          setLanAlbumTracksCache((prev) => ({ ...prev, [cacheKey]: tracks }));
        }
      })
      .catch((err) => {
        lanAlbumTracksAttemptedRef.current.delete(cacheKey);
        if (!cancelled) {
          handlePossibleLanPinError(err);
        }
      })
      .finally(() => {
        setLanAlbumTracksLoadingId((cur) => (cur === selectedAlbumId ? null : cur));
      });
    return () => {
      cancelled = true;
    };
  }, [
    isLanWifi,
    device?.deviceId,
    selectedAlbumId,
    selectedAlbumHasSnapshotTracks,
    loadDapLanAlbumTracks,
    handlePossibleLanPinError,
  ]);

  const selectedAlbumTracks = useMemo(() => {
    if (!selectedAlbumId) return [];
    const fromSnapshot = dapSnapshot.tracks.filter((t) => t.albumId === selectedAlbumId);
    const cacheKey = device ? `${device.deviceId}::${selectedAlbumId}` : '';
    const source =
      fromSnapshot.length > 0
        ? fromSnapshot
        : cacheKey && lanAlbumTracksCache[cacheKey]
          ? lanAlbumTracksCache[cacheKey]
          : [];
    return [...source].sort(
      (a, b) =>
        resolveDapTrackDiscNo(a) - resolveDapTrackDiscNo(b) ||
        a.trackNo - b.trackNo ||
        a.fileName.localeCompare(b.fileName),
    );
  }, [dapSnapshot.tracks, selectedAlbumId, device?.deviceId, lanAlbumTracksCache]);

  const availableDiscs = useMemo(() => {
    const set = new Set<number>();
    for (const t of selectedAlbumTracks) {
      set.add(resolveDapTrackDiscNo(t));
    }
    return Array.from(set).sort((a, b) => a - b);
  }, [selectedAlbumTracks]);

  const displayedAlbumTracks = useMemo(() => {
    if (selectedDiscFilter === 'ALL') return selectedAlbumTracks;
    return selectedAlbumTracks.filter((t) => resolveDapTrackDiscNo(t) === selectedDiscFilter);
  }, [selectedAlbumTracks, selectedDiscFilter]);

  const displayedAlbumListItems = useMemo<Level2DapTrackListItem[]>(() => {
    if (displayedAlbumTracks.length === 0) return [];
    const distinctDiscs = new Set<number>();
    for (let i = 0; i < displayedAlbumTracks.length; i += 1) {
      distinctDiscs.add(resolveDapTrackDiscNo(displayedAlbumTracks[i]));
      if (distinctDiscs.size >= 2) break;
    }
    if (distinctDiscs.size < 2) {
      return displayedAlbumTracks.map((track, trackIndex) => ({
        kind: 'track' as const,
        track,
        trackIndex,
      }));
    }
    const items: Level2DapTrackListItem[] = [];
    let i = 0;
    while (i < displayedAlbumTracks.length) {
      const discNo = resolveDapTrackDiscNo(displayedAlbumTracks[i]);
      let j = i + 1;
      while (
        j < displayedAlbumTracks.length &&
        resolveDapTrackDiscNo(displayedAlbumTracks[j]) === discNo
      ) {
        j += 1;
      }
      items.push({
        kind: 'disc',
        discNo,
        trackCount: j - i,
        key: `dap-disc-${discNo}-${i}`,
      });
      for (let k = i; k < j; k += 1) {
        items.push({
          kind: 'track',
          track: displayedAlbumTracks[k],
          trackIndex: k,
        });
      }
      i = j;
    }
    return items;
  }, [displayedAlbumTracks]);

  const isSelectedAlbumCompilation = useMemo(() => {
    const distinctArtists = new Set<string>();
    for (const track of displayedAlbumTracks) {
      const normalized = (track.artist || '').trim().toLowerCase();
      if (normalized) {
        distinctArtists.add(normalized);
        if (distinctArtists.size > 1) return true;
      }
    }
    return false;
  }, [displayedAlbumTracks]);

  useEffect(() => {
    if (selectedDiscFilter !== 'ALL' && !availableDiscs.includes(selectedDiscFilter)) {
      setSelectedDiscFilter('ALL');
    }
  }, [availableDiscs, selectedDiscFilter]);

  // 3D Batch Selection Hooks (Albums Grid / All Tracks / Level-2 Album Tracks / Folder Browser)
  const albumBatch = useBatchSelection({
    items: filteredAlbums,
    getId: (album) => album.id,
  });

  const trackBatch = useBatchSelection({
    items: filteredTracks,
    getId: (track) => track.id,
  });

  const albumDrillTrackBatch = useBatchSelection({
    items: displayedAlbumTracks,
    getId: (track) => track.id,
  });

  const folderBatch = useBatchSelection({
    items: folderEntries,
    getId: (entry) => entry.objectId,
  });

  const setAlbumSelectedIds = albumBatch.setSelectedIds;
  const setTrackSelectedIds = trackBatch.setSelectedIds;
  const setAlbumDrillSelectedIds = albumDrillTrackBatch.setSelectedIds;
  const setFolderSelectedIds = folderBatch.setSelectedIds;

  useEffect(() => {
    setAlbumSelectedIds([]);
    setTrackSelectedIds([]);
    setAlbumDrillSelectedIds([]);
    setFolderSelectedIds([]);
  }, [
    device?.deviceId,
    setAlbumSelectedIds,
    setTrackSelectedIds,
    setAlbumDrillSelectedIds,
    setFolderSelectedIds,
  ]);

  useEffect(() => {
    setAlbumDrillSelectedIds([]);
  }, [selectedAlbumId, setAlbumDrillSelectedIds]);

  useEffect(() => {
    setFolderSelectedIds([]);
  }, [browseStorageId, currentBreadcrumb.objectId, setFolderSelectedIds]);

  useEffect(() => {
    const validAlbumIds = new Set(dapSnapshot.albums.map((a) => a.id));
    setAlbumSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validAlbumIds.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [dapSnapshot.albums, setAlbumSelectedIds]);

  useEffect(() => {
    const validTrackIds = new Set(effectiveAllDapTracks.map((t) => t.id));
    setTrackSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validTrackIds.has(id));
      return next.length === prev.length ? prev : next;
    });
    const validDrillTrackIds = new Set(validTrackIds);
    for (const tr of selectedAlbumTracks) {
      validDrillTrackIds.add(tr.id);
    }
    setAlbumDrillSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validDrillTrackIds.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [effectiveAllDapTracks, selectedAlbumTracks, setTrackSelectedIds, setAlbumDrillSelectedIds]);

  useEffect(() => {
    const validEntryIds = new Set(folderEntries.map((e) => e.objectId));
    setFolderSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validEntryIds.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, [folderEntries, setFolderSelectedIds]);

  // Strict capture-phase Escape isolation for page-local inline dialogs & menus
  useEffect(() => {
    const hasInlineOverlay = Boolean(
      deleteConfirm ||
        batchArtistModalOpen ||
        editingTrack ||
        editingAlbum ||
        newFolderModalOpen ||
        lanModalOpen ||
        albumMoreMenuOpen ||
        contextMenu ||
        importMenuOpen ||
        handoffMenuOpen,
    );
    if (!hasInlineOverlay) return;

    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      const ownMaxZ =
        deleteConfirm ||
        batchArtistModalOpen ||
        editingTrack ||
        editingAlbum ||
        newFolderModalOpen ||
        lanModalOpen
          ? 50
          : albumMoreMenuOpen
            ? 40
            : 30;
      const modals = document.querySelectorAll<HTMLElement>(
        '[data-top-modal="true"], [role="dialog"][aria-modal="true"]',
      );
      for (let i = 0; i < modals.length; i += 1) {
        const z = Number.parseInt(window.getComputedStyle(modals[i]).zIndex, 10) || 0;
        if (z > ownMaxZ) return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (contextMenu) {
        setContextMenu(null);
        return;
      }
      if (deleteConfirm) {
        if (!deleting) setDeleteConfirm(null);
        return;
      }
      if (batchArtistModalOpen) {
        if (!savingBatchArtist) setBatchArtistModalOpen(false);
        return;
      }
      if (editingTrack) {
        if (!savingTrack) setEditingTrack(null);
        return;
      }
      if (editingAlbum) {
        if (!savingAlbum) setEditingAlbum(null);
        return;
      }
      if (newFolderModalOpen) {
        if (!creatingFolder) setNewFolderModalOpen(false);
        return;
      }
      if (lanModalOpen) {
        if (!lanPairing && !lanConnectingId) setLanModalOpen(false);
        return;
      }
      if (albumMoreMenuOpen) {
        setAlbumMoreMenuOpen(false);
        return;
      }
      if (importMenuOpen) {
        setImportMenuOpen(false);
        return;
      }
      if (handoffMenuOpen) {
        setHandoffMenuOpen(false);
      }
    };

    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [
    deleteConfirm,
    deleting,
    batchArtistModalOpen,
    savingBatchArtist,
    editingTrack,
    savingTrack,
    editingAlbum,
    savingAlbum,
    newFolderModalOpen,
    creatingFolder,
    lanModalOpen,
    lanPairing,
    lanConnectingId,
    albumMoreMenuOpen,
    contextMenu,
    importMenuOpen,
    handoffMenuOpen,
  ]);

  // Bubble-phase Escape for batch mode exit + Level-2 back navigation (Esc / Alt+ArrowLeft / Mouse side back button)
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

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;

      if (e.key === 'Escape') {
        const st = useAppStore.getState();
        if (
          deleteConfirm ||
          batchArtistModalOpen ||
          editingTrack ||
          editingAlbum ||
          newFolderModalOpen ||
          lanModalOpen ||
          albumMoreMenuOpen ||
          diffSyncOpen ||
          remoteDrawerOpen ||
          coverTarget ||
          dapDedupOpen ||
          dapCoverRematchOpen ||
          contextMenu ||
          maintenanceOpen ||
          importMenuOpen ||
          handoffMenuOpen ||
          st.queueDrawerOpen ||
          st.nowPlayingOpen ||
          st.detailOpen ||
          document.querySelector('[data-top-modal="true"], [role="dialog"], [aria-modal="true"]')
        ) {
          return;
        }
        if (isEditableTarget(e.target)) {
          return;
        }
        if (subTab === 'albums' && selectedAlbumId) {
          if (albumDrillTrackBatch.selectedCount > 0) {
            return;
          }
          e.preventDefault();
          e.stopPropagation();
          handleBackToAlbums();
          return;
        }
        if (
          subTab === 'albums' &&
          !selectedAlbumId &&
          albumBatch.selectedCount === 0 &&
          albumBatchMode
        ) {
          e.preventDefault();
          e.stopPropagation();
          setAlbumBatchMode(false);
          return;
        }
        return;
      }

      if (
        e.altKey &&
        e.key === 'ArrowLeft' &&
        subTab === 'albums' &&
        selectedAlbumId &&
        !deleteConfirm &&
        !batchArtistModalOpen &&
        !editingTrack &&
        !editingAlbum &&
        !newFolderModalOpen &&
        !lanModalOpen &&
        !albumMoreMenuOpen &&
        !diffSyncOpen &&
        !remoteDrawerOpen &&
        !coverTarget &&
        !dapDedupOpen &&
        !dapCoverRematchOpen
      ) {
        e.preventDefault();
        handleBackToAlbums();
      }
    };

    const onMouseUp = (e: MouseEvent) => {
      if (
        e.button === 3 &&
        subTab === 'albums' &&
        selectedAlbumId &&
        !deleteConfirm &&
        !batchArtistModalOpen &&
        !editingTrack &&
        !editingAlbum &&
        !newFolderModalOpen &&
        !lanModalOpen &&
        !albumMoreMenuOpen &&
        !diffSyncOpen &&
        !remoteDrawerOpen &&
        !coverTarget &&
        !dapDedupOpen &&
        !dapCoverRematchOpen
      ) {
        e.preventDefault();
        handleBackToAlbums();
      }
    };

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('mouseup', onMouseUp);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('mouseup', onMouseUp);
    };
  }, [
    deleteConfirm,
    batchArtistModalOpen,
    editingTrack,
    editingAlbum,
    newFolderModalOpen,
    lanModalOpen,
    albumMoreMenuOpen,
    diffSyncOpen,
    remoteDrawerOpen,
    coverTarget,
    dapDedupOpen,
    dapCoverRematchOpen,
    contextMenu,
    maintenanceOpen,
    importMenuOpen,
    handoffMenuOpen,
    subTab,
    selectedAlbumId,
    albumBatchMode,
    albumBatch.selectedCount,
    albumDrillTrackBatch.selectedCount,
    handleBackToAlbums,
  ]);

  const selectedDapAlbums = useMemo(() => {
    if (albumBatch.selectedCount === 0) return [];
    const ordered: DapAlbum[] = [];
    const seen = new Set<string>();
    for (const album of filteredAlbums) {
      if (albumBatch.selectedSet.has(album.id)) {
        ordered.push(album);
        seen.add(album.id);
      }
    }
    for (const album of dapSnapshot.albums) {
      if (albumBatch.selectedSet.has(album.id) && !seen.has(album.id)) {
        ordered.push(album);
        seen.add(album.id);
      }
    }
    return ordered;
  }, [albumBatch.selectedCount, albumBatch.selectedSet, filteredAlbums, dapSnapshot.albums]);

  const selectedAlbumsBytes = useMemo(
    () => selectedDapAlbums.reduce((sum, a) => sum + (a.totalBytes || 0), 0),
    [selectedDapAlbums],
  );

  const selectedAlbumsTrackCount = useMemo(
    () => selectedDapAlbums.reduce((sum, a) => sum + (a.trackCount || 0), 0),
    [selectedDapAlbums],
  );

  const selectedFolderObjectIds = useMemo(
    () =>
      Array.from(
        new Set(
          selectedDapAlbums
            .map((a) => a.folderObjectId)
            .filter((id): id is string => Boolean(id)),
        ),
      ),
    [selectedDapAlbums],
  );

  const selectedAlbumsCandidateArtists = useMemo(() => {
    const distinct: string[] = [];
    const seen = new Set<string>();
    for (const album of selectedDapAlbums) {
      const trimmed = (album.artist || '').trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        distinct.push(trimmed);
        if (distinct.length >= 6) break;
      }
    }
    return distinct;
  }, [selectedDapAlbums]);

  const selectedTracksList = useMemo(() => {
    if (trackBatch.selectedCount === 0) return [];
    const ordered: DapTrack[] = [];
    const seen = new Set<string>();
    for (const tr of filteredTracks) {
      if (trackBatch.selectedSet.has(tr.id)) {
        ordered.push(tr);
        seen.add(tr.id);
      }
    }
    for (const tr of effectiveAllDapTracks) {
      if (trackBatch.selectedSet.has(tr.id) && !seen.has(tr.id)) {
        ordered.push(tr);
        seen.add(tr.id);
      }
    }
    return ordered;
  }, [trackBatch.selectedCount, trackBatch.selectedSet, filteredTracks, effectiveAllDapTracks]);

  const selectedTracksBytes = useMemo(
    () => selectedTracksList.reduce((acc, t) => acc + (t.sizeBytes || 0), 0),
    [selectedTracksList],
  );

  const deletableSelectedTracks = useMemo(
    () => selectedTracksList.filter((t) => t.canDelete),
    [selectedTracksList],
  );

  const selectedAlbumDrillTracks = useMemo(() => {
    if (albumDrillTrackBatch.selectedCount === 0) return [];
    const ordered: DapTrack[] = [];
    const seen = new Set<string>();
    for (const tr of displayedAlbumTracks) {
      if (albumDrillTrackBatch.selectedSet.has(tr.id)) {
        ordered.push(tr);
        seen.add(tr.id);
      }
    }
    for (const tr of selectedAlbumTracks) {
      if (albumDrillTrackBatch.selectedSet.has(tr.id) && !seen.has(tr.id)) {
        ordered.push(tr);
        seen.add(tr.id);
      }
    }
    return ordered;
  }, [
    albumDrillTrackBatch.selectedCount,
    albumDrillTrackBatch.selectedSet,
    displayedAlbumTracks,
    selectedAlbumTracks,
  ]);

  const selectedAlbumDrillBytes = useMemo(
    () => selectedAlbumDrillTracks.reduce((acc, t) => acc + (t.sizeBytes || 0), 0),
    [selectedAlbumDrillTracks],
  );

  const deletableAlbumDrillTracks = useMemo(
    () => selectedAlbumDrillTracks.filter((t) => t.canDelete),
    [selectedAlbumDrillTracks],
  );

  const selectedFolderEntries = useMemo(
    () => folderEntries.filter((entry) => folderBatch.selectedSet.has(entry.objectId)),
    [folderEntries, folderBatch.selectedSet],
  );

  const selectedFolderMatchedTracks = useMemo(() => {
    const tracks: DapTrack[] = [];
    for (const entry of selectedFolderEntries) {
      if (!entry.isDir) {
        const matched = trackByObjectId.get(entry.objectId);
        if (matched) tracks.push(matched);
      }
    }
    return tracks;
  }, [selectedFolderEntries, trackByObjectId]);

  const folderSelectionSummaryText = useMemo(() => {
    if (selectedFolderEntries.length === 0) return '';
    let dirCount = 0;
    let fileCount = 0;
    let totalBytes = 0;
    for (const entry of selectedFolderEntries) {
      if (entry.isDir) {
        dirCount += 1;
      } else {
        fileCount += 1;
        totalBytes += entry.sizeBytes || 0;
      }
    }
    const parts: string[] = [];
    if (dirCount > 0) parts.push(`${dirCount} 个文件夹`);
    if (fileCount > 0) parts.push(`${fileCount} 个文件`);
    if (totalBytes > 0) parts.push(formatBytes(totalBytes));
    return parts.join(' · ');
  }, [selectedFolderEntries]);

  // Playback handlers using full album & queue APIs
  const handlePlayAlbum = async (album: DapAlbum, startTrackId?: string) => {
    if (!device) return;
    const key = startTrackId ? `track:${startTrackId}` : `album:${album.id}`;
    setStartingKey(key);
    try {
      if (
        isLanWifi &&
        !startTrackId &&
        !dapSnapshot.tracks.some((t) => t.albumId === album.id)
      ) {
        const cacheKey = `${device.deviceId}::${album.id}`;
        if (!lanAlbumTracksCache[cacheKey]?.length) {
          try {
            const loaded = await loadDapLanAlbumTracks(device.deviceId, album.id);
            if (Array.isArray(loaded) && loaded.length > 0) {
              setLanAlbumTracksCache((prev) => ({ ...prev, [cacheKey]: loaded }));
            }
          } catch (err) {
            if (handlePossibleLanPinError(err, device)) return;
          }
        }
      }
      await playDapAlbum(device.deviceId, album.id, startTrackId);
    } finally {
      setStartingKey(null);
    }
  };

  const handlePlayFromFilteredList = async (track: DapTrack) => {
    if (!device) return;
    setStartingKey(`track:${track.id}`);
    try {
      await playDapQueue(device.deviceId, filteredTrackIds, track.id);
    } finally {
      setStartingKey(null);
    }
  };

  const handlePlayFolderTrack = async (track: DapTrack) => {
    if (!device) return;
    setStartingKey(`track:${track.id}`);
    try {
      if (track.albumId) {
        await playDapAlbum(device.deviceId, track.albumId, track.id);
      } else {
        await playDapTrack(device.deviceId, track.id);
      }
    } finally {
      setStartingKey(null);
    }
  };

  // Non-destructive queue helpers (Next / Append without interrupting current track)
  const getAlbumQueueItems = useCallback(
    (album: DapAlbum): LocalTrack[] => {
      const fromSnapshot = dapSnapshot.tracks.filter((t) => t.albumId === album.id);
      const cacheKey = device ? `${device.deviceId}::${album.id}` : '';
      const source =
        fromSnapshot.length > 0
          ? fromSnapshot
          : cacheKey && lanAlbumTracksCache[cacheKey]
            ? lanAlbumTracksCache[cacheKey]
            : [];
      const tracks = [...source].sort(
        (a, b) =>
          resolveDapTrackDiscNo(a) - resolveDapTrackDiscNo(b) ||
          a.trackNo - b.trackNo ||
          a.fileName.localeCompare(b.fileName),
      );
      return tracks.map((t) =>
        dapTrackToQueueItem(t, album.coverPath ?? null, album.coverThumbPath ?? null),
      );
    },
    [dapSnapshot.tracks, device?.deviceId, lanAlbumTracksCache],
  );

  const handleQueueDapTracks = useCallback(
    (tracks: DapTrack[], mode: 'next' | 'append', coverOverride?: string | null) => {
      if (tracks.length === 0) return;
      const items = tracks.map((t) => {
        const parent = albumById.get(t.albumId);
        const cover =
          coverOverride !== undefined ? coverOverride : (parent?.coverPath ?? null);
        const coverThumb = parent?.coverThumbPath ?? null;
        return dapTrackToQueueItem(t, cover, coverThumb);
      });
      if (mode === 'next') {
        void playNextInQueue(items);
      } else {
        void appendTracksToQueue(items);
      }
    },
    [albumById, playNextInQueue, appendTracksToQueue],
  );

  const handleQueueDapAlbum = useCallback(
    (album: DapAlbum, mode: 'next' | 'append') => {
      const items = getAlbumQueueItems(album);
      if (items.length === 0) {
        pushToast({ tone: 'warning', title: '该专辑中暂无可入队曲目' });
        return;
      }
      if (mode === 'next') {
        void playNextInQueue(items);
      } else {
        void appendTracksToQueue(items);
      }
    },
    [getAlbumQueueItems, playNextInQueue, appendTracksToQueue, pushToast],
  );

  // Handlers
  const handleBindCustomFolder = async () => {
    const picked = await pickFolder('选择便携播放器 TF/SD 扩展卡或本地音乐根目录');
    if (picked) {
      await bindDapCustomFolder(picked);
    }
  };

  const handleTriggerEnrich = async () => {
    if (!device || triggeringEnrich) return;
    setTriggeringEnrich(true);
    try {
      await triggerDapEnrich(device.deviceId, true);
    } finally {
      setTriggeringEnrich(false);
    }
  };

  const handleCleanJunkFiles = async () => {
    if (!device || cleaningJunk) return;
    setCleaningJunk(true);
    setCancellingJunk(false);
    try {
      await cleanDapJunkFiles(device.deviceId);
    } finally {
      setCleaningJunk(false);
      setCancellingJunk(false);
    }
  };

  const handleCancelJunkCleanup = async () => {
    if (cancellingJunk) return;
    setCancellingJunk(true);
    try {
      await cancelDapJunkCleanup();
    } finally {
      setCancellingJunk(false);
    }
  };

  const handleSetDefaultStorage = async (storage: DapStorageInfo) => {
    if (storage.readOnly) {
      pushToast({ tone: 'warning', title: '该存储处于写保护状态，无法设为默认存储' });
      return;
    }
    const ok = await updateSettings({ dapTargetStorageId: storage.storageId }, { silent: true });
    if (ok) {
      pushToast({
        tone: 'success',
        title: `已将「${storage.name}」设为默认入库存储`,
      });
    }
  };

  const handleSaveTargetRoot = async () => {
    const cleaned = targetRootInput.trim().replace(/^[/\\]+|[/\\]+$/g, '') || 'Music';
    setTargetRootInput(cleaned);
    if (cleaned === (settings.dapTargetRootDir || 'Music')) return;
    setSavingTargetRoot(true);
    try {
      const ok = await updateSettings({ dapTargetRootDir: cleaned }, { silent: true });
      if (ok) {
        pushToast({
          tone: 'success',
          title: '默认入库根目录已更新',
          description: `新同步的音乐将写入 /${cleaned}`,
        });
      }
    } finally {
      setSavingTargetRoot(false);
    }
  };

  const handleDisconnectLan = async () => {
    if (!device || device.transport !== 'lanWifi' || disconnectingLan) return;
    setDisconnectingLan(true);
    try {
      await disconnectLanDap(device.deviceId);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '断开无线连接失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setDisconnectingLan(false);
    }
  };

  const handleSyncDapFavorites = async () => {
    if (!device || !isLanWifi || dapFavSyncing) return;
    try {
      await syncDapFavorites(device.deviceId);
    } catch (err) {
      handlePossibleLanPinError(err, device);
    }
  };

  const handleSyncDapJournal = async () => {
    if (!device || !isLanWifi || journalSyncing) return;
    try {
      await syncDapJournal(device.deviceId);
    } catch (err) {
      handlePossibleLanPinError(err, device);
    }
  };

  const handlePushHandoff = async () => {
    if (!device || !isLanWifi || handoffBusy || !currentPlayingTrackId) return;
    try {
      await pushHandoffToPlayer(device.deviceId);
    } catch (err) {
      handlePossibleLanPinError(err, device);
    }
  };

  const handlePullHandoff = async () => {
    if (!device || !isLanWifi || handoffBusy) return;
    try {
      await pullHandoffFromPlayer(device.deviceId);
    } catch (err) {
      handlePossibleLanPinError(err, device);
    }
  };

  const handleSelectDapDevice = async (targetDeviceId: string) => {
    if (!targetDeviceId) return;
    const matchedDev = dapSnapshot.availableDevices.find((d) => d.deviceId === targetDeviceId) || null;
    if (matchedDev?.transport === 'lanWifi') {
      setLanScanBusy(true);
      try {
        const snapshot = await tauriApi.dapSelectDevice(targetDeviceId);
        useAppStore.getState().handleDapLibraryUpdated(snapshot);
        void useAppStore.getState().refreshSettings();
        if (snapshot.device) {
          pushToast({
            tone: 'success',
            title: `已切换至 ${snapshot.device.name}`,
          });
        }
      } catch (err) {
        if (!handlePossibleLanPinError(err, matchedDev)) {
          pushToast({
            tone: 'error',
            title: '切换无线播放器失败',
            description: parseIpcError(err).message,
          });
        }
      } finally {
        setLanScanBusy(false);
      }
      return;
    }
    await selectDapDevice(targetDeviceId);
  };

  const handleScanDap = async (targetDeviceId?: string | null) => {
    const devId = targetDeviceId ?? null;
    const targetDev =
      (devId && device?.deviceId === devId ? device : null) ??
      (devId ? dapSnapshot.availableDevices.find((d) => d.deviceId === devId) ?? null : device);

    if (targetDev?.transport === 'lanWifi') {
      if (lanScanBusy || dapScanning) return;
      setLanScanBusy(true);
      try {
        const snapshot = await tauriApi.dapScanLibrary(targetDev.deviceId);
        setLanAlbumTracksCache({});
        setLanTracksHydratingProgress(null);
        lanAlbumTracksAttemptedRef.current.clear();
        useAppStore.getState().handleDapLibraryUpdated(snapshot);
        if (snapshot.device) {
          pushToast({
            tone: 'success',
            title: `已刷新 ${snapshot.device.name}`,
            description: `${snapshot.totalAlbums} 张专辑 · ${snapshot.totalTracks} 首曲目`,
          });
        }
      } catch (err) {
        if (!handlePossibleLanPinError(err, targetDev)) {
          pushToast({
            tone: 'error',
            title: '扫描无线播放器失败',
            description: parseIpcError(err).message,
          });
        }
      } finally {
        setLanScanBusy(false);
      }
      return;
    }
    await scanDapLibrary(devId);
  };

  const handleConnectDiscoveredLan = async (item: LanDiscoveredDap) => {
    setLanIpInput(item.ip);
    setLanPortInput(String(item.httpPort || 28920));
    setLanDeviceNameInput(item.deviceName);
    setLanSelectedDeviceId(item.deviceId);
    setLanError(null);

    const typedPin = lanPinInput.trim();
    if (!item.paired && typedPin.length !== 4) {
      setLanPinPromptHint(`请输入「${item.deviceName}」上的 4 位配对码`);
      window.requestAnimationFrame(() => {
        lanPinInputRef.current?.focus();
        lanPinInputRef.current?.select();
      });
      return;
    }

    if (typedPin.length === 4) {
      setLanPairing(true);
      setLanConnectingId(item.deviceId);
      setLanPinPromptHint(null);
      try {
        const snapshot = await pairLanDap({
          ip: item.ip,
          port: item.httpPort || 28920,
          pin: typedPin,
          deviceName: item.deviceName,
        });
        if (snapshot?.device?.connected) {
          lastLanEndpointRef.current = {
            ip: item.ip,
            port: item.httpPort || 28920,
            deviceName: snapshot.device.name || item.deviceName,
          };
          setLanPinInput('');
          setLanModalOpen(false);
        }
      } catch (err) {
        const parsed = parseIpcError(err);
        const pinErr = parsed.isLanPinRequired || /\b401\b/.test(parsed.message);
        setLanError(parsed.message);
        if (pinErr) {
          setLanPinInput('');
          setLanPinPromptHint(`「${item.deviceName}」配对码无效或已更新，请重新输入`);
          window.requestAnimationFrame(() => {
            lanPinInputRef.current?.focus();
          });
        }
      } finally {
        setLanPairing(false);
        setLanConnectingId(null);
      }
      return;
    }

    // Paired device with stored PIN: attempt direct reconnect first
    setLanConnectingId(item.deviceId);
    setLanPinPromptHint(null);
    try {
      const snapshot = await tauriApi.dapSelectDevice(item.deviceId);
      useAppStore.getState().handleDapLibraryUpdated(snapshot);
      void useAppStore.getState().refreshSettings();
      lastLanEndpointRef.current = {
        ip: item.ip,
        port: item.httpPort || 28920,
        deviceName: snapshot.device?.name || item.deviceName,
      };
      pushToast({
        tone: 'success',
        title: `已连接 ${snapshot.device?.name || item.deviceName}`,
      });
      setLanModalOpen(false);
    } catch (err) {
      const parsed = parseIpcError(err);
      const pinErr = parsed.isLanPinRequired || /\b401\b/.test(parsed.message);
      if (pinErr || item.requiresPin || parsed.code === 'NotFound') {
        setLanPinInput('');
        setLanPinPromptHint(`「${item.deviceName}」需要重新输入 4 位配对码`);
        setLanError(pinErr ? parsed.message : null);
        window.requestAnimationFrame(() => {
          lanPinInputRef.current?.focus();
        });
      } else {
        setLanError(parsed.message);
      }
    } finally {
      setLanConnectingId(null);
    }
  };

  const handleSubmitLanPair = async (e: React.FormEvent) => {
    e.preventDefault();
    if (lanPairing || lanConnectingId) return;
    const trimmedIp = lanIpInput.trim();
    const trimmedPin = lanPinInput.trim();
    const parsedPort = Number.parseInt(lanPortInput.trim() || '28920', 10);

    if (!trimmedIp) {
      setLanError('请输入播放器局域网 IP 地址');
      lanIpInputRef.current?.focus();
      return;
    }
    if (!Number.isFinite(parsedPort) || parsedPort < 1 || parsedPort > 65535) {
      setLanError('请输入有效端口（1–65535）');
      return;
    }
    if (trimmedPin.length !== 4) {
      setLanError('请输入 4 位配对码');
      lanPinInputRef.current?.focus();
      return;
    }

    setLanPairing(true);
    setLanError(null);
    try {
      const snapshot = await pairLanDap({
        ip: trimmedIp,
        port: parsedPort,
        pin: trimmedPin,
        deviceName: lanDeviceNameInput.trim() || null,
      });
      if (snapshot?.device?.connected) {
        lastLanEndpointRef.current = {
          ip: trimmedIp,
          port: parsedPort,
          deviceName: snapshot.device.name || lanDeviceNameInput.trim() || trimmedIp,
        };
        setLanPinInput('');
        setLanPinPromptHint(null);
        setLanModalOpen(false);
      }
    } catch (err) {
      const parsed = parseIpcError(err);
      const pinErr = parsed.isLanPinRequired || /\b401\b/.test(parsed.message);
      setLanError(parsed.message);
      if (pinErr) {
        setLanPinInput('');
        setLanPinPromptHint('配对码错误或已刷新，请重新输入 4 位配对码');
        window.requestAnimationFrame(() => {
          lanPinInputRef.current?.focus();
        });
      }
    } finally {
      setLanPairing(false);
    }
  };

  const syncPathsDirectForLan = async (
    localPaths: string[],
    overrideOpts?: { storageId?: string; targetRootDir?: string },
  ): Promise<boolean> => {
    if (!device || localPaths.length === 0) return false;
    setLanSyncBusy(true);
    try {
      const req: DapSyncRequest = {
        deviceId: device.deviceId,
        storageId: overrideOpts?.storageId ?? effectiveTargetStorageId,
        targetRootDir:
          overrideOpts?.targetRootDir !== undefined
            ? overrideOpts.targetRootDir
            : targetRootInput.trim() || 'Music',
        localAlbumId: null,
        localTrackIds: null,
        downloadTaskId: null,
        localPaths,
        destSubfolderName: null,
        overwriteExisting: false,
      };
      const res = await tauriApi.dapSyncToPlayer(req);
      useAppStore.getState().handleDapLibraryUpdated(res.snapshot);
      pushToast({
        tone: 'success',
        title: `已同步至 ${res.deviceName}`,
        description: `写入 ${res.filesCopied} 个文件（${formatBytes(res.bytesTransferred)}）`,
      });
      return true;
    } catch (err) {
      if (!handlePossibleLanPinError(err, device)) {
        pushToast({
          tone: 'error',
          title: `同步至${deviceLabel}失败`,
          description: parseIpcError(err).message,
        });
      }
      return false;
    } finally {
      setLanSyncBusy(false);
    }
  };

  const handleImportPcFolderToDap = async (overrideOpts?: {
    storageId?: string;
    targetRootDir?: string;
  }) => {
    setImportMenuOpen(false);
    const picked = await pickFolder(`选择要导入${deviceLabel}的本地专辑或音乐文件夹`);
    if (!picked) return;
    const synced = isLanWifi
      ? await syncPathsDirectForLan([picked], overrideOpts)
      : Boolean(
          await syncLocalPathsToDap([picked], {
            deviceId: device?.deviceId ?? null,
            storageId: overrideOpts?.storageId ?? effectiveTargetStorageId,
            targetRootDir:
              overrideOpts?.targetRootDir !== undefined
                ? overrideOpts.targetRootDir
                : targetRootInput.trim() || 'Music',
          }),
        );
    if (synced && subTab === 'folders' && device && browseStorageId) {
      void loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
    }
  };

  const handleImportPcFilesToDap = async (overrideOpts?: {
    storageId?: string;
    targetRootDir?: string;
  }) => {
    setImportMenuOpen(false);
    const files = await pickAudioFiles(`选择要导入${deviceLabel}的音频文件`);
    if (files.length === 0) return;
    const synced = isLanWifi
      ? await syncPathsDirectForLan(files, overrideOpts)
      : Boolean(
          await syncLocalPathsToDap(files, {
            deviceId: device?.deviceId ?? null,
            storageId: overrideOpts?.storageId ?? effectiveTargetStorageId,
            targetRootDir:
              overrideOpts?.targetRootDir !== undefined
                ? overrideOpts.targetRootDir
                : targetRootInput.trim() || 'Music',
          }),
        );
    if (synced && subTab === 'folders' && device && browseStorageId) {
      void loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
    }
  };

  const handleExportToLocal = async (objectIds: string[]) => {
    if (!device || objectIds.length === 0 || exportingBusy) return;
    setExportingBusy(true);
    try {
      await importDapItemsToLocal(device.deviceId, objectIds);
    } finally {
      setExportingBusy(false);
    }
  };

  const openEditTrackModal = (track: DapTrack) => {
    setEditingTrack(track);
    setTrackForm({
      newFileName: track.fileName,
      title: track.title,
      artist: track.artist,
      album: track.albumTitle,
      trackNo: track.trackNo > 0 ? String(track.trackNo) : '',
      discNo: track.discNo > 0 ? String(track.discNo) : '',
    });
  };

  const handleSubmitEditTrack = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingTrack || !device || savingTrack) return;
    const trimmedFile = trackForm.newFileName.trim();
    if (!trimmedFile) {
      pushToast({ tone: 'warning', title: '文件名不能为空' });
      return;
    }

    const parsedTrackNo = trackForm.trackNo.trim()
      ? Math.max(0, parseInt(trackForm.trackNo.trim(), 10) || 0)
      : null;
    const parsedDiscNo = trackForm.discNo.trim()
      ? Math.max(0, parseInt(trackForm.discNo.trim(), 10) || 0)
      : null;

    setSavingTrack(true);
    try {
      const res = await updateDapTrack({
        deviceId: device.deviceId,
        trackId: editingTrack.id,
        objectId: editingTrack.objectId,
        newFileName: trimmedFile !== editingTrack.fileName ? trimmedFile : null,
        title: trackForm.title.trim() || null,
        artist: trackForm.artist.trim() || null,
        album: trackForm.album.trim() || null,
        trackNo: parsedTrackNo,
        discNo: parsedDiscNo,
      });
      if (res) {
        setEditingTrack(null);
      }
    } finally {
      setSavingTrack(false);
    }
  };

  const openEditAlbumModal = (album: DapAlbum) => {
    setEditingAlbum(album);
    setAlbumForm({
      newFolderName: album.folderName,
      albumTitle: album.title,
      artist: album.artist,
      updateEmbeddedTags: true,
    });
  };

  const handleSubmitEditAlbum = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingAlbum || !device || savingAlbum) return;
    const trimmedFolder = albumForm.newFolderName.trim();
    if (!trimmedFolder) {
      pushToast({ tone: 'warning', title: '专辑文件夹名称不能为空' });
      return;
    }
    setSavingAlbum(true);
    try {
      const res = await updateDapAlbum({
        deviceId: device.deviceId,
        albumId: editingAlbum.id,
        folderObjectId: editingAlbum.folderObjectId,
        newFolderName: trimmedFolder !== editingAlbum.folderName ? trimmedFolder : null,
        albumTitle: albumForm.albumTitle.trim() || null,
        artist: albumForm.artist.trim() || null,
        updateEmbeddedTags: albumForm.updateEmbeddedTags,
      });
      if (res) {
        setEditingAlbum(null);
      }
    } finally {
      setSavingAlbum(false);
    }
  };

  const openDeleteAlbumConfirm = (album: DapAlbum) => {
    setDeleteConfirm({
      title: `删除专辑「${album.title}」`,
      objectIds: [album.folderObjectId],
      freedBytes: album.totalBytes,
      paths: [`${album.storageName}/${album.relativePath || album.folderName}`],
    });
  };

  const openDeleteTracksConfirm = (tracks: DapTrack[]) => {
    if (tracks.length === 0) return;
    const totalBytes = tracks.reduce((sum, t) => sum + (t.sizeBytes || 0), 0);
    setDeleteConfirm({
      title:
        tracks.length === 1
          ? `删除曲目「${tracks[0].title || tracks[0].fileName}」`
          : `批量删除已选的 ${tracks.length} 首曲目`,
      objectIds: tracks.map((t) => t.objectId),
      freedBytes: totalBytes,
      paths: tracks.map((t) => `${t.storageName}/${t.relativePath || t.fileName}`),
    });
  };

  const openDeleteFolderEntryConfirm = (entry: DapFolderEntry) => {
    const storageName =
      device?.storages.find((s) => s.storageId === entry.storageId)?.name || '播放器';
    setDeleteConfirm({
      title: entry.isDir ? `删除文件夹「${entry.name}」及其中内容` : `删除文件「${entry.name}」`,
      objectIds: [entry.objectId],
      freedBytes: entry.sizeBytes,
      paths: [`${storageName}/${entry.relativePath || entry.name}`],
      refreshFolderAfter: true,
    });
  };

  const handleRematchSingleDapAlbumCover = useCallback(
    async (album: DapAlbum) => {
      if (!device || rematchingDapAlbumIds[album.id]) return;
      setRematchingDapAlbumIds((prev) => ({ ...prev, [album.id]: true }));
      try {
        const res = await tauriApi.dapRematchAlbumCover(
          device.deviceId,
          album.id,
          true,
          false,
        );
        useAppStore.getState().handleLibraryCoverUpdated(res);
        if (res.coverPath || res.writtenToFolder) {
          pushToast({
            tone: 'success',
            title: `已更新《${album.title}》封面`,
            description: res.writtenToFolder
              ? `已写入${deviceLabel}专辑目录封面${
                  res.embeddedTracksUpdated > 0
                    ? `（同步内嵌 ${res.embeddedTracksUpdated} 首曲目）`
                    : ''
                }`
              : '已更新专辑封面',
          });
        } else {
          pushToast({
            tone: 'info',
            title: `《${album.title}》未匹配到新封面`,
            description: '已保留原封面，可在「更换封面」中手动选择',
          });
        }
      } catch (err) {
        if (!handlePossibleLanPinError(err, device)) {
          const parsed = parseIpcError(err);
          pushToast({
            tone: parsed.code === 'NotFound' ? 'info' : 'error',
            title:
              parsed.code === 'NotFound'
                ? `《${album.title}》未匹配到新封面`
                : '重新匹配封面失败',
            description: parsed.message,
          });
        }
      } finally {
        setRematchingDapAlbumIds((prev) => {
          const next = { ...prev };
          delete next[album.id];
          return next;
        });
      }
    },
    [device, deviceLabel, rematchingDapAlbumIds, pushToast, handlePossibleLanPinError],
  );

  const openDapAlbumContextMenu = (e: React.MouseEvent, album: DapAlbum) => {
    if (!device) return;
    e.preventDefault();
    e.stopPropagation();
    setContextMenu({
      x: e.clientX,
      y: e.clientY,
      items: [
        {
          label: '播放专辑',
          icon: <Play className="w-3.5 h-3.5" />,
          onClick: () => void handlePlayAlbum(album),
        },
        {
          label: '下一首播放',
          icon: <ListStart className="w-3.5 h-3.5" />,
          onClick: () => handleQueueDapAlbum(album, 'next'),
        },
        {
          label: '加入播放队列',
          icon: <ListPlus className="w-3.5 h-3.5" />,
          onClick: () => handleQueueDapAlbum(album, 'append'),
        },
        {
          label: '重新匹配封面',
          icon: <Crosshair className="w-3.5 h-3.5" />,
          dividerBefore: true,
          disabled: Boolean(rematchingDapAlbumIds[album.id]) || isTransferBusy,
          onClick: () => void handleRematchSingleDapAlbumCover(album),
        },
        {
          label: '更换封面',
          icon: <ImageIcon className="w-3.5 h-3.5" />,
          onClick: () =>
            setCoverTarget({ kind: 'dap', deviceId: device.deviceId, album }),
        },
        {
          label: '编辑信息 / 标签',
          icon: <Edit3 className="w-3.5 h-3.5" />,
          onClick: () => openEditAlbumModal(album),
        },
        {
          label: '导出到本地曲库',
          icon: <ArrowDownToLine className="w-3.5 h-3.5" />,
          disabled: exportingBusy,
          dividerBefore: true,
          onClick: () => void handleExportToLocal([album.folderObjectId]),
        },
        {
          label: '从播放器删除',
          icon: <Trash2 className="w-3.5 h-3.5" />,
          danger: true,
          dividerBefore: true,
          onClick: () => openDeleteAlbumConfirm(album),
        },
      ],
    });
  };

  const openDapTrackContextMenu = (
    e: React.MouseEvent,
    track: DapTrack,
    playAction: () => void,
  ) => {
    e.preventDefault();
    e.stopPropagation();
    const items: ContextMenuItem[] = [
      {
        label: '播放此曲',
        icon: <Play className="w-3.5 h-3.5" />,
        onClick: playAction,
      },
      {
        label: '下一首播放',
        icon: <ListStart className="w-3.5 h-3.5" />,
        onClick: () => handleQueueDapTracks([track], 'next'),
      },
      {
        label: '加入播放队列',
        icon: <ListPlus className="w-3.5 h-3.5" />,
        onClick: () => handleQueueDapTracks([track], 'append'),
      },
      {
        label: '编辑曲目 / 标签',
        icon: <Edit3 className="w-3.5 h-3.5" />,
        dividerBefore: true,
        onClick: () => openEditTrackModal(track),
      },
      {
        label: '导出到本地曲库',
        icon: <ArrowDownToLine className="w-3.5 h-3.5" />,
        disabled: exportingBusy,
        dividerBefore: true,
        onClick: () => void handleExportToLocal([track.objectId]),
      },
    ];
    if (track.canDelete) {
      items.push({
        label: '从播放器删除',
        icon: <Trash2 className="w-3.5 h-3.5" />,
        danger: true,
        dividerBefore: true,
        onClick: () => openDeleteTracksConfirm([track]),
      });
    }
    setContextMenu({ x: e.clientX, y: e.clientY, items });
  };

  const handleConfirmDelete = async () => {
    if (!deleteConfirm || !device || deleting) return;
    setDeleting(true);
    try {
      const res = await deleteDapItems({
        deviceId: device.deviceId,
        objectIds: deleteConfirm.objectIds,
      });
      if (res) {
        const remainingTrackIds = new Set(res.snapshot.tracks.map((t) => t.id));
        setTrackSelectedIds((prev) => prev.filter((id) => remainingTrackIds.has(id)));
        setAlbumDrillSelectedIds((prev) => prev.filter((id) => remainingTrackIds.has(id)));
        const remainingAlbumIds = new Set(res.snapshot.albums.map((a) => a.id));
        setAlbumSelectedIds((prev) => prev.filter((id) => remainingAlbumIds.has(id)));
        const deletedObjSet = new Set(deleteConfirm.objectIds);
        setFolderSelectedIds((prev) => prev.filter((id) => !deletedObjSet.has(id)));
        if (selectedAlbumId && !remainingAlbumIds.has(selectedAlbumId)) {
          handleBackToAlbums();
        }
        if (lastViewedAlbumId && !remainingAlbumIds.has(lastViewedAlbumId)) {
          setLastViewedAlbumId(null);
        }
        if (deleteConfirm.refreshFolderAfter && browseStorageId) {
          void loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
        }
        setDeleteConfirm(null);
      }
    } finally {
      setDeleting(false);
    }
  };

  const handleCreateFolder = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!device || !browseStorageId || creatingFolder) return;
    const trimmed = newFolderName.trim();
    if (!trimmed) return;
    setCreatingFolder(true);
    try {
      await tauriApi.dapCreateFolder(
        device.deviceId,
        browseStorageId,
        currentBreadcrumb.objectId,
        trimmed,
      );
      setNewFolderName('');
      setNewFolderModalOpen(false);
      pushToast({ tone: 'success', title: `已创建文件夹「${trimmed}」` });
      await loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '创建文件夹失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setCreatingFolder(false);
    }
  };

  const syncPct = dapSyncProgress
    ? Math.min(100, Math.max(0, Math.round(dapSyncProgress.progress)))
    : 0;
  const isSyncActive = Boolean(
    dapSyncProgress &&
      dapSyncProgress.stage !== 'Completed' &&
      dapSyncProgress.stage !== 'Failed',
  );
  const isBatchRunning = Boolean(dapBatchProgress?.running);
  const isScanningAny = dapScanning || lanScanBusy;
  const isTransferBusy = isSyncActive || isBatchRunning || lanSyncBusy;
  const batchProgressPct = dapBatchProgress
    ? Math.min(100, Math.max(0, Math.round(dapBatchProgress.progress)))
    : 0;
  const isBatchCancelRequested = Boolean(cancellingBatch || dapBatchProgress?.cancelled);

  useEffect(() => {
    if (!isTransferBusy && cancellingBatch) {
      setCancellingBatch(false);
    }
  }, [isTransferBusy, cancellingBatch]);

  const handleSafeCancelDapBatch = useCallback(async () => {
    if (cancellingBatch) return;
    setCancellingBatch(true);
    try {
      await cancelDapBatch();
    } catch {
      setCancellingBatch(false);
    }
  }, [cancellingBatch, cancelDapBatch]);

  const batchOperationTitle = useMemo(() => {
    if (!dapBatchProgress) return '';
    if (dapBatchProgress.message && dapBatchProgress.message.trim()) {
      return dapBatchProgress.message;
    }
    switch (dapBatchProgress.operation) {
      case 'syncToDap':
        return `正在批量同步至${deviceLabel}`;
      case 'importToLocal':
        return `正在从${deviceLabel}批量回导至电脑`;
      case 'batchTag':
        return `正在批量统一${deviceLabel}专辑艺人`;
      default:
        return `正在执行${deviceLabel}批量任务`;
    }
  }, [dapBatchProgress, deviceLabel]);

  const handleBatchImportToLocal = useCallback(
    async (objectIds: string[], opts?: { refreshFolderAfter?: boolean }) => {
      if (!device || objectIds.length === 0 || isTransferBusy || exportingBusy) return;
      const destDir = await pickFolder(`选择从${deviceLabel}回导至电脑的目标文件夹`);
      if (!destDir) return;
      setExportingBusy(true);
      try {
        const res = await batchImportDapItemsToLocal(device.deviceId, objectIds, destDir);
        if (res && opts?.refreshFolderAfter && browseStorageId) {
          void loadFolderContents(device.deviceId, browseStorageId, currentBreadcrumb.objectId);
        }
      } finally {
        setExportingBusy(false);
      }
    },
    [
      device,
      deviceLabel,
      isTransferBusy,
      exportingBusy,
      batchImportDapItemsToLocal,
      browseStorageId,
      currentBreadcrumb.objectId,
      loadFolderContents,
    ],
  );

  const handleBatchPlayTracks = useCallback(
    async (tracks: readonly DapTrack[], key: string) => {
      if (!device || tracks.length === 0) return;
      const ids = tracks.map((t) => t.id);
      setStartingKey(key);
      try {
        await playDapQueue(device.deviceId, ids, ids[0]);
      } finally {
        setStartingKey(null);
      }
    },
    [device, playDapQueue],
  );

  const handleBatchPlaySelectedAlbums = useCallback(async () => {
    if (!device || selectedDapAlbums.length === 0) return;
    const albumOrder = new Map<string, number>();
    selectedDapAlbums.forEach((a, idx) => albumOrder.set(a.id, idx));
    const orderedTracks = effectiveAllDapTracks
      .filter((t) => albumOrder.has(t.albumId))
      .sort((a, b) => {
        const ao = albumOrder.get(a.albumId) ?? 0;
        const bo = albumOrder.get(b.albumId) ?? 0;
        if (ao !== bo) return ao - bo;
        return (
          a.discNo - b.discNo ||
          a.trackNo - b.trackNo ||
          a.fileName.localeCompare(b.fileName)
        );
      });
    if (orderedTracks.length === 0) {
      pushToast({ tone: 'warning', title: '所选专辑中暂无可播放曲目' });
      return;
    }
    await handleBatchPlayTracks(orderedTracks, 'batch:albums');
  }, [device, selectedDapAlbums, effectiveAllDapTracks, pushToast, handleBatchPlayTracks]);

  const openBatchArtistModal = useCallback(() => {
    if (selectedDapAlbums.length === 0) return;
    setBatchArtistInput(
      selectedAlbumsCandidateArtists.length === 1 ? selectedAlbumsCandidateArtists[0] : '',
    );
    setBatchArtistUpdateEmbedded(true);
    setBatchArtistModalOpen(true);
  }, [selectedDapAlbums.length, selectedAlbumsCandidateArtists]);

  const handleSubmitBatchArtist = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!device || selectedDapAlbums.length === 0 || savingBatchArtist || isTransferBusy) return;
    const trimmed = batchArtistInput.trim();
    setSavingBatchArtist(true);
    try {
      const res = await batchUpdateDapAlbumsArtist({
        deviceId: device.deviceId,
        albumIds: selectedDapAlbums.map((a) => a.id),
        artist: trimmed || null,
        updateEmbeddedTags: batchArtistUpdateEmbedded,
      });
      if (res) {
        setBatchArtistModalOpen(false);
      }
    } finally {
      setSavingBatchArtist(false);
    }
  };

  const openDeleteAlbumsBatchConfirm = useCallback((albums: readonly DapAlbum[]) => {
    if (albums.length === 0) return;
    const totalTracks = albums.reduce((sum, a) => sum + (a.trackCount || 0), 0);
    const totalBytes = albums.reduce((sum, a) => sum + (a.totalBytes || 0), 0);
    const folderIds = Array.from(
      new Set(
        albums
          .map((a) => a.folderObjectId)
          .filter((id): id is string => Boolean(id)),
      ),
    );
    if (folderIds.length === 0) return;
    setDeleteConfirm({
      title:
        albums.length === 1
          ? `删除专辑「${albums[0].title}」`
          : `批量从播放器删除 ${albums.length} 张专辑`,
      trackCount: totalTracks,
      objectIds: folderIds,
      freedBytes: totalBytes,
      paths: albums.map((a) => `${a.storageName}/${a.relativePath || a.folderName}`),
    });
  }, []);

  const openDeleteFolderEntriesBatchConfirm = useCallback(
    (entries: readonly DapFolderEntry[]) => {
      if (entries.length === 0) return;
      const storageName =
        device?.storages.find((s) => s.storageId === browseStorageId)?.name || '播放器';
      const totalBytes = entries.reduce((sum, e) => sum + (e.sizeBytes || 0), 0);
      setDeleteConfirm({
        title:
          entries.length === 1
            ? entries[0].isDir
              ? `删除文件夹「${entries[0].name}」及其中内容`
              : `删除文件「${entries[0].name}」`
            : `批量删除已选的 ${entries.length} 个条目`,
        objectIds: entries.map((e) => e.objectId),
        freedBytes: totalBytes,
        paths: entries.map((e) => `${storageName}/${e.relativePath || e.name}`),
        refreshFolderAfter: true,
      });
    },
    [device, browseStorageId],
  );

  const albumBatchActions = useMemo<BatchActionItem[]>(
    () => [
      {
        key: 'play',
        label: '批量播放',
        icon: Play,
        tone: 'primary',
        loading: startingKey === 'batch:albums',
        disabled: selectedAlbumsTrackCount === 0 || startingKey === 'batch:albums',
        onClick: () => void handleBatchPlaySelectedAlbums(),
      },
      {
        key: 'importToLocal',
        label: '批量回导至电脑',
        icon: ArrowDownToLine,
        loading: exportingBusy,
        disabled: isTransferBusy || exportingBusy || selectedFolderObjectIds.length === 0,
        onClick: () => void handleBatchImportToLocal(selectedFolderObjectIds),
      },
      {
        key: 'rematchCovers',
        label: '重新匹配封面',
        icon: Crosshair,
        disabled: dapScanning || isTransferBusy || selectedDapAlbums.length === 0,
        onClick: () => setDapCoverRematchOpen(true),
      },
      {
        key: 'unifyArtist',
        label: '批量统一艺人',
        icon: Edit3,
        disabled: isTransferBusy || savingBatchArtist || selectedDapAlbums.length === 0,
        onClick: openBatchArtistModal,
      },
      {
        key: 'delete',
        label: '批量从播放器删除',
        icon: Trash2,
        tone: 'danger',
        disabled: isTransferBusy || deleting || selectedFolderObjectIds.length === 0,
        onClick: () => openDeleteAlbumsBatchConfirm(selectedDapAlbums),
      },
    ],
    [
      startingKey,
      selectedAlbumsTrackCount,
      handleBatchPlaySelectedAlbums,
      exportingBusy,
      isTransferBusy,
      selectedFolderObjectIds,
      handleBatchImportToLocal,
      dapScanning,
      savingBatchArtist,
      selectedDapAlbums,
      openBatchArtistModal,
      deleting,
      openDeleteAlbumsBatchConfirm,
    ],
  );

  const trackBatchActions = useMemo<BatchActionItem[]>(
    () => [
      {
        key: 'play',
        label: '播放所选',
        icon: Play,
        tone: 'primary',
        loading: startingKey === 'batch:tracks',
        disabled: selectedTracksList.length === 0 || startingKey === 'batch:tracks',
        onClick: () => void handleBatchPlayTracks(selectedTracksList, 'batch:tracks'),
      },
      {
        key: 'playNext',
        label: '下一首播放',
        icon: ListStart,
        disabled: selectedTracksList.length === 0,
        onClick: () => handleQueueDapTracks(selectedTracksList, 'next'),
      },
      {
        key: 'appendQueue',
        label: '加入队列',
        icon: ListPlus,
        disabled: selectedTracksList.length === 0,
        onClick: () => handleQueueDapTracks(selectedTracksList, 'append'),
      },
      {
        key: 'importToLocal',
        label: '回导至电脑',
        icon: ArrowDownToLine,
        loading: exportingBusy,
        disabled: isTransferBusy || exportingBusy || selectedTracksList.length === 0,
        onClick: () =>
          void handleBatchImportToLocal(selectedTracksList.map((t) => t.objectId)),
      },
      {
        key: 'delete',
        label: '批量删除',
        icon: Trash2,
        tone: 'danger',
        disabled: isTransferBusy || deleting || deletableSelectedTracks.length === 0,
        onClick: () => openDeleteTracksConfirm(deletableSelectedTracks),
      },
    ],
    [
      startingKey,
      selectedTracksList,
      handleBatchPlayTracks,
      handleQueueDapTracks,
      exportingBusy,
      isTransferBusy,
      handleBatchImportToLocal,
      deleting,
      deletableSelectedTracks,
    ],
  );

  const albumDrillBatchActions = useMemo<BatchActionItem[]>(
    () => [
      {
        key: 'play',
        label: '播放所选',
        icon: Play,
        tone: 'primary',
        loading: startingKey === 'batch:albumTracks',
        disabled:
          selectedAlbumDrillTracks.length === 0 || startingKey === 'batch:albumTracks',
        onClick: () =>
          void handleBatchPlayTracks(selectedAlbumDrillTracks, 'batch:albumTracks'),
      },
      {
        key: 'playNext',
        label: '下一首播放',
        icon: ListStart,
        disabled: selectedAlbumDrillTracks.length === 0,
        onClick: () =>
          handleQueueDapTracks(
            selectedAlbumDrillTracks,
            'next',
            selectedAlbum?.coverPath ?? null,
          ),
      },
      {
        key: 'appendQueue',
        label: '加入队列',
        icon: ListPlus,
        disabled: selectedAlbumDrillTracks.length === 0,
        onClick: () =>
          handleQueueDapTracks(
            selectedAlbumDrillTracks,
            'append',
            selectedAlbum?.coverPath ?? null,
          ),
      },
      {
        key: 'importToLocal',
        label: '回导至电脑',
        icon: ArrowDownToLine,
        loading: exportingBusy,
        disabled: isTransferBusy || exportingBusy || selectedAlbumDrillTracks.length === 0,
        onClick: () =>
          void handleBatchImportToLocal(selectedAlbumDrillTracks.map((t) => t.objectId)),
      },
      {
        key: 'delete',
        label: '批量删除',
        icon: Trash2,
        tone: 'danger',
        disabled: isTransferBusy || deleting || deletableAlbumDrillTracks.length === 0,
        onClick: () => openDeleteTracksConfirm(deletableAlbumDrillTracks),
      },
    ],
    [
      startingKey,
      selectedAlbumDrillTracks,
      handleBatchPlayTracks,
      handleQueueDapTracks,
      selectedAlbum?.coverPath,
      exportingBusy,
      isTransferBusy,
      handleBatchImportToLocal,
      deleting,
      deletableAlbumDrillTracks,
    ],
  );

  const folderBatchActions = useMemo<BatchActionItem[]>(() => {
    const actions: BatchActionItem[] = [];
    if (selectedFolderMatchedTracks.length > 0) {
      actions.push({
        key: 'play',
        label: '播放所选',
        icon: Play,
        tone: 'primary',
        loading: startingKey === 'batch:folderTracks',
        disabled: startingKey === 'batch:folderTracks',
        onClick: () =>
          void handleBatchPlayTracks(selectedFolderMatchedTracks, 'batch:folderTracks'),
      });
    }
    actions.push(
      {
        key: 'importToLocal',
        label: '批量回导至电脑',
        icon: ArrowDownToLine,
        tone: selectedFolderMatchedTracks.length === 0 ? 'primary' : 'default',
        loading: exportingBusy,
        disabled: isTransferBusy || exportingBusy || selectedFolderEntries.length === 0,
        onClick: () =>
          void handleBatchImportToLocal(
            selectedFolderEntries.map((e) => e.objectId),
            { refreshFolderAfter: true },
          ),
      },
      {
        key: 'delete',
        label: '批量删除所选条目',
        icon: Trash2,
        tone: 'danger',
        disabled: isTransferBusy || deleting || selectedFolderEntries.length === 0,
        onClick: () => openDeleteFolderEntriesBatchConfirm(selectedFolderEntries),
      },
    );
    return actions;
  }, [
    selectedFolderMatchedTracks,
    startingKey,
    handleBatchPlayTracks,
    exportingBusy,
    isTransferBusy,
    selectedFolderEntries,
    handleBatchImportToLocal,
    deleting,
    openDeleteFolderEntriesBatchConfirm,
  ]);

  const isEnriching = Boolean(dapEnrichProgress?.running || dapSnapshot.enriching);
  const enrichDone = dapEnrichProgress?.running
    ? dapEnrichProgress.done
    : (dapSnapshot.enrichDone ?? 0);
  const enrichTotal = dapEnrichProgress?.running
    ? dapEnrichProgress.total
    : (dapSnapshot.enrichTotal ?? 0);
  const hiddenJunkCount = dapSnapshot.hiddenJunkCount ?? 0;
  const hiddenJunkBytes = dapSnapshot.hiddenJunkBytes ?? 0;
  const maintenanceAttentionCount = isConnected ? hiddenJunkCount + missingCoverCount : 0;
  const maintenanceBadgeTitle = useMemo(() => {
    const parts: string[] = [];
    if (missingCoverCount > 0) parts.push(`${missingCoverCount} 张专辑缺失封面`);
    if (hiddenJunkCount > 0) {
      parts.push(`${hiddenJunkCount} 个系统残留文件（${formatBytes(hiddenJunkBytes)}）`);
    }
    return parts.join('，');
  }, [missingCoverCount, hiddenJunkCount, hiddenJunkBytes]);
  const isJunkCleaning = Boolean(dapJunkProgress?.running || cleaningJunk);
  const junkDone = dapJunkProgress?.done ?? 0;
  const junkTotal = dapJunkProgress?.total ?? 0;
  const junkProgressPct = dapJunkProgress
    ? Math.min(100, Math.max(0, Math.round(dapJunkProgress.progress)))
    : 0;
  const junkCancelled = Boolean(dapJunkProgress?.cancelled);
  const isInLevel2Album = Boolean(isConnected && device && subTab === 'albums' && selectedAlbum);
  const selectedAlbumSpecText = useMemo(
    () =>
      selectedAlbum
        ? formatAudioSpec(
            selectedAlbum.sampleRate,
            selectedAlbum.bitDepth,
            selectedAlbum.formatBadge,
            selectedAlbum.bitrateKbps,
          )
        : '',
    [selectedAlbum],
  );
  const selectedAlbumEditionTag = useMemo(
    () =>
      selectedAlbum
        ? extractAlbumEditionTag(
            selectedAlbum.title,
            selectedAlbum.folderName || selectedAlbum.relativePath,
            `${selectedAlbum.formatBadge || ''} ${selectedAlbumSpecText}`,
          )
        : null,
    [selectedAlbum, selectedAlbumSpecText],
  );
  const activeStorageFilter = useMemo(
    () =>
      storageFilterId && device
        ? device.storages.find((st) => st.storageId === storageFilterId) || null
        : null,
    [device, storageFilterId],
  );
  const virtualScrollKey = `${device?.deviceId ?? ''}-${subTab}-${formatFilter}-${storageFilterId ?? ''}-${sortKey}-${sortDir}-${deferredQuery}`;
  const showAlphaRail =
    isConnected &&
    Boolean(device) &&
    subTab === 'albums' &&
    !selectedAlbum &&
    filteredAlbums.length >= 12;
  const hasActiveBatchBar =
    albumBatch.selectedCount > 0 ||
    trackBatch.selectedCount > 0 ||
    albumDrillTrackBatch.selectedCount > 0 ||
    folderBatch.selectedCount > 0;

  return (
    <div ref={pageRootRef} className="min-h-full flex flex-col">
      {/* Sticky Header */}
      <header className="sticky top-0 z-20 bg-[#0C0D10]/[0.97] border-b border-white/[0.07] px-6 py-4 space-y-3.5">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <div className="min-w-0">
            <div className="flex items-center gap-2.5 flex-wrap">
              <Smartphone
                className={`w-4 h-4 shrink-0 ${
                  isConnected ? 'text-emerald-400' : 'text-[#636978]'
                }`}
              />

              <h2
                title={isConnected && device ? device.name : '随身播放器'}
                className="text-[18px] font-semibold text-[#ECEEF2] tracking-tight truncate max-w-[360px]"
              >
                {isConnected && device ? device.name : '随身播放器'}
              </h2>

              {isConnected && device ? (
                <span className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded text-[11px] font-medium bg-emerald-500/15 text-emerald-300">
                  <span className="w-1.5 h-1.5 rounded-full bg-emerald-400 shrink-0" />
                  <span>已连接</span>
                  <span className="text-emerald-300/60">·</span>
                  <span className="font-mono">{getTransportShortLabel(device.transport)}</span>
                </span>
              ) : (
                <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-white/[0.05] text-[#9BA1AE]">
                  未连接
                </span>
              )}

              {dapSnapshot.availableDevices.length > 1 && (
                <select
                  value={device?.deviceId || ''}
                  onChange={(e) => {
                    if (e.target.value) void handleSelectDapDevice(e.target.value);
                  }}
                  aria-label="切换播放器设备"
                  className="px-2.5 py-1 rounded-lg bg-[#161920] border border-white/[0.09] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2]"
                >
                  {dapSnapshot.availableDevices.map((dev) => (
                    <option key={dev.deviceId} value={dev.deviceId}>
                      {dev.name} · {getTransportShortLabel(dev.transport)}
                    </option>
                  ))}
                </select>
              )}
            </div>

            {isConnected && device && (
              <p className="text-[12px] text-[#9BA1AE] mt-1 font-mono tabular-nums">
                <span className={isLanWifi ? 'text-emerald-300' : undefined}>
                  {getTransportShortLabel(device.transport)}
                  {isLanWifi && activeLanEndpoint
                    ? ` · ${activeLanEndpoint.ip}:${activeLanEndpoint.port}`
                    : ''}
                </span>
                <span className="text-[#636978]"> · </span>
                <span>
                  {dapSnapshot.totalAlbums} 张专辑 · {dapSnapshot.totalTracks} 首曲目 ·{' '}
                  {formatBytes(dapSnapshot.totalMusicBytes)}
                </span>
                {dapSnapshot.scannedAt > 0 && (
                  <span className="text-[#636978]">
                    {` · 上次扫描 ${formatRelativeTime(dapSnapshot.scannedAt)}`}
                  </span>
                )}
              </p>
            )}
          </div>

          {/* Header Actions */}
          <div className="flex items-center gap-2 flex-wrap">
            {isConnected && device && isEnriching && (
              <div
                title={dapEnrichProgress?.currentItem || '后台解析封面与音频规格'}
                className="px-2.5 py-1.5 rounded-lg bg-[#D4A853]/12 text-[#D4A853] text-[12px] font-mono tabular-nums inline-flex items-center gap-1.5"
              >
                <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                <span>
                  解析封面与码率 {enrichDone}/{enrichTotal > 0 ? enrichTotal : '...'}
                </span>
              </div>
            )}

            {isConnected && device && (
              <div className="relative">
                <button
                  type="button"
                  onClick={() => {
                    setMaintenanceOpen(false);
                    setHandoffMenuOpen(false);
                    setImportMenuOpen((v) => !v);
                  }}
                  disabled={isTransferBusy}
                  className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <Upload className="w-3.5 h-3.5" />
                  <span>导入音乐</span>
                </button>

                {importMenuOpen && (
                  <>
                    <div
                      className="fixed inset-0 z-20"
                      onClick={() => setImportMenuOpen(false)}
                    />
                    <div className="absolute right-0 top-10 z-30 w-56 rounded-lg bg-[#161920] border border-white/[0.1] shadow-2xl py-1">
                      <button
                        type="button"
                        onClick={() => void handleImportPcFolderToDap()}
                        className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5"
                      >
                        <FolderOpen className="w-4 h-4 text-[#D4A853] shrink-0" />
                        <div>
                          <p className="font-medium">选择专辑文件夹</p>
                          <p className="text-[11px] text-[#636978]">连同封面与 CUE 导入</p>
                        </div>
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleImportPcFilesToDap()}
                        className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5"
                      >
                        <FileAudio className="w-4 h-4 text-[#D4A853] shrink-0" />
                        <div>
                          <p className="font-medium">选择多个音频文件</p>
                          <p className="text-[11px] text-[#636978]">FLAC / WAV / DSF / DFF</p>
                        </div>
                      </button>
                    </div>
                  </>
                )}
              </div>
            )}

            {isConnected && device && (
              <button
                type="button"
                onClick={() => {
                  setImportMenuOpen(false);
                  setHandoffMenuOpen(false);
                  setMaintenanceOpen(false);
                  setDiffSyncOpen(true);
                }}
                disabled={isTransferBusy}
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <GitCompare className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>差异同步</span>
              </button>
            )}

            {isConnected && device && isLanWifi && (
              <button
                type="button"
                onClick={() => {
                  setImportMenuOpen(false);
                  setHandoffMenuOpen(false);
                  setMaintenanceOpen(false);
                  void handleSyncDapFavorites();
                }}
                disabled={dapFavSyncing || isTransferBusy}
                title="双向同步桌面端与无线播放器收藏"
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                {dapFavSyncing ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                ) : (
                  <Heart className="w-3.5 h-3.5 text-[#D4A853]" />
                )}
                <span>{dapFavSyncing ? '同步中...' : '同步收藏'}</span>
              </button>
            )}

            {isConnected && device && isLanWifi && (
              <button
                type="button"
                onClick={() => {
                  setImportMenuOpen(false);
                  setHandoffMenuOpen(false);
                  setMaintenanceOpen(false);
                  setRemoteDrawerOpen(true);
                }}
                title="无线遥控播放器进度、切歌与队列"
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                  remoteDrawerOpen
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border-white/[0.08]'
                }`}
              >
                <Radio className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>无线遥控</span>
              </button>
            )}

            {isConnected && device && isLanWifi && (
              <div className="relative">
                <button
                  type="button"
                  onClick={() => {
                    setImportMenuOpen(false);
                    setMaintenanceOpen(false);
                    setHandoffMenuOpen((v) => !v);
                  }}
                  disabled={handoffBusy}
                  aria-haspopup="menu"
                  aria-expanded={handoffMenuOpen}
                  title="桌面端与无线播放器接力续播及日志同步"
                  className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 ${
                    handoffMenuOpen
                      ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                      : 'bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border-white/[0.08]'
                  }`}
                >
                  {handoffBusy || journalSyncing ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <ArrowLeftRight className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span>播放接力</span>
                </button>

                {handoffMenuOpen && (
                  <>
                    <div
                      className="fixed inset-0 z-20"
                      onClick={() => setHandoffMenuOpen(false)}
                    />
                    <div
                      role="menu"
                      className="absolute right-0 top-10 z-30 w-56 rounded-xl bg-[#161920] border border-white/[0.09] shadow-popover py-1.5"
                    >
                      <button
                        type="button"
                        role="menuitem"
                        disabled={!currentPlayingTrackId || handoffBusy}
                        onClick={() => {
                          setHandoffMenuOpen(false);
                          void handlePushHandoff();
                        }}
                        className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                      >
                        <ArrowUpRight className="w-4 h-4 text-[#D4A853] shrink-0" />
                        <div className="min-w-0">
                          <p className="font-medium truncate">推送至播放器续播</p>
                          <p className="text-[11px] text-[#636978] truncate">
                            {currentPlayingTrackId
                              ? '将当前曲目与进度交由播放器'
                              : '桌面端当前未在播放'}
                          </p>
                        </div>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        disabled={handoffBusy}
                        onClick={() => {
                          setHandoffMenuOpen(false);
                          void handlePullHandoff();
                        }}
                        className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors disabled:opacity-40"
                      >
                        <ArrowDownLeft className="w-4 h-4 text-[#9BA1AE] shrink-0" />
                        <div className="min-w-0">
                          <p className="font-medium truncate">拉取播放器当前播放</p>
                          <p className="text-[11px] text-[#636978] truncate">
                            将播放器曲目接回桌面端续播
                          </p>
                        </div>
                      </button>

                      <div className="my-1 border-t border-white/[0.07]" />

                      <button
                        type="button"
                        role="menuitem"
                        disabled={journalSyncing || isTransferBusy}
                        onClick={() => {
                          setHandoffMenuOpen(false);
                          void handleSyncDapJournal();
                        }}
                        className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
                      >
                        {journalSyncing ? (
                          <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                        ) : (
                          <RefreshCw className="w-4 h-4 text-[#D4A853] shrink-0" />
                        )}
                        <div className="min-w-0">
                          <p className="font-medium truncate">
                            {journalSyncing ? '同步典藏日志中...' : '双向同步典藏日志'}
                          </p>
                          <p className="text-[11px] text-[#636978] truncate">
                            合并收藏、歌单、播放与歌词偏移
                          </p>
                        </div>
                      </button>
                    </div>
                  </>
                )}
              </div>
            )}

            <div className="relative">
              <button
                type="button"
                onClick={() => {
                  setImportMenuOpen(false);
                  setHandoffMenuOpen(false);
                  setMaintenanceOpen((v) => !v);
                }}
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                  maintenanceOpen
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border-white/[0.08]'
                }`}
              >
                <Wrench className="w-3.5 h-3.5 text-[#9BA1AE]" />
                <span>维护工具</span>
                {maintenanceAttentionCount > 0 && (
                  <span
                    title={maintenanceBadgeTitle}
                    className="px-1.5 py-0.5 rounded text-[11px] font-mono tabular-nums bg-amber-500/20 text-amber-300"
                  >
                    {maintenanceAttentionCount}
                  </span>
                )}
              </button>

              <DapMaintenancePopover
                open={maintenanceOpen}
                onClose={() => setMaintenanceOpen(false)}
                isConnected={isConnected}
                deviceLabel={deviceLabel}
                targetRootInput={targetRootInput}
                onTargetRootInputChange={setTargetRootInput}
                onSaveTargetRoot={handleSaveTargetRoot}
                savingTargetRoot={savingTargetRoot}
                customRoots={customRoots}
                dapLoading={dapLoading}
                onBindCustomFolder={handleBindCustomFolder}
                onUnbindCustomFolder={unbindDapCustomFolder}
                isEnriching={isEnriching}
                enrichDone={enrichDone}
                enrichTotal={enrichTotal}
                triggeringEnrich={triggeringEnrich}
                onTriggerEnrich={handleTriggerEnrich}
                hiddenJunkCount={hiddenJunkCount}
                hiddenJunkBytes={hiddenJunkBytes}
                cleaningJunk={cleaningJunk}
                junkRunning={Boolean(dapJunkProgress?.running)}
                onCleanJunkFiles={handleCleanJunkFiles}
                onCancelJunkCleanup={handleCancelJunkCleanup}
                missingCoverCount={missingCoverCount}
                dedupDisabled={dapScanning || isTransferBusy || dapSnapshot.totalTracks === 0}
                coverRematchDisabled={
                  dapScanning || isTransferBusy || dapSnapshot.totalAlbums === 0
                }
                onOpenDedup={() => {
                  setMaintenanceOpen(false);
                  setDapDedupOpen(true);
                }}
                onOpenCoverRematch={() => {
                  setMaintenanceOpen(false);
                  setDapCoverRematchOpen(true);
                }}
              />
            </div>

            {isConnected && device && (
              isLanWifi ? (
                <button
                  type="button"
                  onClick={() => void handleDisconnectLan()}
                  disabled={disconnectingLan || isTransferBusy}
                  className="px-3 py-1.5 rounded-lg bg-rose-500/10 hover:bg-rose-500/20 text-rose-300 border border-rose-500/25 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  {disconnectingLan ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  ) : (
                    <WifiOff className="w-3.5 h-3.5" />
                  )}
                  <span>断开无线</span>
                </button>
              ) : (
                <button
                  type="button"
                  onClick={() => openLanModal()}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                >
                  <Wifi className="w-3.5 h-3.5 text-emerald-400" />
                  <span>无线连接</span>
                </button>
              )
            )}

            <button
              type="button"
              onClick={() => void handleScanDap(device?.deviceId ?? null)}
              disabled={isScanningAny}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 text-[#D4A853] ${isScanningAny ? 'animate-spin' : ''}`}
              />
              <span>{isScanningAny ? '扫描中...' : '重新扫描'}</span>
            </button>
          </div>
        </div>

        {/* USB Mode / Conflict Diagnostic Alert Banner */}
        {dapSnapshot.usbDiagnostic && (
          <div className="rounded-xl px-4 py-3 bg-amber-500/[0.09] border border-amber-400/35 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
            <div className="flex items-start gap-3 min-w-0">
              <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0 mt-0.5" />
              <div className="min-w-0 space-y-0.5">
                <p className="text-[13px] font-semibold text-amber-200 leading-snug">
                  {dapSnapshot.usbDiagnostic.title}
                </p>
                <p className="text-[12px] text-amber-100/80 leading-relaxed">
                  {dapSnapshot.usbDiagnostic.detail}
                </p>
              </div>
            </div>
            <button
              type="button"
              onClick={() => void fixDapUsbConflict()}
              disabled={dapScanning}
              className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 shrink-0 transition-colors disabled:opacity-50 self-start sm:self-center"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${dapScanning ? 'animate-spin' : ''}`} />
              <span>修复并重新检测</span>
            </button>
          </div>
        )}

        {/* Live Batch Operation Progress Banner (with Safe WPD Mid-Job Stop) */}
        {isBatchRunning && dapBatchProgress && (
          <div className="rounded-xl px-4 py-3 bg-[#121419] border border-[#D4A853]/35 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                <span className="font-medium text-[#ECEEF2] truncate">
                  {isBatchCancelRequested
                    ? '正在等待当前单文件完整传输后安全停止...'
                    : batchOperationTitle}
                </span>
                {dapBatchProgress.currentItem && (
                  <span className="text-[#9BA1AE] font-mono text-[11px] truncate max-w-[320px]">
                    · {dapBatchProgress.currentItem}
                  </span>
                )}
              </div>

              <div className="flex items-center gap-3 font-mono tabular-nums text-[12px] shrink-0">
                {dapBatchProgress.itemsTotal > 0 && (
                  <span className="text-[#ECEEF2]">
                    {dapBatchProgress.itemsDone} / {dapBatchProgress.itemsTotal} 项
                  </span>
                )}
                {dapBatchProgress.bytesDone > 0 && (
                  <span className="text-[#9BA1AE]">
                    {formatBytes(dapBatchProgress.bytesDone)}
                    {dapBatchProgress.bytesTotal > 0
                      ? ` / ${formatBytes(dapBatchProgress.bytesTotal)}`
                      : ''}
                  </span>
                )}
                <span className="text-[#ECEEF2] font-medium">{batchProgressPct}%</span>
                <button
                  type="button"
                  onClick={() => void handleSafeCancelDapBatch()}
                  disabled={isBatchCancelRequested}
                  title="当前单个文件完整传完后立即安全停止，保护 MTP 通道"
                  className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/22 border border-rose-500/30 text-rose-300 font-sans text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  <Square className="w-3 h-3 fill-current" />
                  <span>{isBatchCancelRequested ? '正在安全停止...' : '安全停止'}</span>
                </button>
              </div>
            </div>

            <div className="h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
              <div
                className="h-full rounded-full bg-[#D4A853] transition-all duration-300"
                style={{ width: `${Math.max(4, batchProgressPct)}%` }}
              />
            </div>
          </div>
        )}

        {/* Live Sync Progress Banner */}
        {dapSyncProgress && (
          <div
            className={`rounded-xl px-4 py-3 border space-y-2 ${
              dapSyncProgress.stage === 'Failed'
                ? 'bg-rose-500/[0.08] border-rose-500/30'
                : dapSyncProgress.stage === 'Completed'
                  ? 'bg-emerald-500/[0.08] border-emerald-500/30'
                  : 'bg-[#121419] border-[#D4A853]/35'
            }`}
          >
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                {dapSyncProgress.stage === 'Completed' ? (
                  <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0" />
                ) : dapSyncProgress.stage === 'Failed' ? (
                  <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0" />
                ) : (
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                )}
                <span className="font-medium text-[#ECEEF2] truncate">
                  {dapSyncProgress.title || `正在同步至${deviceLabel}`}
                </span>
                {dapSyncProgress.currentFile && (
                  <span className="text-[#9BA1AE] font-mono text-[11px] truncate max-w-[320px]">
                    · {dapSyncProgress.currentFile}
                  </span>
                )}
              </div>

              <div className="flex items-center gap-3 font-mono tabular-nums text-[12px] shrink-0">
                {dapSyncProgress.filesTotal > 0 && (
                  <span className="text-[#ECEEF2]">
                    {dapSyncProgress.filesDone} / {dapSyncProgress.filesTotal} 文件
                  </span>
                )}
                {dapSyncProgress.bytesTotal > 0 && (
                  <span className="text-[#9BA1AE]">
                    {formatBytes(dapSyncProgress.bytesTransferred)} /{' '}
                    {formatBytes(dapSyncProgress.bytesTotal)}
                  </span>
                )}
                {dapSyncProgress.speedBytesPerSec > 0 && isSyncActive && (
                  <span className="text-[#D4A853] font-medium">
                    {formatSpeed(dapSyncProgress.speedBytesPerSec)}
                  </span>
                )}
                <span className="text-[#ECEEF2] font-medium">
                  {dapSyncProgress.stage === 'Completed' ? '100%' : `${syncPct}%`}
                </span>
                {dapSyncProgress.stage === 'Failed' && (
                  <button
                    type="button"
                    onClick={() => void handleScanDap(device?.deviceId ?? null)}
                    disabled={isScanningAny}
                    className="px-2.5 py-1 rounded-md bg-white/[0.08] hover:bg-white/[0.14] border border-white/[0.12] text-[#ECEEF2] font-sans text-[12px] font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                  >
                    <RefreshCw className={`w-3 h-3 ${isScanningAny ? 'animate-spin' : ''}`} />
                    <span>重新扫描</span>
                  </button>
                )}
                {isSyncActive && !isBatchRunning && (
                  <button
                    type="button"
                    onClick={() => void handleSafeCancelDapBatch()}
                    disabled={isBatchCancelRequested}
                    title="当前单个文件完整传完后立即安全停止，保护 MTP 通道"
                    className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/22 border border-rose-500/30 text-rose-300 font-sans text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                  >
                    <Square className="w-3 h-3 fill-current" />
                    <span>{isBatchCancelRequested ? '正在安全停止...' : '安全停止'}</span>
                  </button>
                )}
              </div>
            </div>

            <div className="h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
              <div
                className={`h-full rounded-full transition-all duration-300 ${
                  dapSyncProgress.stage === 'Completed'
                    ? 'bg-emerald-400'
                    : dapSyncProgress.stage === 'Failed'
                      ? 'bg-rose-500'
                      : 'bg-[#D4A853]'
                }`}
                style={{
                  width: `${dapSyncProgress.stage === 'Completed' ? 100 : Math.max(4, syncPct)}%`,
                }}
              />
            </div>

            {dapSyncProgress.message && (
              <p className="text-[11px] text-[#9BA1AE] truncate">{dapSyncProgress.message}</p>
            )}
          </div>
        )}

        {/* System Residual Files Cleanup Progress Banner */}
        {isJunkCleaning && (
          <div className="rounded-xl px-4 py-3 bg-[#121419] border border-[#D4A853]/35 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <div className="flex items-center gap-2 min-w-0">
                <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                <span className="font-medium text-[#ECEEF2] truncate">
                  {cancellingJunk || junkCancelled
                    ? '正在取消清理...'
                    : '正在清理系统残留文件'}
                </span>
              </div>

              <div className="flex items-center gap-3 font-mono tabular-nums text-[12px] shrink-0">
                <span className="text-[#ECEEF2]">
                  {junkTotal > 0
                    ? `已清理 ${junkDone} / ${junkTotal} · ${junkProgressPct}%`
                    : '正在准备...'}
                </span>
                <button
                  type="button"
                  onClick={() => void handleCancelJunkCleanup()}
                  disabled={cancellingJunk || junkCancelled}
                  className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/22 border border-rose-500/30 text-rose-300 font-sans text-[12px] font-medium transition-colors disabled:opacity-45"
                >
                  {cancellingJunk || junkCancelled ? '正在取消...' : '取消清理'}
                </button>
              </div>
            </div>

            <div className="h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
              <div
                className={`h-full rounded-full bg-[#D4A853] transition-all duration-200 ${
                  junkTotal === 0 ? 'animate-pulse' : ''
                }`}
                style={{
                  width: junkTotal > 0 ? `${Math.max(3, junkProgressPct)}%` : '18%',
                }}
              />
            </div>
          </div>
        )}

        {/* Level-2 Album Drill-Down Navigation Bar OR Level-1 Sub-Tabs + Filters Bar */}
        {isInLevel2Album && selectedAlbum ? (
          <div className="flex flex-wrap items-center justify-between gap-3 pt-0.5">
            <div className="flex items-center gap-2.5 min-w-0">
              <button
                type="button"
                onClick={handleBackToAlbums}
                className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors"
              >
                <ArrowLeft className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>返回专辑列表</span>
              </button>

              <div className="flex items-center gap-1.5 text-[12px] text-[#636978] min-w-0">
                <button
                  type="button"
                  onClick={handleBackToAlbums}
                  className="hover:text-[#ECEEF2] transition-colors shrink-0"
                >
                  专辑
                </button>
                <span className="text-[#636978] shrink-0">/</span>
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
        ) : isConnected && device ? (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-center gap-2 flex-wrap">
              {(
                [
                  {
                    id: 'albums',
                    label: '专辑',
                    count: filteredAlbums.length,
                    icon: Disc3,
                  },
                  {
                    id: 'tracks',
                    label: '全部曲目',
                    count: tracksTabCount,
                    icon: ListMusic,
                  },
                  {
                    id: 'folders',
                    label: '文件夹',
                    count: null,
                    icon: FolderOpen,
                  },
                ] as const
              ).map((item) => {
                const Icon = item.icon;
                const active = subTab === item.id;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => {
                      setSubTab(item.id);
                      if (item.id !== 'albums') {
                        setSelectedAlbumId(null);
                      }
                    }}
                    className={`px-3 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                      active
                        ? 'bg-[#D4A853]/14 text-[#D4A853]'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                    }`}
                  >
                    <Icon className="w-3.5 h-3.5" />
                    <span>{item.label}</span>
                    {item.count !== null && (
                      <span
                        className={`text-[11px] font-mono tabular-nums ${
                          active ? 'text-[#D4A853]' : 'text-[#636978]'
                        }`}
                      >
                        {item.count}
                      </span>
                    )}
                  </button>
                );
              })}

              {subTab !== 'folders' && (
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
                        {fmt === 'ALL' ? '全部' : fmt}
                      </button>
                    ))}
                  </div>

                  {activeStorageFilter && (
                    <button
                      type="button"
                      onClick={() => setStorageFilterId(null)}
                      className="px-2 py-1 rounded-md bg-[#D4A853]/12 hover:bg-[#D4A853]/20 text-[#D4A853] text-[11px] font-medium inline-flex items-center gap-1 transition-colors"
                    >
                      <span>仅看: {activeStorageFilter.name}</span>
                      <X className="w-3 h-3" />
                    </button>
                  )}

                  {subTab === 'albums' && !selectedAlbum && (
                    <button
                      type="button"
                      onClick={() => {
                        if (albumBatchMode || albumBatch.selectedCount > 0) {
                          albumBatch.clearSelection();
                          setAlbumBatchMode(false);
                        } else {
                          setAlbumBatchMode(true);
                        }
                      }}
                      title="开启专辑批量管理（也支持按住 Ctrl 或 Shift 直接点击专辑卡片多选）"
                      className={`px-2.5 py-1 rounded-md text-[11px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                        albumBatchMode || albumBatch.selectedCount > 0
                          ? 'bg-[#D4A853]/15 text-[#D4A853]'
                          : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                      }`}
                    >
                      <CheckSquare className="w-3.5 h-3.5" />
                      <span>
                        {albumBatchMode || albumBatch.selectedCount > 0 ? '退出批量' : '批量管理'}
                      </span>
                      {albumBatch.selectedCount > 0 && (
                        <span className="px-1.5 py-[0.5px] rounded text-[11px] font-mono tabular-nums bg-[#D4A853]/20 text-[#D4A853]">
                          {albumBatch.selectedCount}
                        </span>
                      )}
                    </button>
                  )}
                </>
              )}
            </div>

            {subTab !== 'folders' && (
              <div className="flex items-center gap-2 flex-wrap w-full sm:w-auto">
                <div className="inline-flex items-center gap-1">
                  <select
                    value={sortKey}
                    onChange={(e) => handleSortKeyChange(e.target.value as DapSortKey)}
                    aria-label="排序字段"
                    className="px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2]"
                  >
                    <option value="default">默认排序</option>
                    <option value="title">标题</option>
                    <option value="artist">艺人</option>
                    <option value="quality">采样率与位深</option>
                    <option value="bitrate">码率</option>
                    <option value="size">大小</option>
                    <option value="duration">时长</option>
                  </select>
                  {sortKey !== 'default' && (
                    <button
                      type="button"
                      onClick={() => setSortDir((d) => (d === 'asc' ? 'desc' : 'asc'))}
                      title={sortDir === 'asc' ? '当前升序，点击切换降序' : '当前降序，点击切换升序'}
                      className="p-1.5 rounded-lg bg-[#161920] hover:bg-[#1C2029] border border-white/[0.08] text-[#D4A853] transition-colors"
                    >
                      {sortDir === 'asc' ? (
                        <ArrowUp className="w-3.5 h-3.5" />
                      ) : (
                        <ArrowDown className="w-3.5 h-3.5" />
                      )}
                    </button>
                  )}
                </div>

                <div className="relative flex-1 sm:flex-none sm:w-[240px]">
                  <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2" />
                  <input
                    data-page-search-input="true"
                    type="text"
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder="搜索专辑、曲目或文件名..."
                    className="w-full pl-8 pr-7 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                  />
                  {query && (
                    <button
                      type="button"
                      onClick={() => setQuery('')}
                      className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  )}
                </div>
              </div>
            )}
          </div>
        ) : null}
      </header>

      {/* Main Workspace */}
      <div
        className={`flex-1 p-6 space-y-6 ${
          hasActiveBatchBar || abCompareActive ? 'pb-36' : 'pb-24'
        }`}
      >
        {!isConnected || !device ? (
          /* ================================================================
             CALM, COMPACT OFFLINE EMPTY STATE
             ================================================================ */
          <div className="max-w-[520px] mx-auto space-y-4 py-12">
            <div className="rounded-xl bg-[#121419] border border-white/[0.07] py-12 px-6 text-center space-y-3">
              <Usb className="w-8 h-8 text-[#636978] opacity-50 mx-auto" />

              <div className="space-y-1">
                <h3 className="text-[15px] font-medium text-[#ECEEF2]">
                  未连接播放器
                </h3>
                <p className="text-[12px] text-[#636978]">
                  通过 USB、局域网 Wi-Fi 连接播放器，或绑定存储卡目录
                </p>
              </div>

              <div className="flex flex-wrap items-center justify-center gap-2 pt-1.5">
                <button
                  type="button"
                  onClick={() => void handleScanDap(null)}
                  disabled={isScanningAny}
                  className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw className={`w-3.5 h-3.5 ${isScanningAny ? 'animate-spin' : ''}`} />
                  <span>{isScanningAny ? '正在检测...' : '重新检测'}</span>
                </button>

                <button
                  type="button"
                  onClick={() => openLanModal()}
                  className="px-4 py-1.5 rounded-lg bg-emerald-500/12 hover:bg-emerald-500/20 text-emerald-300 border border-emerald-500/30 font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                >
                  <Wifi className="w-3.5 h-3.5" />
                  <span>连接无线播放器</span>
                </button>

                <button
                  type="button"
                  onClick={() => void handleBindCustomFolder()}
                  disabled={dapLoading}
                  className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <FolderPlus className="w-3.5 h-3.5 text-[#9BA1AE]" />
                  <span>绑定存储卡目录</span>
                </button>
              </div>
            </div>

            {/* Desktop Home LAN Media Sharing Card */}
            <PcLanShareCard
              status={pcLanStatus}
              busy={pcLanBusy}
              defaultExpanded
              onToggle={(enabled) => void setPcLanShareEnabled(enabled)}
              onRegeneratePin={() => void regeneratePcLanPin()}
              onCopyFailed={() => pushToast({ tone: 'warning', title: '复制地址失败' })}
            />

            {/* Detected non-auto-selected devices (if any) */}
            {dapSnapshot.availableDevices.length > 0 && (
              <div className="rounded-xl bg-[#121419] border border-white/[0.07] divide-y divide-white/[0.06] overflow-hidden">
                <div className="px-4 py-3">
                  <h4 className="text-[13px] font-medium tabular-nums text-[#ECEEF2]">
                    可用设备 ({dapSnapshot.availableDevices.length})
                  </h4>
                </div>
                <div className="divide-y divide-white/[0.06]">
                  {dapSnapshot.availableDevices.map((dev) => (
                    <div
                      key={dev.deviceId}
                      className="px-4 py-2.5 flex items-center justify-between gap-3"
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 min-w-0">
                          <p
                            title={dev.name}
                            className="text-[13px] font-medium text-[#ECEEF2] truncate"
                          >
                            {dev.name}
                          </p>
                          {dev.transport === 'lanWifi' ? (
                            <span className="inline-flex items-center gap-1 text-[11px] font-mono text-emerald-300 shrink-0">
                              <Wifi className="w-3 h-3" />
                              <span>Wi-Fi</span>
                            </span>
                          ) : (
                            <span className="text-[11px] font-mono text-[#636978] shrink-0">
                              {getTransportShortLabel(dev.transport)}
                            </span>
                          )}
                        </div>
                        {dev.manufacturer && (
                          <p className="text-[11px] font-mono text-[#636978] truncate">
                            {dev.manufacturer}
                          </p>
                        )}
                      </div>
                      <button
                        type="button"
                        onClick={() => void handleSelectDapDevice(dev.deviceId)}
                        className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium shrink-0"
                      >
                        连接
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Configured Custom TF Card / Folder Bindings */}
            {customRoots.length > 0 && (
              <div className="rounded-xl bg-[#121419] border border-white/[0.07] divide-y divide-white/[0.06] overflow-hidden">
                <div className="px-4 py-3 flex items-center justify-between gap-2">
                  <span className="text-[13px] font-medium tabular-nums text-[#ECEEF2] inline-flex items-center gap-1.5">
                    <MemoryStick className="w-3.5 h-3.5 text-[#D4A853]" />
                    已绑定目录 ({customRoots.length})
                  </span>
                </div>
                <div className="divide-y divide-white/[0.06]">
                  {customRoots.map((root) => (
                    <div
                      key={root}
                      className="px-4 py-2.5 flex items-center justify-between gap-3"
                    >
                      <span
                        title={root}
                        className="text-[12px] font-mono text-[#9BA1AE] truncate min-w-0 flex-1"
                      >
                        {root}
                      </span>
                      <button
                        type="button"
                        onClick={() => void unbindDapCustomFolder(root)}
                        className="px-2 py-1 rounded-md bg-rose-500/10 hover:bg-rose-500/20 text-rose-300 text-[11px] inline-flex items-center gap-1 shrink-0 transition-colors"
                      >
                        <Unlink className="w-3 h-3" />
                        <span>解除</span>
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        ) : (
          /* ================================================================
             CONNECTED WORKSPACE
             ================================================================ */
          <>
            {/* Storage Capacity Cards (Level-1 only, hidden during Level-2 album view) */}
            {!isInLevel2Album && device.storages.length > 0 && (
              <section
                className={`grid grid-cols-1 md:grid-cols-2 ${
                  device.storages.length >= 3 ? 'xl:grid-cols-3' : ''
                } gap-3.5`}
              >
                {device.storages.map((storage) => {
                  const usedPct =
                    storage.totalBytes > 0
                      ? Math.min(100, Math.round((storage.usedBytes / storage.totalBytes) * 100))
                      : 0;
                  const isFiltered = storageFilterId === storage.storageId;
                  const isDefaultTarget = effectiveTargetStorageId === storage.storageId;
                  const isSd = storage.kind === 'sdCard';
                  const kindLabel = getStorageKindLabel(storage.kind);
                  const subtitleParts: string[] = [];
                  if (kindLabel.trim().toLowerCase() !== storage.name.trim().toLowerCase()) {
                    subtitleParts.push(kindLabel);
                  }
                  const fsLabel = storage.fileSystem?.trim();
                  if (fsLabel) {
                    subtitleParts.push(fsLabel);
                  }
                  if (storage.readOnly) {
                    subtitleParts.push('写保护');
                  }

                  return (
                    <div
                      key={storage.storageId}
                      role="button"
                      tabIndex={0}
                      onClick={() =>
                        setStorageFilterId((prev) =>
                          prev === storage.storageId ? null : storage.storageId,
                        )
                      }
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setStorageFilterId((prev) =>
                            prev === storage.storageId ? null : storage.storageId,
                          );
                        }
                      }}
                      className={`rounded-xl p-4 border transition-colors cursor-pointer space-y-3 ${
                        isFiltered
                          ? 'bg-[#161920] border-[#D4A853]/60'
                          : 'bg-[#121419] border-white/[0.07] hover:border-white/[0.14]'
                      }`}
                    >
                      <div className="flex items-start justify-between gap-2">
                        <div className="flex items-center gap-2.5 min-w-0">
                          {isSd ? (
                            <MemoryStick className="w-4 h-4 text-[#D4A853] shrink-0" />
                          ) : (
                            <HardDrive className="w-4 h-4 text-[#9BA1AE] shrink-0" />
                          )}
                          <div className="min-w-0">
                            <h3
                              title={storage.name}
                              className="text-[13px] font-semibold text-[#ECEEF2] truncate"
                            >
                              {storage.name}
                            </h3>
                            {subtitleParts.length > 0 && (
                              <p className="text-[11px] text-[#9BA1AE] font-mono tabular-nums truncate">
                                {subtitleParts.join(' · ')}
                              </p>
                            )}
                          </div>
                        </div>

                        {isFiltered ? (
                          <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-[#D4A853]/15 text-[#D4A853] shrink-0">
                            筛选中
                          </span>
                        ) : isDefaultTarget ? (
                          <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-emerald-500/12 text-emerald-300 shrink-0">
                            默认存储
                          </span>
                        ) : !storage.readOnly ? (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleSetDefaultStorage(storage);
                            }}
                            className="px-2 py-0.5 rounded bg-white/[0.05] hover:bg-white/[0.1] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors shrink-0"
                          >
                            设为默认
                          </button>
                        ) : null}
                      </div>

                      <div className="space-y-1.5">
                        <div className="h-1.5 w-full rounded-full bg-white/[0.06] overflow-hidden">
                          <div
                            className={`h-full rounded-full transition-all ${
                              usedPct >= 90
                                ? 'bg-rose-500'
                                : usedPct >= 75
                                  ? 'bg-amber-400'
                                  : isSd
                                    ? 'bg-[#D4A853]'
                                    : 'bg-emerald-400/85'
                            }`}
                            style={{ width: `${Math.max(2, usedPct)}%` }}
                          />
                        </div>
                        <div className="flex items-center justify-between text-[11px] font-mono tabular-nums">
                          <span className="text-[#9BA1AE]">
                            已用 {formatBytes(storage.usedBytes)} / {formatBytes(storage.totalBytes)} ({usedPct}%)
                          </span>
                          <span className="text-[#ECEEF2]">
                            可用 {formatBytes(storage.freeBytes)}
                          </span>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </section>
            )}

            {/* Desktop Home LAN Media Sharing Compact Card (Wireless Level-1 Panel) */}
            {!isInLevel2Album && isLanWifi && (
              <PcLanShareCard
                status={pcLanStatus}
                busy={pcLanBusy}
                defaultExpanded={Boolean(pcLanStatus?.running)}
                onToggle={(enabled) => void setPcLanShareEnabled(enabled)}
                onRegeneratePin={() => void regeneratePcLanPin()}
                onCopyFailed={() => pushToast({ tone: 'warning', title: '复制地址失败' })}
              />
            )}

            {/* ================================================================
                SUB-TAB 1: ALBUMS MANAGEMENT (TRUE LEVEL-1 / LEVEL-2 HIERARCHY)
               ================================================================ */}
            {subTab === 'albums' && (
              <div className="space-y-5">
                {/* Dedicated Level-2 Album Detail View */}
                {selectedAlbum && (() => {
                  const selectedHeroCoverSrc = resolveCoverSrc(
                    selectedAlbum.coverPath,
                    selectedAlbum.coverUpdatedAt,
                  );
                  const selectedHeroCoverValid = Boolean(
                    selectedHeroCoverSrc && !failedCoverUrls[selectedHeroCoverSrc],
                  );
                  const level2ColSpan = isSelectedAlbumCompilation ? 8 : 7;
                  const level2TrackHeader = (
                    <tr className="text-[11px] font-medium text-[#636978] shadow-[inset_0_-1px_0_rgba(255,255,255,0.07)]">
                      <th className="py-2.5 pl-5 pr-2 w-10">
                        <button
                          type="button"
                          onClick={albumDrillTrackBatch.toggleAllVisible}
                          title={
                            albumDrillTrackBatch.allVisibleSelected
                              ? '取消全选'
                              : '全选当前碟片曲目'
                          }
                          className="text-[#9BA1AE] hover:text-[#D4A853]"
                        >
                          {albumDrillTrackBatch.allVisibleSelected ? (
                            <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                          ) : (
                            <Square className="w-4 h-4" />
                          )}
                        </button>
                      </th>
                      <th className="py-2.5 px-2 w-11">播放</th>
                      <th className="py-2.5 px-2 w-14 font-mono">#</th>
                      <th className="py-2.5 px-2">曲目 / 文件名</th>
                      {isSelectedAlbumCompilation && (
                        <th className="py-2.5 px-2 hidden md:table-cell max-w-[180px]">艺人</th>
                      )}
                      <th className="py-2.5 px-2 hidden md:table-cell w-[242px] min-w-[242px] xl:w-[252px] whitespace-nowrap">
                        音频规格 / 码率
                      </th>
                      <th className="py-2.5 px-2 text-right whitespace-nowrap">大小 / 时长</th>
                      <th className="py-2.5 pl-2 pr-5 text-right whitespace-nowrap">操作</th>
                    </tr>
                  );
                  const renderLevel2Row = (item: Level2DapTrackListItem) => {
                    if (item.kind === 'disc') {
                      return (
                        <tr
                          key={item.key}
                          style={{ height: 54 }}
                          className="border-b border-white/[0.06] bg-white/[0.02] select-none"
                        >
                          <td colSpan={level2ColSpan} className="p-0 align-middle">
                            <div
                              style={{ height: 54 }}
                              className="px-5 flex items-center justify-between text-[11px] font-mono tabular-nums text-[#9BA1AE]"
                            >
                              <span className="font-medium tracking-wide text-[#ECEEF2]/85">
                                Disc {item.discNo}
                              </span>
                              <span className="text-[#636978]">{item.trackCount} 首</span>
                            </div>
                          </td>
                        </tr>
                      );
                    }

                    const { track, trackIndex } = item;
                    const effectiveDiscNo = resolveDapTrackDiscNo(track);
                    const checked = albumDrillTrackBatch.isSelected(track.id);
                    const isPlayingThis =
                      currentPlayingTrackId === `dap::${track.id}` ||
                      currentPlayingTrackId === track.id ||
                      currentPlayingTrackId === `dap::${track.deviceId}::${track.objectId}` ||
                      Boolean(currentPlayingFilePath?.endsWith(track.fileName));
                    const isStarting = startingKey === `track:${track.id}`;
                    const trackSpecText = formatAudioSpec(
                      track.sampleRate,
                      track.bitDepth,
                      track.format,
                      track.bitrateKbps,
                    );
                    return (
                      <tr
                        key={track.id}
                        style={{ height: 54 }}
                        onClick={(e) => {
                          if (e.shiftKey || e.ctrlKey || e.metaKey) {
                            if (e.shiftKey) {
                              window.getSelection()?.removeAllRanges();
                            }
                            albumDrillTrackBatch.toggleItem(
                              track.id,
                              trackIndex,
                              e.shiftKey,
                            );
                          }
                        }}
                        onDoubleClick={() => void handlePlayAlbum(selectedAlbum, track.id)}
                        onContextMenu={(e) =>
                          openDapTrackContextMenu(e, track, () =>
                            void handlePlayAlbum(selectedAlbum, track.id),
                          )
                        }
                        className={`border-b border-white/[0.05] transition-colors cursor-pointer ${
                          isPlayingThis
                            ? 'bg-[#D4A853]/10'
                            : checked
                              ? 'bg-[#D4A853]/[0.06]'
                              : 'hover:bg-white/[0.03]'
                        }`}
                      >
                        <td className="py-2 pl-5 pr-2 align-middle">
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              if (e.shiftKey) {
                                window.getSelection()?.removeAllRanges();
                              }
                              albumDrillTrackBatch.toggleItem(
                                track.id,
                                trackIndex,
                                e.shiftKey,
                              );
                            }}
                            className="text-[#636978] hover:text-[#D4A853]"
                          >
                            {checked ? (
                              <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                            ) : (
                              <Square className="w-4 h-4" />
                            )}
                          </button>
                        </td>
                        <td className="py-2 px-2 align-middle">
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void handlePlayAlbum(selectedAlbum, track.id);
                            }}
                            disabled={isStarting}
                            className={`w-7 h-7 rounded-full flex items-center justify-center transition-colors ${
                              isPlayingThis
                                ? 'bg-[#D4A853] text-[#111215]'
                                : 'bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215]'
                            }`}
                            title="播放此曲"
                          >
                            {isStarting ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : isPlayingThis && isAudioPlaying ? (
                              <Volume2 className="w-3.5 h-3.5" />
                            ) : (
                              <Play className="w-3 h-3 fill-current ml-0.5" />
                            )}
                          </button>
                        </td>
                        <td className="py-2 px-2 font-mono text-[11px] tabular-nums text-[#636978] align-middle whitespace-nowrap">
                          {effectiveDiscNo > 1 ? `D${effectiveDiscNo}·` : ''}
                          {track.trackNo > 0
                            ? String(track.trackNo).padStart(2, '0')
                            : '--'}
                        </td>
                        <td className="py-2 px-2 max-w-[360px] align-middle">
                          <p
                            title={track.title || track.fileName}
                            className={`text-[13px] font-medium truncate leading-tight ${
                              isPlayingThis ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                            }`}
                          >
                            {track.title || track.fileName}
                          </p>
                          <p
                            title={track.fileName}
                            className="text-[11px] text-[#636978] font-mono truncate mt-0.5"
                          >
                            {track.fileName}
                          </p>
                        </td>
                        {isSelectedAlbumCompilation && (
                          <td className="py-2 px-2 hidden md:table-cell max-w-[180px] align-middle">
                            <p
                              title={track.artist || '未知艺人'}
                              className="text-[12px] text-[#9BA1AE] truncate"
                            >
                              {track.artist || '未知艺人'}
                            </p>
                          </td>
                        )}
                        <td className="py-2 px-2 hidden md:table-cell w-[242px] min-w-[242px] xl:w-[252px] align-middle whitespace-nowrap">
                          <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                            {trackSpecText}
                          </span>
                        </td>
                        <td className="py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap align-middle">
                          <p className="text-[11px] text-[#9BA1AE] leading-tight">
                            {formatBytes(track.sizeBytes)}
                          </p>
                          <p className="text-[11px] text-[#636978] mt-0.5">
                            {track.durationSecs > 0
                              ? formatDuration(track.durationSecs)
                              : '--:--'}
                          </p>
                        </td>
                        <td className="py-2 pl-2 pr-5 text-right whitespace-nowrap align-middle">
                          <div className="inline-flex items-center gap-1">
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleQueueDapTracks(
                                  [track],
                                  'next',
                                  selectedAlbum.coverPath ?? null,
                                );
                              }}
                              title="下一首播放"
                              className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.06] transition-colors"
                            >
                              <ListStart className="w-3.5 h-3.5" />
                            </button>
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleQueueDapTracks(
                                  [track],
                                  'append',
                                  selectedAlbum.coverPath ?? null,
                                );
                              }}
                              title="加入播放队列"
                              className="p-1.5 rounded-lg text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                            >
                              <ListPlus className="w-3.5 h-3.5" />
                            </button>
                            {!isLanWifi && (
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openEditTrackModal(track);
                                }}
                                title="编辑曲目与标签"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.06] transition-colors"
                              >
                                <Edit3 className="w-3.5 h-3.5" />
                              </button>
                            )}
                            {!isLanWifi && (
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleExportToLocal([track.objectId]);
                                }}
                                disabled={exportingBusy}
                                title="导出到本地曲库"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-emerald-300 hover:bg-white/[0.06] transition-colors disabled:opacity-40"
                              >
                                <ArrowDownToLine className="w-3.5 h-3.5" />
                              </button>
                            )}
                            {track.canDelete && !isLanWifi && (
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openDeleteTracksConfirm([track]);
                                }}
                                title="从播放器删除"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-rose-400 hover:bg-rose-500/10 transition-colors"
                              >
                                <Trash2 className="w-3.5 h-3.5" />
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                    );
                  };

                  return (
                    <section className="rounded-xl bg-[#121419] border border-white/[0.07] divide-y divide-white/[0.06]">
                      <div className="p-5 bg-[#161920] rounded-t-xl flex items-start gap-5">
                        <button
                          type="button"
                          onClick={() =>
                            setCoverTarget({
                              kind: 'dap',
                              deviceId: device.deviceId,
                              album: selectedAlbum,
                            })
                          }
                          title="点击更换封面"
                          className="group/cover relative w-24 h-24 rounded-lg bg-[#0C0D10] overflow-hidden shrink-0 flex items-center justify-center"
                        >
                          {selectedHeroCoverValid ? (
                            <img
                              src={selectedHeroCoverSrc!}
                              alt={selectedAlbum.title}
                              decoding="async"
                              onError={() => markCoverFailed(selectedHeroCoverSrc!)}
                              className="w-full h-full object-cover"
                            />
                          ) : (
                            <VinylCoverPlaceholder className="w-full h-full" iconSize="md" />
                          )}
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
                              title={`${selectedAlbum.artist || '未知艺人'} · ${selectedAlbumSpecText}${selectedAlbumEditionTag ? ` · ${selectedAlbumEditionTag}` : ''} · ${selectedAlbum.trackCount} 首 · ${formatBytes(selectedAlbum.totalBytes)}${selectedAlbum.totalDurationSecs > 0 ? ` · ${formatDuration(selectedAlbum.totalDurationSecs)}` : ''} · ${selectedAlbum.storageName}`}
                              className="text-[12px] text-[#9BA1AE] truncate"
                            >
                              <span>{selectedAlbum.artist || '未知艺人'}</span>
                              <span className="text-[#636978]"> · </span>
                              <span className="font-mono tabular-nums">
                                {selectedAlbumSpecText}
                                {selectedAlbumEditionTag ? ` · ${selectedAlbumEditionTag}` : ''}
                                {' · '}
                                {selectedAlbum.trackCount} 首 · {formatBytes(selectedAlbum.totalBytes)}
                                {selectedAlbum.totalDurationSecs > 0
                                  ? ` · ${formatDuration(selectedAlbum.totalDurationSecs)}`
                                  : ''}
                                {' · '}
                                {selectedAlbum.storageName}
                              </span>
                            </p>
                            <p
                              title={`/${selectedAlbum.relativePath || selectedAlbum.folderName}`}
                              className="text-[11px] font-mono text-[#636978] truncate"
                            >
                              /{selectedAlbum.relativePath || selectedAlbum.folderName}
                            </p>
                          </div>

                          <div className="flex flex-wrap items-center gap-2">
                            <button
                              type="button"
                              onClick={() => void handlePlayAlbum(selectedAlbum)}
                              disabled={
                                selectedAlbumTracks.length === 0 ||
                                startingKey === `album:${selectedAlbum.id}`
                              }
                              className="px-3.5 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                            >
                              {startingKey === `album:${selectedAlbum.id}` ? (
                                <Loader2 className="w-3.5 h-3.5 animate-spin" />
                              ) : (
                                <Play className="w-3.5 h-3.5 fill-current" />
                              )}
                              <span>播放专辑</span>
                            </button>

                            <button
                              type="button"
                              onClick={() =>
                                handleQueueDapTracks(
                                  displayedAlbumTracks,
                                  'next',
                                  selectedAlbum.coverPath ?? null,
                                )
                              }
                              disabled={displayedAlbumTracks.length === 0}
                              title="插入到当前播放曲目之后"
                              className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                            >
                              <ListStart className="w-3.5 h-3.5 text-[#D4A853]" />
                              <span>下一首播放</span>
                            </button>

                            <button
                              type="button"
                              onClick={() =>
                                handleQueueDapTracks(
                                  displayedAlbumTracks,
                                  'append',
                                  selectedAlbum.coverPath ?? null,
                                )
                              }
                              disabled={displayedAlbumTracks.length === 0}
                              title="追加到播放队列末尾"
                              className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                            >
                              <ListPlus className="w-3.5 h-3.5 text-[#9BA1AE]" />
                              <span>加入队列</span>
                            </button>

                            {!isLanWifi && (
                              <button
                                type="button"
                                onClick={() =>
                                  void handleExportToLocal([selectedAlbum.folderObjectId])
                                }
                                disabled={exportingBusy}
                                className="px-3 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                              >
                                {exportingBusy ? (
                                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                                ) : (
                                  <ArrowDownToLine className="w-3.5 h-3.5 text-[#9BA1AE]" />
                                )}
                                <span>导出到本地</span>
                              </button>
                            )}

                            <div className="relative">
                              <button
                                type="button"
                                onClick={() => setAlbumMoreMenuOpen((v) => !v)}
                                aria-haspopup="menu"
                                aria-expanded={albumMoreMenuOpen}
                                title="更多操作"
                                className={`px-3 py-2 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                                  albumMoreMenuOpen
                                    ? 'bg-[#D4A853]/14 text-[#D4A853] border-[#D4A853]/35'
                                    : 'bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border-white/[0.08]'
                                }`}
                              >
                                <MoreHorizontal className="w-4 h-4" />
                                <span>更多</span>
                              </button>

                              {albumMoreMenuOpen && (
                                <>
                                  <div
                                    className="fixed inset-0 z-30"
                                    onClick={() => setAlbumMoreMenuOpen(false)}
                                  />
                                  <div
                                    role="menu"
                                    className="absolute left-0 top-full mt-1.5 z-40 w-48 py-1.5 rounded-xl bg-[#161920] border border-white/[0.09] shadow-panel"
                                  >
                                    <button
                                      type="button"
                                      role="menuitem"
                                      onClick={() => {
                                        setAlbumMoreMenuOpen(false);
                                        void handleRematchSingleDapAlbumCover(selectedAlbum);
                                      }}
                                      disabled={
                                        Boolean(rematchingDapAlbumIds[selectedAlbum.id]) ||
                                        isTransferBusy
                                      }
                                      className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors disabled:opacity-45"
                                    >
                                      {rematchingDapAlbumIds[selectedAlbum.id] ? (
                                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                                      ) : (
                                        <Crosshair className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                                      )}
                                      <span>
                                        {rematchingDapAlbumIds[selectedAlbum.id]
                                          ? '匹配封面中...'
                                          : '重新匹配封面'}
                                      </span>
                                    </button>

                                    <button
                                      type="button"
                                      role="menuitem"
                                      onClick={() => {
                                        setAlbumMoreMenuOpen(false);
                                        setCoverTarget({
                                          kind: 'dap',
                                          deviceId: device.deviceId,
                                          album: selectedAlbum,
                                        });
                                      }}
                                      className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors"
                                    >
                                      <ImageIcon className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                                      <span>更换封面</span>
                                    </button>

                                    <button
                                      type="button"
                                      role="menuitem"
                                      disabled={isLanWifi}
                                      title={
                                        isLanWifi
                                          ? '无线连接模式暂不支持编辑专辑信息'
                                          : '编辑专辑信息与标签'
                                      }
                                      onClick={() => {
                                        setAlbumMoreMenuOpen(false);
                                        openEditAlbumModal(selectedAlbum);
                                      }}
                                      className="w-full px-3.5 py-2 text-left text-[12px] text-[#ECEEF2] hover:bg-white/[0.06] flex items-center gap-2.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                                    >
                                      <Edit3 className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                                      <span>编辑专辑信息</span>
                                    </button>

                                    <div className="my-1 h-px bg-white/[0.07]" />

                                    <button
                                      type="button"
                                      role="menuitem"
                                      disabled={isLanWifi}
                                      title={
                                        isLanWifi
                                          ? '无线连接模式暂不支持删除专辑'
                                          : '从播放器永久删除此专辑'
                                      }
                                      onClick={() => {
                                        setAlbumMoreMenuOpen(false);
                                        openDeleteAlbumConfirm(selectedAlbum);
                                      }}
                                      className="w-full px-3.5 py-2 text-left text-[12px] text-rose-300 hover:bg-rose-500/12 flex items-center gap-2.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                                    >
                                      <Trash2 className="w-3.5 h-3.5 shrink-0" />
                                      <span>删除专辑</span>
                                    </button>
                                  </div>
                                </>
                              )}
                            </div>
                          </div>
                        </div>
                      </div>

                      {/* Multi-Disc Filter Pills (when album has > 1 disc) */}
                      {availableDiscs.length > 1 && (
                        <div className="px-5 py-2.5 bg-[#121419] flex items-center gap-1.5 flex-wrap max-h-[112px] overflow-y-auto">
                          <button
                            type="button"
                            onClick={() => setSelectedDiscFilter('ALL')}
                            className={`px-2.5 py-1 rounded-md text-[11px] font-mono tabular-nums font-medium transition-colors ${
                              selectedDiscFilter === 'ALL'
                                ? 'bg-[#D4A853] text-[#111215]'
                                : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE]'
                            }`}
                          >
                            全部碟片 ({selectedAlbumTracks.length})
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

                      {/* Album Tracklist (VirtualTable when > 40 rows, standard table when <= 40) */}
                      {lanAlbumTracksLoadingId === selectedAlbum.id &&
                      displayedAlbumTracks.length === 0 ? (
                        <div className="py-12 flex items-center justify-center gap-2 text-[13px] text-[#9BA1AE]">
                          <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                          <span>正在读取曲目...</span>
                        </div>
                      ) : displayedAlbumTracks.length === 0 ? (
                        <div className="py-10 text-center text-[13px] text-[#636978]">
                          暂无曲目
                        </div>
                      ) : displayedAlbumListItems.length > 40 ? (
                        <div className="overflow-hidden rounded-b-xl">
                          <VirtualTable
                            items={displayedAlbumListItems}
                            rowHeight={54}
                            overscan={14}
                            colSpan={level2ColSpan}
                            resetScrollKey={`${selectedAlbum.id}-${selectedDiscFilter}`}
                            scrollPositionRef={persistedDapVirtualScroll.detailTracks}
                            hasFloatingBar={
                              selectedAlbumDrillTracks.length > 0 || abCompareActive
                            }
                            className="h-[calc(100vh-340px)] min-h-[380px] overflow-auto"
                            header={level2TrackHeader}
                            renderRow={renderLevel2Row}
                          />
                        </div>
                      ) : (
                        <div className="overflow-x-auto rounded-b-xl">
                          <table className="w-full text-left border-collapse">
                            <thead className="bg-[#101217]">{level2TrackHeader}</thead>
                            <tbody className="text-[13px]">
                              {displayedAlbumListItems.map((item) => renderLevel2Row(item))}
                            </tbody>
                          </table>
                        </div>
                      )}
                    </section>
                  );
                })()}

                {selectedAlbum && selectedAlbumDrillTracks.length > 0 && (
                  <BatchActionBar
                    count={selectedAlbumDrillTracks.length}
                    unitLabel="首曲目"
                    summaryText={formatBytes(selectedAlbumDrillBytes)}
                    allSelected={albumDrillTrackBatch.allVisibleSelected}
                    onToggleSelectAll={albumDrillTrackBatch.toggleAllVisible}
                    onInvertSelection={albumDrillTrackBatch.invertVisible}
                    onClear={albumDrillTrackBatch.clearSelection}
                    actions={albumDrillBatchActions}
                  />
                )}

                {/* Level-1 Virtualized Albums Cover Wall Grid (hidden during Level-2 view) */}
                <div className={selectedAlbum ? 'hidden' : 'space-y-3.5'}>
                  {albumBatch.selectedCount > 0 ? (
                    <BatchActionBar
                      count={albumBatch.selectedCount}
                      unitLabel="张专辑"
                      summaryText={formatBytes(selectedAlbumsBytes)}
                      allSelected={albumBatch.allVisibleSelected}
                      onToggleSelectAll={albumBatch.toggleAllVisible}
                      onInvertSelection={albumBatch.invertVisible}
                      onClear={() => {
                        albumBatch.clearSelection();
                        setAlbumBatchMode(false);
                      }}
                      actions={albumBatchActions}
                    />
                  ) : albumBatchMode && filteredAlbums.length > 0 ? (
                    <div className="rounded-xl bg-[#121419] border border-[#D4A853]/25 px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-[12px]">
                      <span className="text-[#9BA1AE]">
                        已开启批量管理：点击专辑卡片勾选，按住{' '}
                        <kbd className="px-1.5 py-0.5 rounded bg-[#161920] border border-white/[0.08] font-mono text-[11px] text-[#ECEEF2]">
                          Shift
                        </kbd>{' '}
                        点击可连续范围多选
                      </span>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={albumBatch.selectAllVisible}
                          className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.1] text-[#ECEEF2] text-[12px] font-mono tabular-nums transition-colors"
                        >
                          全选当前列表 ({filteredAlbums.length})
                        </button>
                        <button
                          type="button"
                          onClick={() => setAlbumBatchMode(false)}
                          className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] transition-colors"
                        >
                          退出批量管理
                        </button>
                      </div>
                    </div>
                  ) : null}

                  {dapScanning && dapSnapshot.albums.length === 0 ? (
                    <div className="py-16 flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
                      <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                      <p className="text-[13px]">正在扫描 {device.name} 曲库...</p>
                    </div>
                  ) : filteredAlbums.length === 0 ? (
                    <div className="py-16 text-center space-y-2.5 rounded-xl bg-[#121419] border border-white/[0.07]">
                      <Music2 className="w-9 h-9 text-[#636978] opacity-40 mx-auto" />
                      <p className="text-[15px] font-medium text-[#ECEEF2]">
                        {dapSnapshot.albums.length === 0 ? '播放器曲库为空' : '无匹配专辑'}
                      </p>
                      <p className="text-[12px] text-[#636978]">
                        {dapSnapshot.albums.length === 0
                          ? '导入电脑音乐或从本地曲库同步专辑'
                          : '请尝试调整筛选条件或搜索词'}
                      </p>
                      {dapSnapshot.albums.length > 0 &&
                        (formatFilter !== 'ALL' ||
                          storageFilterId !== null ||
                          query.trim() !== '') && (
                          <div className="pt-1 flex items-center justify-center gap-2">
                            <button
                              type="button"
                              onClick={() => {
                                setFormatFilter('ALL');
                                setStorageFilterId(null);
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
                    <div ref={albumGridWrapperRef} className="relative">
                      <VirtualGrid
                        items={filteredAlbums}
                        minItemWidth={185}
                        gap={16}
                        minColumns={2}
                        maxColumns={6}
                        metaHeight={146}
                        overscanRows={3}
                        getKey={(album) => album.id}
                        resetScrollKey={virtualScrollKey}
                        scrollPositionRef={albumGridScrollRef}
                        restoreScrollToken={restoreScrollToken}
                        hasFloatingBar={albumBatch.selectedCount > 0 || abCompareActive}
                        className={`h-[calc(100vh-300px)] min-h-[420px] overflow-y-auto ${
                          showAlphaRail ? 'pr-6' : 'pr-1'
                        }`}
                        renderItem={(album, albumIndex) => {
                          const isBatchActive = albumBatchMode || albumBatch.selectedCount > 0;
                          const isBatchChecked = albumBatch.isSelected(album.id);
                          const isSelected = selectedAlbumId === album.id;
                          const isLastViewed =
                            !isSelected && !isBatchChecked && lastViewedAlbumId === album.id;
                          const coverSrc = resolveCoverSrc(
                            album.coverThumbPath || album.coverPath,
                            album.coverUpdatedAt,
                          );
                          const isStartingAlbum = startingKey === `album:${album.id}`;
                          const audioSpecText = formatAudioSpec(
                            album.sampleRate,
                            album.bitDepth,
                            album.formatBadge,
                            album.bitrateKbps,
                          );
                          const editionTag = extractAlbumEditionTag(
                            album.title,
                            album.folderName || album.relativePath,
                            `${album.formatBadge || ''} ${audioSpecText}`,
                          );
                          const alphaBucket = getInitialBucket(getDapAlbumAlphaKey(album));
                          return (
                            <div
                              data-album-id={album.id}
                              data-alpha-bucket={alphaBucket}
                              role="button"
                              tabIndex={0}
                              onClick={(e) => {
                                if (
                                  e.shiftKey ||
                                  e.ctrlKey ||
                                  e.metaKey ||
                                  isBatchActive
                                ) {
                                  e.preventDefault();
                                  if (e.shiftKey) {
                                    window.getSelection()?.removeAllRanges();
                                  }
                                  if (!albumBatchMode) {
                                    setAlbumBatchMode(true);
                                  }
                                  albumBatch.toggleItem(album.id, albumIndex, e.shiftKey);
                                  return;
                                }
                                handleOpenAlbum(album);
                              }}
                              onContextMenu={(e) => openDapAlbumContextMenu(e, album)}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter' || e.key === ' ') {
                                  e.preventDefault();
                                  if (isBatchActive) {
                                    albumBatch.toggleItem(album.id, albumIndex, e.shiftKey);
                                  } else {
                                    handleOpenAlbum(album);
                                  }
                                }
                              }}
                              className={`group h-full rounded-xl bg-[#121419] border overflow-hidden transition-colors cursor-pointer flex flex-col ${
                                isBatchChecked
                                  ? 'border-[#D4A853]/85 ring-1 ring-[#D4A853]/35 bg-[#161920]'
                                  : isSelected
                                    ? 'border-[#D4A853]/70 bg-[#161920]'
                                    : isLastViewed
                                      ? 'border-[#D4A853]/55 ring-1 ring-[#D4A853]/25 bg-[#161920]'
                                      : 'border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920]'
                              }`}
                            >
                              {/* Square Album Cover */}
                              <div className="relative aspect-square bg-[#0C0D10] overflow-hidden shrink-0">
                                {coverSrc && !failedCoverUrls[coverSrc] ? (
                                  <img
                                    src={coverSrc}
                                    alt={album.title}
                                    loading="lazy"
                                    decoding="async"
                                    onError={() => markCoverFailed(coverSrc)}
                                    className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
                                  />
                                ) : (
                                  <VinylCoverPlaceholder className="w-full h-full" iconSize="lg" />
                                )}

                                <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/70 to-transparent opacity-0 group-hover:opacity-100 transition-opacity" />

                                {/* Top-left Batch Selection Checkbox Overlay OR Hover Change Cover button */}
                                {isBatchActive ? (
                                  <button
                                    type="button"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      if (e.shiftKey) {
                                        window.getSelection()?.removeAllRanges();
                                      }
                                      if (!albumBatchMode) {
                                        setAlbumBatchMode(true);
                                      }
                                      albumBatch.toggleItem(album.id, albumIndex, e.shiftKey);
                                    }}
                                    aria-label={isBatchChecked ? '取消勾选专辑' : '勾选专辑'}
                                    className={`absolute top-2.5 left-2.5 z-10 w-6 h-6 rounded-md flex items-center justify-center border transition-colors ${
                                      isBatchChecked
                                        ? 'bg-[#D4A853] border-[#D4A853] text-[#111215] shadow-md'
                                        : 'bg-[#0C0D10]/90 border-white/25 hover:border-[#D4A853]/70 text-transparent'
                                    }`}
                                  >
                                    <Check className="w-3.5 h-3.5 stroke-[2.6]" />
                                  </button>
                                ) : (
                                  <button
                                    type="button"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      setCoverTarget({
                                        kind: 'dap',
                                        deviceId: device.deviceId,
                                        album,
                                      });
                                    }}
                                    title="更换封面"
                                    className="absolute top-2 left-2 p-1.5 rounded-full bg-[#0C0D10]/90 text-white/80 opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] transition-all"
                                  >
                                    <ImageIcon className="w-3.5 h-3.5" />
                                  </button>
                                )}

                              {/* Bottom-right hover Play Album button */}
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handlePlayAlbum(album);
                                }}
                                disabled={isStartingAlbum}
                                title="播放专辑"
                                className="absolute right-2.5 bottom-2.5 w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center shadow-lg opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 transition-all disabled:opacity-70"
                              >
                                {isStartingAlbum ? (
                                  <Loader2 className="w-4 h-4 animate-spin" />
                                ) : (
                                  <Play className="w-4 h-4 fill-current ml-0.5" />
                                )}
                              </button>
                            </div>

                            {/* Metadata & Quick Actions */}
                            <div className="px-2 py-2.5 flex-1 flex flex-col gap-1.5 min-h-0">
                              <div className="flex items-center justify-between gap-1.5">
                                <h3
                                  title={album.title}
                                  className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors line-clamp-1 flex-1 min-w-0"
                                >
                                  {album.title}
                                </h3>
                                <span className="text-[11px] font-mono text-[#636978] shrink-0">
                                  {getStorageBadgeShort(album.storageKind)}
                                </span>
                              </div>

                              <p
                                title={album.artist || '未知艺人'}
                                className="text-[12px] text-[#9BA1AE] truncate"
                              >
                                {album.artist || '未知艺人'}
                              </p>

                              <div className="flex items-center justify-between gap-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                                <span
                                  title={`${audioSpecText}${editionTag ? ` · ${editionTag}` : ''}`}
                                  className="truncate"
                                >
                                  {audioSpecText}
                                  {editionTag ? ` · ${editionTag}` : ''}
                                </span>
                                <span className="text-[#636978] shrink-0">
                                  {album.trackCount}首 · {formatBytes(album.totalBytes)}
                                </span>
                              </div>

                              <div
                                className="mt-auto pt-2 border-t border-white/[0.06] flex items-center justify-between gap-0.5 min-w-0"
                                onClick={(e) => e.stopPropagation()}
                              >
                                <button
                                  type="button"
                                  onClick={() =>
                                    setCoverTarget({
                                      kind: 'dap',
                                      deviceId: device.deviceId,
                                      album,
                                    })
                                  }
                                  className="px-1.5 py-1 rounded bg-white/[0.04] hover:bg-white/[0.09] text-[#9BA1AE] hover:text-[#D4A853] text-[11px] leading-none whitespace-nowrap shrink-0 inline-flex items-center gap-1 transition-colors"
                                >
                                  <ImageIcon className="w-3 h-3 shrink-0" />
                                  <span>更换封面</span>
                                </button>

                                <div className="flex items-center gap-0.5 shrink-0">
                                  <button
                                    type="button"
                                    onClick={() => void handleRematchSingleDapAlbumCover(album)}
                                    disabled={
                                      Boolean(rematchingDapAlbumIds[album.id]) || isTransferBusy
                                    }
                                    title="重新匹配封面"
                                    className="w-5 h-6 inline-flex items-center justify-center rounded text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.07] transition-colors disabled:opacity-45"
                                  >
                                    {rematchingDapAlbumIds[album.id] ? (
                                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                                    ) : (
                                      <Crosshair className="w-3.5 h-3.5" />
                                    )}
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => openEditAlbumModal(album)}
                                    title="编辑专辑与标签"
                                    className="w-5 h-6 inline-flex items-center justify-center rounded text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors"
                                  >
                                    <Edit3 className="w-3.5 h-3.5" />
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => void handleExportToLocal([album.folderObjectId])}
                                    disabled={exportingBusy}
                                    title="导出到本地曲库"
                                    className="w-5 h-6 inline-flex items-center justify-center rounded text-[#636978] hover:text-emerald-300 hover:bg-white/[0.07] transition-colors disabled:opacity-40"
                                  >
                                    <ArrowDownToLine className="w-3.5 h-3.5" />
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => openDeleteAlbumConfirm(album)}
                                    title="从播放器删除"
                                    className="w-5 h-6 inline-flex items-center justify-center rounded text-[#636978] hover:text-rose-400 hover:bg-rose-500/10 transition-colors"
                                  >
                                    <Trash2 className="w-3.5 h-3.5" />
                                  </button>
                                </div>
                              </div>
                            </div>
                          </div>
                        );
                      }}
                    />
                    </div>
                  )}
                </div>
              </div>
            )}

            {/* ================================================================
                SUB-TAB 2: ALL TRACKS VIRTUALIZED TABLE
               ================================================================ */}
            {subTab === 'tracks' && (
              <div className="space-y-3">
                {/* Multi-Select Batch Action Bar */}
                <BatchActionBar
                  count={selectedTracksList.length}
                  unitLabel="首曲目"
                  summaryText={formatBytes(selectedTracksBytes)}
                  allSelected={trackBatch.allVisibleSelected}
                  onToggleSelectAll={trackBatch.toggleAllVisible}
                  onInvertSelection={trackBatch.invertVisible}
                  onClear={trackBatch.clearSelection}
                  actions={trackBatchActions}
                />

                {lanTracksHydratingProgress && (
                  <div className="px-3.5 py-2 rounded-lg bg-[#121419] border border-white/[0.07] flex items-center justify-between gap-3">
                    <div className="flex items-center gap-2 text-[12px] text-[#9BA1AE] min-w-0">
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                      <span className="truncate">正在同步无线曲目列表...</span>
                    </div>
                    <div className="flex items-center gap-2.5 shrink-0">
                      <div className="w-28 h-1.5 rounded-full bg-white/[0.06] overflow-hidden hidden sm:block">
                        <div
                          className="h-full bg-[#D4A853] transition-[width] duration-150"
                          style={{
                            width: `${
                              lanTracksHydratingProgress.total > 0
                                ? Math.min(
                                    100,
                                    Math.round(
                                      (lanTracksHydratingProgress.done /
                                        lanTracksHydratingProgress.total) *
                                        100,
                                    ),
                                  )
                                : 0
                            }%`,
                          }}
                        />
                      </div>
                      <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                        {lanTracksHydratingProgress.done} / {lanTracksHydratingProgress.total}{' '}
                        张专辑
                      </span>
                    </div>
                  </div>
                )}

                <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden">
                  <VirtualTable
                    items={filteredTracks}
                    rowHeight={56}
                    overscan={14}
                    colSpan={8}
                    resetScrollKey={virtualScrollKey}
                    scrollPositionRef={persistedDapVirtualScroll.allTracks}
                    hasFloatingBar={selectedTracksList.length > 0 || abCompareActive}
                    className="h-[calc(100vh-300px)] min-h-[420px] overflow-auto"
                    tableClassName="w-full text-left border-collapse table-fixed"
                    emptyState={
                      lanTracksHydratingProgress ? (
                        <div className="py-16 text-center space-y-2 text-[#9BA1AE]">
                          <Loader2 className="w-6 h-6 mx-auto animate-spin text-[#D4A853]" />
                          <p className="text-[13px] font-medium text-[#ECEEF2]">
                            正在加载无线播放器曲目...
                          </p>
                          <p className="text-[11px] font-mono tabular-nums text-[#636978]">
                            {lanTracksHydratingProgress.done} /{' '}
                            {lanTracksHydratingProgress.total} 张专辑
                          </p>
                        </div>
                      ) : (
                        <div className="py-16 text-center space-y-2 text-[#636978]">
                          <Music2 className="w-8 h-8 mx-auto opacity-35" />
                          <p className="text-[15px] font-medium text-[#ECEEF2]">无匹配曲目</p>
                        </div>
                      )
                    }
                    header={
                      <tr className="text-[11px] font-medium text-[#636978] shadow-[inset_0_-1px_0_rgba(255,255,255,0.07)]">
                        <th className="py-3 pl-4 pr-2 w-[42px]">
                          <button
                            type="button"
                            onClick={trackBatch.toggleAllVisible}
                            title={
                              trackBatch.allVisibleSelected ? '取消全选' : '全选当前列表'
                            }
                            className="text-[#9BA1AE] hover:text-[#D4A853]"
                          >
                            {trackBatch.allVisibleSelected ? (
                              <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                            ) : (
                              <Square className="w-4 h-4" />
                            )}
                          </button>
                        </th>
                        <th className="py-3 px-2 w-[46px] whitespace-nowrap">播放</th>
                        <th className="py-3 px-2 whitespace-nowrap">
                          <button
                            type="button"
                            onClick={() => handleColumnSortToggle('title')}
                            className={`inline-flex items-center gap-1 hover:text-[#ECEEF2] transition-colors ${
                              sortKey === 'title' ? 'text-[#D4A853]' : ''
                            }`}
                          >
                            <span>曲目 / 文件名</span>
                            {sortKey === 'title' ? (
                              sortDir === 'asc' ? (
                                <ArrowUp className="w-3 h-3" />
                              ) : (
                                <ArrowDown className="w-3 h-3" />
                              )
                            ) : (
                              <ArrowUpDown className="w-3 h-3 opacity-45" />
                            )}
                          </button>
                        </th>
                        <th className="py-3 px-2 hidden xl:table-cell w-[180px] whitespace-nowrap">
                          <button
                            type="button"
                            onClick={() => handleColumnSortToggle('artist')}
                            className={`inline-flex items-center gap-1 hover:text-[#ECEEF2] transition-colors ${
                              sortKey === 'artist' ? 'text-[#D4A853]' : ''
                            }`}
                          >
                            <span>艺人 / 专辑</span>
                            {sortKey === 'artist' ? (
                              sortDir === 'asc' ? (
                                <ArrowUp className="w-3 h-3" />
                              ) : (
                                <ArrowDown className="w-3 h-3" />
                              )
                            ) : (
                              <ArrowUpDown className="w-3 h-3 opacity-45" />
                            )}
                          </button>
                        </th>
                        <th className="py-3 px-2 hidden lg:table-cell w-[242px] xl:w-[252px] whitespace-nowrap">
                          <div className="inline-flex items-center gap-2">
                            <button
                              type="button"
                              onClick={() => handleColumnSortToggle('quality')}
                              className={`inline-flex items-center gap-1 hover:text-[#ECEEF2] transition-colors ${
                                sortKey === 'quality' ? 'text-[#D4A853]' : ''
                              }`}
                            >
                              <span>音频规格</span>
                              {sortKey === 'quality' &&
                                (sortDir === 'asc' ? (
                                  <ArrowUp className="w-3 h-3" />
                                ) : (
                                  <ArrowDown className="w-3 h-3" />
                                ))}
                            </button>
                            <span className="text-white/15">/</span>
                            <button
                              type="button"
                              onClick={() => handleColumnSortToggle('bitrate')}
                              className={`inline-flex items-center gap-1 hover:text-[#ECEEF2] transition-colors ${
                                sortKey === 'bitrate' ? 'text-[#D4A853]' : ''
                              }`}
                            >
                              <span>码率</span>
                              {sortKey === 'bitrate' &&
                                (sortDir === 'asc' ? (
                                  <ArrowUp className="w-3 h-3" />
                                ) : (
                                  <ArrowDown className="w-3 h-3" />
                                ))}
                            </button>
                          </div>
                        </th>
                        <th className="py-3 px-2 w-[100px] text-right whitespace-nowrap">
                          <div className="inline-flex items-center justify-end gap-1.5">
                            <button
                              type="button"
                              onClick={() => handleColumnSortToggle('size')}
                              className={`inline-flex items-center gap-0.5 hover:text-[#ECEEF2] transition-colors ${
                                sortKey === 'size' ? 'text-[#D4A853]' : ''
                              }`}
                            >
                              <span>大小</span>
                              {sortKey === 'size' &&
                                (sortDir === 'asc' ? (
                                  <ArrowUp className="w-3 h-3" />
                                ) : (
                                  <ArrowDown className="w-3 h-3" />
                                ))}
                            </button>
                            <span className="text-white/15">/</span>
                            <button
                              type="button"
                              onClick={() => handleColumnSortToggle('duration')}
                              className={`inline-flex items-center gap-0.5 hover:text-[#ECEEF2] transition-colors ${
                                sortKey === 'duration' ? 'text-[#D4A853]' : ''
                              }`}
                            >
                              <span>时长</span>
                              {sortKey === 'duration' &&
                                (sortDir === 'asc' ? (
                                  <ArrowUp className="w-3 h-3" />
                                ) : (
                                  <ArrowDown className="w-3 h-3" />
                                ))}
                            </button>
                          </div>
                        </th>
                        <th className="py-3 px-2 hidden 2xl:table-cell w-[88px] whitespace-nowrap">
                          存储
                        </th>
                        <th className="py-3 pl-2 pr-4 w-[168px] text-right whitespace-nowrap">
                          操作
                        </th>
                      </tr>
                    }
                    renderRow={(track, trackIndex) => {
                      const checked = trackBatch.isSelected(track.id);
                      const isStarting = startingKey === `track:${track.id}`;
                      const isPlayingThis =
                        currentPlayingTrackId === `dap::${track.id}` ||
                        currentPlayingTrackId === track.id ||
                        currentPlayingTrackId === `dap::${track.deviceId}::${track.objectId}`;
                      const parentAlbum = albumById.get(track.albumId);
                      const coverThumbSrc = resolveCoverSrc(
                        parentAlbum?.coverThumbPath || parentAlbum?.coverPath,
                        parentAlbum?.coverUpdatedAt,
                      );
                      const coverThumbValid = Boolean(
                        coverThumbSrc && !failedCoverUrls[coverThumbSrc],
                      );
                      const trackSpecText = formatAudioSpec(
                        track.sampleRate,
                        track.bitDepth,
                        track.format,
                        track.bitrateKbps,
                      );
                      return (
                        <tr
                          key={track.id}
                          style={{ height: 56 }}
                          onClick={(e) => {
                            if (e.shiftKey || e.ctrlKey || e.metaKey) {
                              if (e.shiftKey) {
                                window.getSelection()?.removeAllRanges();
                              }
                              trackBatch.toggleItem(track.id, trackIndex, e.shiftKey);
                            }
                          }}
                          onDoubleClick={() => void handlePlayFromFilteredList(track)}
                          onContextMenu={(e) =>
                            openDapTrackContextMenu(e, track, () =>
                              void handlePlayFromFilteredList(track),
                            )
                          }
                          className={`border-b border-white/[0.05] transition-colors cursor-pointer ${
                            isPlayingThis
                              ? 'bg-[#D4A853]/10'
                              : checked
                                ? 'bg-[#D4A853]/[0.06]'
                                : 'hover:bg-white/[0.03]'
                          }`}
                        >
                          <td className="py-2 pl-4 pr-2 align-middle">
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                if (e.shiftKey) {
                                  window.getSelection()?.removeAllRanges();
                                }
                                trackBatch.toggleItem(track.id, trackIndex, e.shiftKey);
                              }}
                              className="text-[#636978] hover:text-[#D4A853]"
                            >
                              {checked ? (
                                <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                              ) : (
                                <Square className="w-4 h-4" />
                              )}
                            </button>
                          </td>
                          <td className="py-2 px-2 align-middle">
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                void handlePlayFromFilteredList(track);
                              }}
                              disabled={isStarting}
                              className={`w-7 h-7 rounded-full flex items-center justify-center transition-colors ${
                                isPlayingThis
                                  ? 'bg-[#D4A853] text-[#111215]'
                                  : 'bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215]'
                              }`}
                              title="播放此曲"
                            >
                              {isStarting ? (
                                <Loader2 className="w-3.5 h-3.5 animate-spin" />
                              ) : isPlayingThis && isAudioPlaying ? (
                                <Volume2 className="w-3.5 h-3.5" />
                              ) : (
                                <Play className="w-3 h-3 fill-current ml-0.5" />
                              )}
                            </button>
                          </td>
                          <td className="py-2 px-2 align-middle">
                            <div className="flex items-center gap-2.5 min-w-0">
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  if (parentAlbum) {
                                    setCoverTarget({
                                      kind: 'dap',
                                      deviceId: device.deviceId,
                                      album: parentAlbum,
                                    });
                                  }
                                }}
                                title={parentAlbum ? '点击管理专辑封面' : track.albumTitle}
                                className="group/thumb relative w-10 h-10 rounded-md bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0 flex items-center justify-center"
                              >
                                {coverThumbValid ? (
                                  <img
                                    src={coverThumbSrc!}
                                    alt={parentAlbum?.title || track.title}
                                    loading="lazy"
                                    decoding="async"
                                    onError={() => markCoverFailed(coverThumbSrc!)}
                                    className="w-full h-full object-cover"
                                  />
                                ) : (
                                  <VinylCoverPlaceholder className="w-full h-full" iconSize="sm" />
                                )}
                                {parentAlbum && (
                                  <span className="absolute inset-0 bg-black/55 opacity-0 group-hover/thumb:opacity-100 transition-opacity flex items-center justify-center">
                                    <ImageIcon className="w-3.5 h-3.5 text-[#D4A853]" />
                                  </span>
                                )}
                              </button>
                              <div className="min-w-0 flex-1">
                                <p
                                  title={track.title || track.fileName}
                                  className={`font-medium truncate leading-tight ${
                                    isPlayingThis ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                                  }`}
                                >
                                  {track.title || track.fileName}
                                </p>
                                <p
                                  title={track.relativePath}
                                  className="text-[11px] font-mono text-[#636978] truncate mt-0.5"
                                >
                                  {track.fileName}
                                </p>
                              </div>
                            </div>
                          </td>
                          <td className="py-2 px-2 hidden xl:table-cell align-middle">
                            <p
                              title={track.artist || '未知艺人'}
                              className="text-[#ECEEF2] truncate leading-tight"
                            >
                              {track.artist || '未知艺人'}
                            </p>
                            <p
                              title={track.albumTitle || '-'}
                              className="text-[11px] text-[#636978] truncate mt-0.5"
                            >
                              {track.albumTitle || '-'}
                            </p>
                          </td>
                          <td className="py-2 px-2 hidden lg:table-cell align-middle whitespace-nowrap">
                            <span
                              title={trackSpecText}
                              className="block max-w-full truncate text-[11px] font-mono tabular-nums text-[#9BA1AE]"
                            >
                              {trackSpecText}
                            </span>
                          </td>
                          <td className="py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap align-middle">
                            <p className="text-[12px] text-[#9BA1AE] leading-tight">
                              {formatBytes(track.sizeBytes)}
                            </p>
                            <p className="text-[11px] text-[#636978] mt-0.5">
                              {track.durationSecs > 0
                                ? formatDuration(track.durationSecs)
                                : '--:--'}
                            </p>
                          </td>
                          <td className="py-2 px-2 hidden 2xl:table-cell align-middle whitespace-nowrap">
                            <span
                              title={track.storageName}
                              className="block max-w-[84px] truncate whitespace-nowrap text-[11px] font-mono text-[#9BA1AE]"
                            >
                              {track.storageName}
                            </span>
                          </td>
                          <td className="py-2 pl-2 pr-4 text-right whitespace-nowrap align-middle">
                            <div className="inline-flex items-center justify-end gap-0.5">
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  handleQueueDapTracks([track], 'next');
                                }}
                                title="下一首播放"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.06] transition-colors"
                              >
                                <ListStart className="w-3.5 h-3.5" />
                              </button>
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  handleQueueDapTracks([track], 'append');
                                }}
                                title="加入播放队列"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                              >
                                <ListPlus className="w-3.5 h-3.5" />
                              </button>
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openEditTrackModal(track);
                                }}
                                title="编辑曲目与标签"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.06] transition-colors"
                              >
                                <Edit3 className="w-3.5 h-3.5" />
                              </button>
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleExportToLocal([track.objectId]);
                                }}
                                disabled={exportingBusy}
                                title="导出到本地曲库"
                                className="p-1.5 rounded-lg text-[#636978] hover:text-emerald-300 hover:bg-white/[0.06] transition-colors disabled:opacity-40"
                              >
                                <ArrowDownToLine className="w-3.5 h-3.5" />
                              </button>
                              {track.canDelete && (
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    openDeleteTracksConfirm([track]);
                                  }}
                                  title="从播放器删除"
                                  className="p-1.5 rounded-lg text-[#636978] hover:text-rose-400 hover:bg-rose-500/10 transition-colors"
                                >
                                  <Trash2 className="w-3.5 h-3.5" />
                                </button>
                              )}
                            </div>
                          </td>
                        </tr>
                      );
                    }}
                  />
                </div>
              </div>
            )}

            {/* ================================================================
                SUB-TAB 3: REAL FOLDER BROWSER
               ================================================================ */}
            {subTab === 'folders' && (
              <div className="space-y-3">
                <BatchActionBar
                  count={selectedFolderEntries.length}
                  unitLabel="项"
                  summaryText={folderSelectionSummaryText}
                  allSelected={folderBatch.allVisibleSelected}
                  onToggleSelectAll={folderBatch.toggleAllVisible}
                  onInvertSelection={folderBatch.invertVisible}
                  onClear={folderBatch.clearSelection}
                  actions={folderBatchActions}
                />

                <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden">
                  {/* Storage Switcher + Toolbar */}
                  <div className="px-5 py-3.5 bg-[#101217] border-b border-white/[0.07] flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-center gap-2 flex-wrap">
                      {device.storages.map((st) => {
                        const active = browseStorageId === st.storageId;
                        return (
                          <button
                            key={st.storageId}
                            type="button"
                            onClick={() => {
                              setBrowseStorageId(st.storageId);
                              setBreadcrumbs([
                                { objectId: null, name: '根目录', relativePath: '' },
                              ]);
                            }}
                            className={`px-3 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                              active
                                ? 'bg-[#D4A853]/14 text-[#D4A853]'
                                : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
                            }`}
                          >
                            {st.kind === 'sdCard' ? (
                              <MemoryStick className="w-3.5 h-3.5" />
                            ) : (
                              <HardDrive className="w-3.5 h-3.5" />
                            )}
                            <span>{st.name}</span>
                          </button>
                        );
                      })}
                    </div>

                    <div className="flex items-center gap-2 flex-wrap">
                      <button
                        type="button"
                        onClick={() => {
                          setNewFolderName('');
                          setNewFolderModalOpen(true);
                        }}
                        disabled={!browseStorageId}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 disabled:opacity-40"
                      >
                        <Plus className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>新建文件夹</span>
                      </button>

                      <button
                        type="button"
                        onClick={() =>
                          void handleImportPcFolderToDap({
                            storageId: browseStorageId || undefined,
                            targetRootDir: currentBreadcrumb.relativePath,
                          })
                        }
                        disabled={!browseStorageId || isTransferBusy}
                        className="px-3 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1.5 disabled:opacity-40"
                      >
                        <FolderPlus className="w-3.5 h-3.5" />
                        <span>上传文件夹到此</span>
                      </button>

                      <button
                        type="button"
                        onClick={() =>
                          void handleImportPcFilesToDap({
                            storageId: browseStorageId || undefined,
                            targetRootDir: currentBreadcrumb.relativePath,
                          })
                        }
                        disabled={!browseStorageId || isTransferBusy}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 disabled:opacity-40"
                      >
                        <Upload className="w-3.5 h-3.5 text-[#9BA1AE]" />
                        <span>上传文件到此</span>
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          if (device && browseStorageId) {
                            void loadFolderContents(
                              device.deviceId,
                              browseStorageId,
                              currentBreadcrumb.objectId,
                            );
                          }
                        }}
                        disabled={folderLoading}
                        className="p-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2]"
                        title="刷新当前目录"
                      >
                        <RefreshCw
                          className={`w-3.5 h-3.5 ${folderLoading ? 'animate-spin' : ''}`}
                        />
                      </button>
                    </div>
                  </div>

                  {/* Breadcrumbs */}
                  <div className="px-5 py-2.5 bg-[#0C0D10] border-b border-white/[0.06] flex items-center gap-1 flex-wrap text-[12px]">
                    {breadcrumbs.map((crumb, idx) => {
                      const isLast = idx === breadcrumbs.length - 1;
                      return (
                        <React.Fragment key={`${crumb.objectId ?? 'root'}-${idx}`}>
                          {idx > 0 && <ChevronRight className="w-3.5 h-3.5 text-[#636978]" />}
                          <button
                            type="button"
                            onClick={() => {
                              if (!isLast) setBreadcrumbs((prev) => prev.slice(0, idx + 1));
                            }}
                            className={`px-1.5 py-0.5 rounded font-mono transition-colors ${
                              isLast
                                ? 'text-[#D4A853] font-medium cursor-default'
                                : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06]'
                            }`}
                          >
                            {crumb.name}
                          </button>
                        </React.Fragment>
                      );
                    })}
                  </div>

                  {/* Directory Entries */}
                  {folderLoading ? (
                    <div className="py-16 flex items-center justify-center gap-2 text-[#9BA1AE] text-[13px]">
                      <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                      <span>读取目录中...</span>
                    </div>
                  ) : folderError ? (
                    <div className="p-6 text-center space-y-3">
                      <div className="inline-flex items-center justify-center gap-2 text-[13px] text-rose-300">
                        <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0" />
                        <span>{folderError}</span>
                      </div>
                      <div className="flex items-center justify-center flex-wrap gap-2">
                        <button
                          type="button"
                          onClick={() => {
                            if (device && browseStorageId) {
                              void loadFolderContents(
                                device.deviceId,
                                browseStorageId,
                                currentBreadcrumb.objectId,
                              );
                            }
                          }}
                          className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px]"
                        >
                          重试读取
                        </button>
                        {breadcrumbs.length > 1 && (
                          <button
                            type="button"
                            onClick={() =>
                              setBreadcrumbs([
                                { objectId: null, name: '根目录', relativePath: '' },
                              ])
                            }
                            className="px-3.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
                          >
                            返回根目录
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => void handleScanDap(device?.deviceId ?? null)}
                          disabled={isScanningAny}
                          className="px-3.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] disabled:opacity-50"
                        >
                          重新扫描设备
                        </button>
                      </div>
                    </div>
                  ) : folderEntries.length === 0 ? (
                    <div className="py-16 text-center space-y-2 text-[#636978]">
                      <FolderOpen className="w-8 h-8 mx-auto opacity-35" />
                      <p className="text-[15px] font-medium text-[#ECEEF2]">当前目录为空</p>
                    </div>
                  ) : (
                    <div>
                      <div className="px-5 py-2 bg-[#101217] border-b border-white/[0.06] flex items-center justify-between gap-2 text-[11px] text-[#636978]">
                        <button
                          type="button"
                          onClick={folderBatch.toggleAllVisible}
                          className="inline-flex items-center gap-2.5 text-[#9BA1AE] hover:text-[#D4A853] transition-colors"
                        >
                          {folderBatch.allVisibleSelected ? (
                            <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                          ) : (
                            <Square className="w-4 h-4" />
                          )}
                          <span className="font-mono tabular-nums">
                            {folderBatch.allVisibleSelected ? '取消全选' : '全选当前目录'} (
                            {folderEntries.length})
                          </span>
                        </button>
                        <span className="font-mono">按住 Shift 点击可连续范围多选</span>
                      </div>

                      <div className="divide-y divide-white/[0.05]">
                        {folderEntries.map((entry, entryIndex) => {
                          const checked = folderBatch.isSelected(entry.objectId);
                          const matchedTrack = !entry.isDir
                            ? trackByObjectId.get(entry.objectId)
                            : undefined;
                          return (
                            <div
                              key={entry.objectId}
                              onClick={(e) => {
                                if (e.shiftKey || e.ctrlKey || e.metaKey) {
                                  e.preventDefault();
                                  if (e.shiftKey) {
                                    window.getSelection()?.removeAllRanges();
                                  }
                                  folderBatch.toggleItem(entry.objectId, entryIndex, e.shiftKey);
                                  return;
                                }
                                if (entry.isDir) {
                                  setBreadcrumbs((prev) => [
                                    ...prev,
                                    {
                                      objectId: entry.objectId,
                                      name: entry.name,
                                      relativePath: entry.relativePath,
                                    },
                                  ]);
                                } else if (folderBatch.selectedCount > 0) {
                                  folderBatch.toggleItem(entry.objectId, entryIndex, false);
                                }
                              }}
                              onContextMenu={(e) => {
                                if (matchedTrack) {
                                  openDapTrackContextMenu(e, matchedTrack, () =>
                                    void handlePlayFolderTrack(matchedTrack),
                                  );
                                }
                              }}
                              className={`px-5 py-2.5 flex items-center justify-between gap-3 transition-colors ${
                                checked
                                  ? 'bg-[#D4A853]/[0.06] cursor-pointer'
                                  : entry.isDir
                                    ? 'hover:bg-white/[0.04] cursor-pointer'
                                    : 'hover:bg-white/[0.025]'
                              }`}
                            >
                              <div className="flex items-center gap-3 min-w-0 flex-1">
                                <button
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    if (e.shiftKey) {
                                      window.getSelection()?.removeAllRanges();
                                    }
                                    folderBatch.toggleItem(entry.objectId, entryIndex, e.shiftKey);
                                  }}
                                  className="text-[#636978] hover:text-[#D4A853] shrink-0"
                                >
                                  {checked ? (
                                    <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                                  ) : (
                                    <Square className="w-4 h-4" />
                                  )}
                                </button>
                                {entry.isDir ? (
                                  <Folder className="w-4 h-4 text-[#D4A853] shrink-0" />
                                ) : entry.isAudio ? (
                                  <FileAudio className="w-4 h-4 text-emerald-400 shrink-0" />
                                ) : (
                                  <FileText className="w-4 h-4 text-[#636978] shrink-0" />
                                )}
                                <span
                                  title={entry.relativePath || entry.name}
                                  className={`text-[13px] truncate ${
                                    entry.isDir ? 'font-medium text-[#ECEEF2]' : 'text-[#9BA1AE]'
                                  }`}
                                >
                                  {entry.name}
                                </span>
                              </div>

                              <div className="flex items-center gap-3 shrink-0">
                                <span className="font-mono text-[12px] tabular-nums text-[#636978] w-20 text-right">
                                  {entry.isDir ? '文件夹' : formatBytes(entry.sizeBytes)}
                                </span>

                                <div className="flex items-center gap-1">
                                  {matchedTrack && (
                                    <>
                                      <button
                                        type="button"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          void handlePlayFolderTrack(matchedTrack);
                                        }}
                                        title="播放音频"
                                        className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#D4A853] hover:bg-white/[0.06]"
                                      >
                                        <Play className="w-3.5 h-3.5 fill-current" />
                                      </button>
                                      <button
                                        type="button"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          handleQueueDapTracks([matchedTrack], 'next');
                                        }}
                                        title="下一首播放"
                                        className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.06]"
                                      >
                                        <ListStart className="w-3.5 h-3.5" />
                                      </button>
                                      <button
                                        type="button"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          handleQueueDapTracks([matchedTrack], 'append');
                                        }}
                                        title="加入播放队列"
                                        className="p-1.5 rounded-lg text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06]"
                                      >
                                        <ListPlus className="w-3.5 h-3.5" />
                                      </button>
                                    </>
                                  )}

                                  <button
                                    type="button"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      void handleExportToLocal([entry.objectId]);
                                    }}
                                    disabled={exportingBusy}
                                    title="导出到本地曲库"
                                    className="p-1.5 rounded-lg text-[#636978] hover:text-emerald-300 hover:bg-white/[0.06] disabled:opacity-40"
                                  >
                                    <ArrowDownToLine className="w-3.5 h-3.5" />
                                  </button>

                                  <button
                                    type="button"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      openDeleteFolderEntryConfirm(entry);
                                    }}
                                    title="删除"
                                    className="p-1.5 rounded-lg text-[#636978] hover:text-rose-400 hover:bg-rose-500/10"
                                  >
                                    <Trash2 className="w-3.5 h-3.5" />
                                  </button>
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>
              </div>
            )}
          </>
        )}
      </div>

      {/* Floating A-Z / Pinyin Album Index Rail */}
      {showAlphaRail && (
        <AlphaIndexRail
          activeBuckets={activeAlphaBuckets}
          currentBucket={
            activeAlphaBucket && activeAlphaBuckets.has(activeAlphaBucket)
              ? activeAlphaBucket
              : null
          }
          onSelectBucket={handleJumpToAlphaBucket}
          className="fixed right-2.5 top-1/2 -translate-y-1/2 z-20"
        />
      )}

      {/* Diff Sync Modal */}
      {diffSyncOpen && (
        <Suspense fallback={null}>
          <DapDiffSyncModal open={diffSyncOpen} onClose={() => setDiffSyncOpen(false)} />
        </Suspense>
      )}

      {/* Wireless Remote Control Drawer */}
      {remoteDrawerOpen && (
        <Suspense fallback={null}>
          <WirelessRemoteDrawer
            open={remoteDrawerOpen}
            deviceId={device?.deviceId ?? null}
            deviceName={device?.name ?? '无线播放器'}
            onClose={() => setRemoteDrawerOpen(false)}
          />
        </Suspense>
      )}

      {/* DAP Deduplication Modal */}
      {dapDedupOpen && (
        <Suspense fallback={null}>
          <DapDedupModal
            open={dapDedupOpen}
            deviceId={device?.deviceId ?? null}
            deviceName={deviceLabel}
            onClose={() => setDapDedupOpen(false)}
            onLocateAlbum={handleLocateDapAlbumFromModal}
          />
        </Suspense>
      )}

      {/* Batch DAP Album Cover Match Modal */}
      {dapCoverRematchOpen && (
        <Suspense fallback={null}>
          <DapBatchCoverRematchModal
            open={dapCoverRematchOpen}
            deviceId={device?.deviceId ?? null}
            deviceName={deviceLabel}
            onClose={() => setDapCoverRematchOpen(false)}
            selectedAlbums={selectedDapAlbums}
            totalAlbumCount={dapSnapshot.totalAlbums || dapSnapshot.albums.length}
            missingCoverCount={missingCoverCount}
          />
        </Suspense>
      )}

      {/* Cover Manager Modal (Portable Player) */}
      {coverTarget && (
        <Suspense fallback={null}>
          <CoverManagerModal target={coverTarget} onClose={() => setCoverTarget(null)} />
        </Suspense>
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

      {/* ====================================================================
          MODAL 1: EDIT TRACK
         ==================================================================== */}
      {editingTrack && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !savingTrack) setEditingTrack(null);
          }}
        >
          <form
            onSubmit={handleSubmitEditTrack}
            className="w-full max-w-[500px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="min-w-0">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">编辑曲目信息与标签</h3>
                <p
                  title={`/${editingTrack.relativePath || editingTrack.fileName}`}
                  className="text-[11px] font-mono text-[#636978] truncate max-w-[380px] mt-0.5"
                >
                  /{editingTrack.relativePath || editingTrack.fileName}
                </p>
              </div>
              <button
                type="button"
                disabled={savingTrack}
                onClick={() => setEditingTrack(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] shrink-0"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-3.5 overflow-y-auto flex-1 min-h-0">
              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">文件名</label>
                <input
                  type="text"
                  value={trackForm.newFileName}
                  onChange={(e) =>
                    setTrackForm((f) => ({ ...f, newFileName: e.target.value }))
                  }
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                />
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <div className="space-y-1">
                  <label className="block text-[12px] font-medium text-[#9BA1AE]">曲目标题</label>
                  <input
                    type="text"
                    value={trackForm.title}
                    onChange={(e) => setTrackForm((f) => ({ ...f, title: e.target.value }))}
                    className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                  />
                </div>
                <div className="space-y-1">
                  <label className="block text-[12px] font-medium text-[#9BA1AE]">艺人</label>
                  <input
                    type="text"
                    value={trackForm.artist}
                    onChange={(e) => setTrackForm((f) => ({ ...f, artist: e.target.value }))}
                    className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                  />
                </div>
              </div>

              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">所属专辑</label>
                <input
                  type="text"
                  value={trackForm.album}
                  onChange={(e) => setTrackForm((f) => ({ ...f, album: e.target.value }))}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                />
              </div>

              <div className="grid grid-cols-2 gap-3">
                <div className="space-y-1">
                  <label className="block text-[12px] font-medium text-[#9BA1AE]">音轨号</label>
                  <input
                    type="number"
                    min={0}
                    value={trackForm.trackNo}
                    onChange={(e) => setTrackForm((f) => ({ ...f, trackNo: e.target.value }))}
                    className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2]"
                  />
                </div>
                <div className="space-y-1">
                  <label className="block text-[12px] font-medium text-[#9BA1AE]">碟片号</label>
                  <input
                    type="number"
                    min={0}
                    value={trackForm.discNo}
                    onChange={(e) => setTrackForm((f) => ({ ...f, discNo: e.target.value }))}
                    className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2]"
                  />
                </div>
              </div>

              <p className="text-[11px] text-[#636978] leading-relaxed">
                支持 FLAC / WAV / DSF / MP3 / M4A 内嵌标签写入
              </p>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={savingTrack}
                onClick={() => setEditingTrack(null)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={savingTrack}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {savingTrack ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Check className="w-3.5 h-3.5" />
                )}
                <span>{savingTrack ? '写入中...' : '保存'}</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* ====================================================================
          MODAL 2: EDIT ALBUM
         ==================================================================== */}
      {editingAlbum && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !savingAlbum) setEditingAlbum(null);
          }}
        >
          <form
            onSubmit={handleSubmitEditAlbum}
            className="w-full max-w-[500px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="min-w-0">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">编辑专辑信息</h3>
                <p
                  title={`/${editingAlbum.relativePath || editingAlbum.folderName}`}
                  className="text-[11px] font-mono tabular-nums text-[#636978] truncate max-w-[380px] mt-0.5"
                >
                  /{editingAlbum.relativePath || editingAlbum.folderName} · {editingAlbum.trackCount}{' '}
                  首 ({formatBytes(editingAlbum.totalBytes)})
                </p>
              </div>
              <button
                type="button"
                disabled={savingAlbum}
                onClick={() => setEditingAlbum(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] shrink-0"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-3.5 overflow-y-auto flex-1 min-h-0">
              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">
                  专辑文件夹名称
                </label>
                <input
                  type="text"
                  value={albumForm.newFolderName}
                  onChange={(e) =>
                    setAlbumForm((f) => ({ ...f, newFolderName: e.target.value }))
                  }
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2]"
                />
              </div>

              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">专辑标题</label>
                <input
                  type="text"
                  value={albumForm.albumTitle}
                  onChange={(e) => setAlbumForm((f) => ({ ...f, albumTitle: e.target.value }))}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                />
              </div>

              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">专辑艺人</label>
                <input
                  type="text"
                  value={albumForm.artist}
                  onChange={(e) => setAlbumForm((f) => ({ ...f, artist: e.target.value }))}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
                />
              </div>

              <label className="flex items-start gap-2.5 p-3.5 rounded-lg bg-[#161920] cursor-pointer">
                <input
                  type="checkbox"
                  checked={albumForm.updateEmbeddedTags}
                  onChange={(e) =>
                    setAlbumForm((f) => ({ ...f, updateEmbeddedTags: e.target.checked }))
                  }
                  className="mt-0.5 w-4 h-4 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5">
                  <span className="block text-[13px] font-medium tabular-nums text-[#ECEEF2]">
                    同步更新专辑内 {editingAlbum.trackCount} 首曲目的内嵌标签
                  </span>
                  <span className="block text-[11px] text-[#636978]">
                    使播放器端曲库同步按新的专辑名与艺人归类
                  </span>
                </div>
              </label>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={savingAlbum}
                onClick={() => setEditingAlbum(null)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={savingAlbum}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {savingAlbum ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Check className="w-3.5 h-3.5" />
                )}
                <span>{savingAlbum ? '保存中...' : '保存'}</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* ====================================================================
          MODAL 3: NEW FOLDER MODAL
         ==================================================================== */}
      {newFolderModalOpen && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !creatingFolder) setNewFolderModalOpen(false);
          }}
        >
          <form
            onSubmit={handleCreateFolder}
            className="w-full max-w-[420px] rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2]">新建文件夹</h3>
              <button
                type="button"
                disabled={creatingFolder}
                onClick={() => setNewFolderModalOpen(false)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2]"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
            <div className="p-5 space-y-3">
              <p
                title={`/${currentBreadcrumb.relativePath || '(根目录)'}`}
                className="text-[12px] font-mono text-[#636978] truncate"
              >
                位置：/{currentBreadcrumb.relativePath || '(根目录)'}
              </p>
              <input
                type="text"
                autoFocus
                value={newFolderName}
                onChange={(e) => setNewFolderName(e.target.value)}
                placeholder="输入新文件夹名称"
                className="w-full px-3.5 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2]"
              />
            </div>
            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={creatingFolder}
                onClick={() => setNewFolderModalOpen(false)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={creatingFolder || !newFolderName.trim()}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {creatingFolder ? <Loader2 className="w-3.5 h-3.5 animate-spin" /> : null}
                <span>创建</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* ====================================================================
          MODAL 3.5: BATCH UNIFY ALBUMS ARTIST MODAL
         ==================================================================== */}
      {batchArtistModalOpen && selectedDapAlbums.length > 0 && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !savingBatchArtist) {
              setBatchArtistModalOpen(false);
            }
          }}
        >
          <form
            onSubmit={handleSubmitBatchArtist}
            className="w-full max-w-[460px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="min-w-0">
                <h3 className="text-[15px] font-semibold text-[#ECEEF2]">批量统一专辑艺人</h3>
                <p className="text-[11px] font-mono tabular-nums text-[#636978] mt-0.5">
                  已选 {selectedDapAlbums.length} 张专辑 · 共 {selectedAlbumsTrackCount} 首曲目 (
                  {formatBytes(selectedAlbumsBytes)})
                </p>
              </div>
              <button
                type="button"
                disabled={savingBatchArtist}
                onClick={() => setBatchArtistModalOpen(false)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] shrink-0"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-3.5 overflow-y-auto flex-1 min-h-0">
              {selectedAlbumsCandidateArtists.length > 0 && (
                <div className="space-y-1.5">
                  <span className="block text-[11px] font-medium text-[#636978]">
                    快速选用所选专辑现有艺人
                  </span>
                  <div className="flex items-center gap-1.5 flex-wrap">
                    {selectedAlbumsCandidateArtists.map((candidate) => (
                      <button
                        key={candidate}
                        type="button"
                        onClick={() => setBatchArtistInput(candidate)}
                        className={`px-2 py-1 rounded-md text-[12px] transition-colors ${
                          batchArtistInput === candidate
                            ? 'bg-[#D4A853]/16 text-[#D4A853]'
                            : 'bg-[#161920] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                        }`}
                      >
                        {candidate}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              <div className="space-y-1">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">
                  统一艺人名称
                </label>
                <input
                  type="text"
                  autoFocus
                  value={batchArtistInput}
                  onChange={(e) => setBatchArtistInput(e.target.value)}
                  placeholder="输入统一后的专辑艺人名称"
                  className="w-full px-3.5 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
                />
              </div>

              <label className="flex items-start gap-2.5 p-3.5 rounded-lg bg-[#161920] cursor-pointer">
                <input
                  type="checkbox"
                  checked={batchArtistUpdateEmbedded}
                  onChange={(e) => setBatchArtistUpdateEmbedded(e.target.checked)}
                  className="mt-0.5 w-4 h-4 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5">
                  <span className="block text-[13px] font-medium tabular-nums text-[#ECEEF2]">
                    同步更新所选专辑内共 {selectedAlbumsTrackCount} 首曲目的内嵌标签
                  </span>
                  <span className="block text-[11px] text-[#636978]">
                    逐张专辑安全写入（支持随时在顶部进度条安全停止，保护 MTP 通道）
                  </span>
                </div>
              </label>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={savingBatchArtist}
                onClick={() => setBatchArtistModalOpen(false)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={savingBatchArtist}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {savingBatchArtist ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Check className="w-3.5 h-3.5" />
                )}
                <span>{savingBatchArtist ? '批量写入中...' : '确认批量更新'}</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* ====================================================================
          MODAL 4: DELETE CONFIRMATION MODAL
         ==================================================================== */}
      {deleteConfirm && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !deleting) setDeleteConfirm(null);
          }}
        >
          <div className="w-full max-w-[480px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-rose-500/25 shadow-2xl overflow-hidden">
            <div className="px-5 py-4 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="flex items-center gap-3 min-w-0">
                <div className="w-9 h-9 rounded-lg bg-rose-500/12 border border-rose-500/30 text-rose-400 flex items-center justify-center shrink-0">
                  <AlertTriangle className="w-4 h-4" />
                </div>
                <div className="min-w-0">
                  <h3
                    title={deleteConfirm.title}
                    className="text-[15px] font-semibold tabular-nums text-[#ECEEF2] truncate"
                  >
                    {deleteConfirm.title}
                  </h3>
                  <p className="text-[12px] text-rose-300/90">
                    将直接从{deviceLabel}存储永久删除，无法恢复
                  </p>
                </div>
              </div>
              <button
                type="button"
                disabled={deleting}
                onClick={() => setDeleteConfirm(null)}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2]"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-4 overflow-y-auto flex-1 min-h-0">
              <div className="px-3.5 py-2.5 rounded-lg bg-rose-500/[0.08] text-[12px] space-y-1.5">
                {typeof deleteConfirm.trackCount === 'number' && deleteConfirm.trackCount > 0 && (
                  <div className="flex items-center justify-between">
                    <span className="text-rose-200">包含曲目总数</span>
                    <span className="font-mono font-medium tabular-nums text-rose-300">
                      {deleteConfirm.trackCount} 首
                    </span>
                  </div>
                )}
                <div className="flex items-center justify-between">
                  <span className="text-rose-200">预计释放空间</span>
                  <span className="font-mono font-medium tabular-nums text-rose-300">
                    {deleteConfirm.freedBytes > 0
                      ? formatBytes(deleteConfirm.freedBytes)
                      : '计算中 / 文件夹'}
                  </span>
                </div>
              </div>

              <div className="space-y-1.5">
                <span className="text-[11px] font-medium tabular-nums text-[#9BA1AE]">
                  目标路径（共 {deleteConfirm.paths.length} 项）
                </span>
                <div className="max-h-[180px] overflow-y-auto rounded-lg bg-[#0C0D10] p-3 space-y-1.5">
                  {deleteConfirm.paths.map((p, idx) => (
                    <p
                      key={`${p}-${idx}`}
                      className="text-[12px] font-mono text-[#9BA1AE] break-all"
                    >
                      {p}
                    </p>
                  ))}
                </div>
              </div>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={deleting}
                onClick={() => setDeleteConfirm(null)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="button"
                disabled={deleting}
                onClick={() => void handleConfirmDelete()}
                className="px-4 py-1.5 rounded-lg bg-rose-600 hover:bg-rose-500 text-white font-medium text-[12px] inline-flex items-center gap-1.5 disabled:opacity-60"
              >
                {deleting ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Trash2 className="w-3.5 h-3.5" />
                )}
                <span>{deleting ? '删除中...' : '确认永久删除'}</span>
              </button>
            </div>
          </div>
        </div>
      )}

      {/* ====================================================================
          MODAL 5: WIRELESS LAN DAP DISCOVERY & 4-DIGIT PIN PAIRING MODAL
         ==================================================================== */}
      {lanModalOpen && (
        <div
          role="dialog"
          aria-modal="true"
          data-top-modal="true"
          aria-label="连接无线播放器"
          className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
          onClick={(e) => {
            if (e.target === e.currentTarget && !lanPairing && !lanConnectingId) {
              setLanModalOpen(false);
            }
          }}
        >
          <form
            onSubmit={handleSubmitLanPair}
            className="w-full max-w-[520px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
          >
            <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
              <div className="flex items-center gap-2 min-w-0">
                <Wifi className="w-4 h-4 text-emerald-400 shrink-0" />
                <h3 className="text-[15px] font-semibold text-[#ECEEF2] truncate">
                  连接无线播放器
                </h3>
              </div>
              <button
                type="button"
                disabled={lanPairing || lanConnectingId !== null}
                onClick={() => setLanModalOpen(false)}
                aria-label="关闭无线播放器连接窗口"
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] shrink-0"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            <div className="p-5 space-y-4 overflow-y-auto flex-1 min-h-0">
              {/* Discovered LAN Devices */}
              <div className="space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[#9BA1AE] inline-flex items-center gap-1.5">
                    <span>局域网设备</span>
                    {lanDiscoveredDaps.length > 0 && (
                      <span className="font-mono text-[11px] tabular-nums text-[#636978]">
                        {lanDiscoveredDaps.length}
                      </span>
                    )}
                  </span>

                  <button
                    type="button"
                    onClick={() => void discoverLanDaps()}
                    disabled={lanDiscovering}
                    className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[11px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                  >
                    <RefreshCw
                      className={`w-3 h-3 text-emerald-400 ${lanDiscovering ? 'animate-spin' : ''}`}
                    />
                    <span>{lanDiscovering ? '发现中...' : '重新发现'}</span>
                  </button>
                </div>

                <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] divide-y divide-white/[0.06] overflow-hidden">
                  {lanDiscovering && lanDiscoveredDaps.length === 0 ? (
                    <div className="py-6 flex items-center justify-center gap-2 text-[12px] text-[#9BA1AE]">
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-emerald-400" />
                      <span>正在发现局域网设备...</span>
                    </div>
                  ) : lanDiscoveredDaps.length === 0 ? (
                    <div className="py-5 px-4 text-center text-[12px] text-[#636978]">
                      未发现局域网设备，可在下方手动输入 IP 与配对码
                    </div>
                  ) : (
                    lanDiscoveredDaps.map((item) => {
                      const isRowSelected = lanSelectedDeviceId === item.deviceId;
                      const isRowConnecting = lanConnectingId === item.deviceId;
                      return (
                        <div
                          key={item.deviceId}
                          onClick={() => {
                            setLanIpInput(item.ip);
                            setLanPortInput(String(item.httpPort || 28920));
                            setLanDeviceNameInput(item.deviceName);
                            setLanSelectedDeviceId(item.deviceId);
                            setLanError(null);
                            if (!item.paired) {
                              setLanPinPromptHint(`请输入「${item.deviceName}」上的 4 位配对码`);
                              window.requestAnimationFrame(() => {
                                lanPinInputRef.current?.focus();
                              });
                            } else {
                              setLanPinPromptHint(null);
                            }
                          }}
                          className={`px-3.5 py-2.5 flex items-center justify-between gap-3 transition-colors cursor-pointer ${
                            isRowSelected ? 'bg-[#D4A853]/[0.07]' : 'hover:bg-white/[0.03]'
                          }`}
                        >
                          <div className="flex items-center gap-2.5 min-w-0 flex-1">
                            <Wifi className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-2 min-w-0">
                                <span
                                  title={item.deviceName}
                                  className="text-[13px] font-medium text-[#ECEEF2] truncate"
                                >
                                  {item.deviceName}
                                </span>
                                {item.paired && (
                                  <span className="text-[11px] text-emerald-300/90 shrink-0">
                                    已配对
                                  </span>
                                )}
                              </div>
                              <p className="text-[11px] font-mono tabular-nums text-[#636978] truncate">
                                {item.ip}:{item.httpPort}
                              </p>
                            </div>
                          </div>

                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleConnectDiscoveredLan(item);
                            }}
                            disabled={lanPairing || lanConnectingId !== null}
                            className="px-3 py-1 rounded-md bg-white/[0.06] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215] border border-white/[0.08] hover:border-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors shrink-0 disabled:opacity-45"
                          >
                            {isRowConnecting && <Loader2 className="w-3 h-3 animate-spin" />}
                            <span>{isRowConnecting ? '连接中' : '连接'}</span>
                          </button>
                        </div>
                      );
                    })
                  )}
                </div>
              </div>

              {/* Manual Connection & 4-Digit PIN Row */}
              <div className="pt-3 border-t border-white/[0.07] space-y-2.5">
                {lanPinPromptHint && (
                  <p className="text-[12px] text-[#D4A853] leading-snug">{lanPinPromptHint}</p>
                )}

                {lanError && (
                  <div className="px-3 py-2 rounded-lg bg-rose-500/10 border border-rose-500/25 text-[12px] text-rose-300 flex items-center gap-2">
                    <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
                    <span className="min-w-0 break-all">{lanError}</span>
                  </div>
                )}

                <div className="grid grid-cols-12 gap-2.5 items-end">
                  <div className="col-span-5 space-y-1">
                    <label className="block text-[11px] font-medium text-[#9BA1AE]">
                      IP 地址
                    </label>
                    <input
                      ref={lanIpInputRef}
                      type="text"
                      value={lanIpInput}
                      onChange={(e) => {
                        setLanIpInput(e.target.value);
                        setLanError(null);
                      }}
                      placeholder="192.168.1.100"
                      className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978]"
                    />
                  </div>

                  <div className="col-span-3 space-y-1">
                    <label className="block text-[11px] font-medium text-[#9BA1AE]">端口</label>
                    <input
                      type="text"
                      inputMode="numeric"
                      value={lanPortInput}
                      onChange={(e) => {
                        setLanPortInput(e.target.value.replace(/[^\d]/g, '').slice(0, 5));
                        setLanError(null);
                      }}
                      placeholder="28920"
                      className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978]"
                    />
                  </div>

                  <div className="col-span-4 space-y-1">
                    <label className="block text-[11px] font-medium text-[#9BA1AE]">
                      4 位配对码
                    </label>
                    <input
                      ref={lanPinInputRef}
                      type="text"
                      inputMode="numeric"
                      maxLength={4}
                      value={lanPinInput}
                      onChange={(e) => {
                        setLanPinInput(e.target.value.replace(/\s+/g, '').slice(0, 4));
                        setLanError(null);
                      }}
                      placeholder="0000"
                      className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums tracking-widest text-center text-[#ECEEF2] placeholder:text-[#636978]"
                    />
                  </div>
                </div>
              </div>

              {/* Desktop Home LAN Media Sharing Card inside Wireless Panel */}
              <div className="pt-3 border-t border-white/[0.07]">
                <PcLanShareCard
                  status={pcLanStatus}
                  busy={pcLanBusy}
                  defaultExpanded={Boolean(pcLanStatus?.running)}
                  onToggle={(enabled) => void setPcLanShareEnabled(enabled)}
                  onRegeneratePin={() => void regeneratePcLanPin()}
                  onCopyFailed={() => pushToast({ tone: 'warning', title: '复制地址失败' })}
                />
              </div>
            </div>

            <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={lanPairing || lanConnectingId !== null}
                onClick={() => setLanModalOpen(false)}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px]"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={
                  lanPairing ||
                  lanConnectingId !== null ||
                  !lanIpInput.trim() ||
                  lanPinInput.trim().length !== 4
                }
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                {lanPairing ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Wifi className="w-3.5 h-3.5" />
                )}
                <span>{lanPairing ? '配对中...' : '配对并连接'}</span>
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
};
