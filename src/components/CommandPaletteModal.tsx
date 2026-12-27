import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowUpCircle,
  AudioWaveform,
  BookOpen,
  CornerDownLeft,
  Crosshair,
  Disc3,
  Download,
  GitCompare,
  Globe,
  Library,
  ListMusic,
  Loader2,
  Music2,
  Play,
  RefreshCw,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Smartphone,
  X,
} from 'lucide-react';
import type { DapAlbum, DapTrack, LocalAlbum, LocalTrack } from '../types/ipc';
import {
  formatAudioSpec,
  formatDuration,
  isTauriRuntime,
  parseIpcError,
  resolveCoverSrc,
  tauriApi,
} from '../api/tauri';
import { useAppStore } from '../store/useAppStore';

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

type PaletteEntryKind =
  | 'local-album'
  | 'local-track'
  | 'dap-album'
  | 'dap-track'
  | 'optical-track'
  | 'online-search'
  | 'command';

interface PaletteEntry {
  id: string;
  kind: PaletteEntryKind;
  title: string;
  subtitle: string;
  coverSrc?: string | null;
  icon?: React.ComponentType<{ className?: string }>;
  badge?: string;
  badgeTone?: 'gold' | 'emerald' | 'neutral';
  metaPrimary?: string;
  metaSecondary?: string;
  onSelect: () => void;
  secondaryAction?: {
    label: string;
    title?: string;
    icon?: React.ComponentType<{ className?: string }>;
    onClick: () => void;
  };
}

interface PaletteSection {
  id: string;
  title: string;
  countLabel?: string;
  loading?: boolean;
  items: PaletteEntry[];
}

interface QuickCommandSpec {
  id: string;
  label: string;
  subtitle: string;
  keywords: string[];
  icon: React.ComponentType<{ className?: string }>;
  badge?: string;
  badgeTone?: 'gold' | 'emerald' | 'neutral';
  run: () => void;
}

function normalizeTokens(raw: string): string[] {
  return raw
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
}

function computeMatchScore(
  tokens: string[],
  fields: Array<string | null | undefined>,
): number {
  if (tokens.length === 0) return 0;
  const lowered = fields.map((f) => (f || '').toLowerCase());
  const joined = lowered.join(' ');
  for (const token of tokens) {
    if (!joined.includes(token)) return -1;
  }

  const fullQuery = tokens.join(' ');
  const primary = lowered[0] || '';
  const secondary = lowered[1] || '';

  let score = 10;
  if (primary === fullQuery) score += 100;
  else if (primary.startsWith(fullQuery)) score += 60;
  else if (primary.includes(fullQuery)) score += 35;

  if (secondary === fullQuery) score += 50;
  else if (secondary.startsWith(fullQuery)) score += 30;
  else if (secondary.includes(fullQuery)) score += 15;

  return score;
}

export const CommandPaletteModal: React.FC = () => {
  const commandPaletteOpen = useAppStore((s) => s.commandPaletteOpen);
  const setCommandPaletteOpen = useAppStore((s) => s.setCommandPaletteOpen);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const dapSnapshot = useAppStore((s) => s.dapSnapshot);
  const playbackBitPerfect = useAppStore((s) => s.playback.bitPerfectMode);
  const settingsBitPerfect = useAppStore((s) => s.settings.bitPerfectMode);

  const searchCatalog = useAppStore((s) => s.searchCatalog);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const playAlbum = useAppStore((s) => s.playAlbum);
  const playTrack = useAppStore((s) => s.playTrack);
  const playDapAlbum = useAppStore((s) => s.playDapAlbum);
  const playDapTrack = useAppStore((s) => s.playDapTrack);
  const opticalSnapshot = useAppStore((s) => s.opticalSnapshot);
  const playOpticalDisc = useAppStore((s) => s.playOpticalDisc);
  const playOpticalTracks = useAppStore((s) => s.playOpticalTracks);
  const ejectOpticalDisc = useAppStore((s) => s.ejectOpticalDisc);
  const openOpticalRipModal = useAppStore((s) => s.openOpticalRipModal);
  const scanLibraryAll = useAppStore((s) => s.scanLibraryAll);
  const runOneClickUpdate = useAppStore((s) => s.runOneClickUpdate);
  const setBitPerfectMode = useAppStore((s) => s.setBitPerfectMode);
  const setNowPlayingOpen = useAppStore((s) => s.setNowPlayingOpen);
  const setBatchPurityModalOpen = useAppStore((s) => s.setBatchPurityModalOpen);
  const setDuplicateEditionsModalOpen = useAppStore((s) => s.setDuplicateEditionsModalOpen);
  const setCoverRematchModalOpen = useAppStore((s) => s.setCoverRematchModalOpen);
  const retryAllFailedTasks = useAppStore((s) => s.retryAllFailedTasks);
  const clearPlayedQueue = useAppStore((s) => s.clearPlayedQueue);
  const deduplicateQueue = useAppStore((s) => s.deduplicateQueue);
  const failedTaskCount = useAppStore((s) =>
    s.tasks.reduce((acc, task) => (task.stage === 'Failed' ? acc + 1 : acc), 0),
  );
  const queueLength = useAppStore((s) => s.playback.queue.length);
  const queueIndex = useAppStore((s) => s.playback.queueIndex);

  const [rawQuery, setRawQuery] = useState('');
  const [debouncedQuery, setDebouncedQuery] = useState('');
  const [localTracks, setLocalTracks] = useState<LocalTrack[]>([]);
  const [tracksLoading, setTracksLoading] = useState(false);
  const [tracksError, setTracksError] = useState<string | null>(null);
  const [tracksRetryToken, setTracksRetryToken] = useState(0);
  const [activeIndex, setActiveIndex] = useState(0);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Map<number, HTMLButtonElement>>(new Map());
  const requestSeqRef = useRef(0);
  const navSourceRef = useRef<'keyboard' | 'pointer'>('keyboard');

  const bitPerfectEnabled = playbackBitPerfect ?? settingsBitPerfect ?? true;
  const dapDevice = dapSnapshot.device;
  const dapConnected = Boolean(dapDevice && dapDevice.connected);
  const opticalDiscLoaded = Boolean(
    opticalSnapshot &&
      (opticalSnapshot.state === 'audioCd' || opticalSnapshot.state === 'dataDisc'),
  );
  const opticalHasDrive = (opticalSnapshot?.drives?.length ?? 0) > 0;

  const closePalette = useCallback(() => {
    setCommandPaletteOpen(false);
  }, [setCommandPaletteOpen]);

  // Reset state and auto-focus input whenever palette opens/closes
  useEffect(() => {
    if (!commandPaletteOpen) {
      setRawQuery('');
      setDebouncedQuery('');
      setLocalTracks([]);
      setTracksLoading(false);
      setTracksError(null);
      setActiveIndex(0);
      return;
    }

    setActiveIndex(0);
    const rafId = window.requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [commandPaletteOpen]);

  // Global Escape handler while palette is open (capture phase, top-most stack safe)
  useEffect(() => {
    if (!commandPaletteOpen) return;
    const handleWindowKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        closePalette();
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown, true);
    return () => window.removeEventListener('keydown', handleWindowKeyDown, true);
  }, [commandPaletteOpen, closePalette]);

  // 150ms debounce for cross-library search
  useEffect(() => {
    if (!commandPaletteOpen) return;
    const trimmed = rawQuery.trim();
    if (!trimmed) {
      setDebouncedQuery('');
      return;
    }
    const timer = window.setTimeout(() => {
      setDebouncedQuery(trimmed);
    }, 150);
    return () => window.clearTimeout(timer);
  }, [rawQuery, commandPaletteOpen]);

  // Fetch matching local tracks via Tauri IPC when debouncedQuery >= 1 char
  useEffect(() => {
    if (!commandPaletteOpen || debouncedQuery.length < 1) {
      requestSeqRef.current += 1;
      setLocalTracks([]);
      setTracksLoading(false);
      setTracksError(null);
      return;
    }

    if (!isTauriRuntime()) {
      setLocalTracks([]);
      setTracksLoading(false);
      setTracksError(null);
      return;
    }

    const seq = ++requestSeqRef.current;
    setTracksLoading(true);
    setTracksError(null);

    void tauriApi
      .libraryListAllTracks(debouncedQuery, 12)
      .then((rows) => {
        if (requestSeqRef.current !== seq) return;
        setLocalTracks(Array.isArray(rows) ? rows.slice(0, 12) : []);
        setTracksError(null);
      })
      .catch((err) => {
        if (requestSeqRef.current !== seq) return;
        setLocalTracks([]);
        setTracksError(parseIpcError(err).message);
      })
      .finally(() => {
        if (requestSeqRef.current === seq) {
          setTracksLoading(false);
        }
      });
  }, [commandPaletteOpen, debouncedQuery, tracksRetryToken]);

  const localAlbumById = useMemo(() => {
    const map = new Map<string, LocalAlbum>();
    if (!commandPaletteOpen) return map;
    for (const album of localAlbums) {
      map.set(album.id, album);
    }
    return map;
  }, [commandPaletteOpen, localAlbums]);

  const missingCoverCount = useMemo(
    () => localAlbums.reduce((acc, a) => (!a.coverPath ? acc + 1 : acc), 0),
    [localAlbums],
  );

  const dapMissingCoverCount = useMemo(
    () =>
      dapSnapshot.albums.reduce(
        (acc, a) => (!a.coverPath || !a.coverPath.trim() ? acc + 1 : acc),
        0,
      ),
    [dapSnapshot.albums],
  );

  const quickCommands = useMemo<QuickCommandSpec[]>(() => {
    const discCommands: QuickCommandSpec[] =
      opticalDiscLoaded && opticalSnapshot
        ? [
            {
              id: 'cmd-optical-play-disc',
              label: `播放光盘《${opticalSnapshot.albumTitle || 'Audio CD'}》`,
              subtitle: `${opticalSnapshot.artist || '未知艺人'} · ${opticalSnapshot.trackCount} 首 · ${
                opticalSnapshot.formatBadge ||
                (opticalSnapshot.state === 'audioCd'
                  ? 'CD-DA · 16-bit / 44.1 kHz'
                  : '数据光盘')
              }`,
              keywords: [
                'optical',
                'cd',
                'cdda',
                'dvd',
                'disc',
                'play',
                '整碟',
                '播放',
                '当前',
                '光盘',
                '光驱',
                opticalSnapshot.albumTitle || '',
                opticalSnapshot.artist || '',
              ].filter(Boolean),
              icon: Play,
              badge: opticalSnapshot.activeDrive
                ? `光驱 ${opticalSnapshot.activeDrive}`
                : '碟片就绪',
              badgeTone: 'gold',
              run: () => {
                closePalette();
                void playOpticalDisc();
              },
            },
            {
              id: 'cmd-optical-rip-disc',
              label: '光盘抓轨入库',
              subtitle: `将《${opticalSnapshot.albumTitle || '当前光盘'}》提取至本地曲库`,
              keywords: [
                'optical',
                'rip',
                'extract',
                'cdda',
                'wav',
                'cd',
                'disc',
                '抓轨',
                '当前',
                '光盘',
                '光驱',
                '提取',
                '入库',
              ],
              icon: Download,
              badge:
                opticalSnapshot.trackCount > 0 ? `${opticalSnapshot.trackCount} 首` : undefined,
              badgeTone: 'gold',
              run: () => {
                closePalette();
                setWorkspace('optical');
                openOpticalRipModal(null);
              },
            },
            {
              id: 'cmd-optical-eject-disc',
              label: '弹出光盘',
              subtitle: `停止读取并弹出${opticalSnapshot.activeDrive ? ` (${opticalSnapshot.activeDrive})` : ''}碟仓`,
              keywords: [
                'optical',
                'eject',
                'cd',
                'dvd',
                'disc',
                'tray',
                '弹出',
                '光驱',
                '碟片',
                '光盘',
                '退碟',
              ],
              icon: ArrowUpCircle,
              badge: opticalSnapshot.activeDrive || undefined,
              badgeTone: 'neutral',
              run: () => {
                closePalette();
                void ejectOpticalDisc();
              },
            },
          ]
        : [];

    return [
      ...discCommands,
      {
        id: 'cmd-batch-purity-check',
        label: '批量音源检测',
        subtitle: '检测本地曲库有效位深、频谱分布与动态范围',
        keywords: [
          'purity',
          'spectrum',
          'bit',
          'dr',
          'check',
          '批量',
          '音源',
          '检测',
          '位深',
          '频谱',
          '动态范围',
        ],
        icon: AudioWaveform,
        badge: localAlbums.length > 0 ? `${localAlbums.length} 专辑` : undefined,
        badgeTone: 'gold',
        run: () => {
          closePalette();
          setWorkspace('library');
          setBatchPurityModalOpen(true);
        },
      },
      {
        id: 'cmd-duplicate-editions',
        label: '曲库去重',
        subtitle: '检测重复与同曲多版本，默认保留高规格音源',
        keywords: [
          'duplicate',
          'editions',
          'dedup',
          'similar',
          'clean',
          'version',
          'album',
          'track',
          '曲库',
          '去重',
          '相似',
          '精确',
          '多版本',
          '查重',
          '清理',
        ],
        icon: GitCompare,
        badge: localAlbums.length > 0 ? `${localAlbums.length} 专辑` : undefined,
        badgeTone: 'gold',
        run: () => {
          closePalette();
          setWorkspace('library');
          setDuplicateEditionsModalOpen(true);
        },
      },
      {
        id: 'cmd-cover-rematch',
        label: '批量匹配专辑封面',
        subtitle: '匹配缺失或错误封面并更新本地曲库',
        keywords: [
          'cover',
          'artwork',
          'rematch',
          'itunes',
          'apple',
          'musicbrainz',
          'album',
          '曲库',
          '专辑',
          '封面',
          '匹配',
          '重匹配',
          '补全',
          '更换封面',
        ],
        icon: Crosshair,
        badge:
          missingCoverCount > 0
            ? `缺封面 ${missingCoverCount}`
            : localAlbums.length > 0
              ? `${localAlbums.length} 专辑`
              : undefined,
        badgeTone: 'gold',
        run: () => {
          closePalette();
          setWorkspace('library');
          setCoverRematchModalOpen(true);
        },
      },
      {
        id: 'cmd-dap-dedup',
        label: '播放器去重',
        subtitle:
          dapConnected && dapDevice
            ? `已连接 ${dapDevice.name} · 检测重复与同曲多版本，默认保留高规格音源`
            : '检测播放器存储内重复与同曲多版本音源',
        keywords: [
          'dap',
          'player',
          'fiio',
          'mtp',
          'tf',
          'duplicate',
          'dedup',
          'similar',
          'clean',
          '播放器',
          '随身',
          '去重',
          '多版本',
          '精确',
          '相似',
        ],
        icon: GitCompare,
        badge: dapConnected
          ? dapSnapshot.totalTracks > 0
            ? `${dapSnapshot.totalTracks} 首`
            : '已连接'
          : undefined,
        badgeTone: dapConnected ? 'emerald' : 'neutral',
        run: () => {
          closePalette();
          useAppStore.getState().setPendingDapToolModal('dedup');
          setWorkspace('dap');
        },
      },
      {
        id: 'cmd-dap-cover-rematch',
        label: '播放器：批量匹配专辑封面',
        subtitle:
          dapConnected && dapDevice
            ? `已连接 ${dapDevice.name} · 匹配专辑封面并同步至播放器`
            : '匹配播放器专辑封面并写入设备目录',
        keywords: [
          'dap',
          'player',
          'fiio',
          'mtp',
          'tf',
          'cover',
          'artwork',
          'rematch',
          '播放器',
          '随身',
          '专辑',
          '封面',
          '匹配',
          '重匹配',
        ],
        icon: Crosshair,
        badge: dapConnected
          ? dapMissingCoverCount > 0
            ? `缺封面 ${dapMissingCoverCount}`
            : dapSnapshot.totalAlbums > 0
              ? `${dapSnapshot.totalAlbums} 专辑`
              : '已连接'
          : undefined,
        badgeTone: dapMissingCoverCount > 0 ? 'gold' : dapConnected ? 'emerald' : 'neutral',
        run: () => {
          closePalette();
          useAppStore.getState().setPendingDapToolModal('coverRematch');
          setWorkspace('dap');
        },
      },
      {
        id: 'cmd-retry-failed-tasks',
        label: '重试全部失败任务',
        subtitle:
          failedTaskCount > 0
            ? `当前有 ${failedTaskCount} 个失败下载任务`
            : '重新启动下载队列中失败的任务',
        keywords: [
          'retry',
          'failed',
          'download',
          'tasks',
          'pipeline',
          '重试',
          '全部',
          '失败',
          '下载',
          '任务',
        ],
        icon: RotateCcw,
        badge: failedTaskCount > 0 ? `${failedTaskCount} 失败` : undefined,
        badgeTone: failedTaskCount > 0 ? 'gold' : 'neutral',
        run: () => {
          closePalette();
          void retryAllFailedTasks();
        },
      },
      {
        id: 'cmd-clean-dedup-queue',
        label: '清理播放队列历史并去重',
        subtitle:
          queueLength > 0
            ? `当前队列 ${queueLength} 首${queueIndex > 0 ? ` · 已播 ${queueIndex} 首` : ''} · 移除已播记录与重复曲目`
            : '移除已播记录并剔除队列重复曲目',
        keywords: [
          'queue',
          'clean',
          'clear',
          'played',
          'history',
          'dedup',
          'deduplicate',
          '清理',
          '播放队列',
          '队列',
          '已播',
          '历史',
          '去重',
        ],
        icon: ListMusic,
        badge: queueIndex > 0 ? `已播 ${queueIndex}` : undefined,
        badgeTone: 'neutral',
        run: () => {
          closePalette();
          void (async () => {
            await clearPlayedQueue();
            await deduplicateQueue();
          })();
        },
      },
      {
        id: 'cmd-scan-library',
        label: '扫描本地曲库',
        subtitle: '扫描并索引本地音频目录',
        keywords: ['scan', 'library', 'refresh', '扫描', '本地', '曲库', '索引'],
        icon: RefreshCw,
        run: () => {
          closePalette();
          void scanLibraryAll();
        },
      },
      {
        id: 'cmd-check-update',
        label: '检查更新',
        subtitle: '检查并安装最新版本',
        keywords: ['update', 'github', 'upgrade', 'version', '检查', '更新', '升级'],
        icon: ArrowUpCircle,
        run: () => {
          closePalette();
          void runOneClickUpdate();
        },
      },
      {
        id: 'cmd-toggle-bitperfect',
        label: '切换 Bit-Perfect 源码直通',
        subtitle: bitPerfectEnabled
          ? '当前已开启 0.0 dB 源码直通 · 点击切换软件音量'
          : '当前为软件音量调节 · 点击开启 0.0 dB 源码直通',
        keywords: ['bit-perfect', 'bitperfect', 'dac', 'wasapi', 'audio', '切换', '源码', '直通'],
        icon: AudioWaveform,
        badge: bitPerfectEnabled ? '已开启' : '已关闭',
        badgeTone: bitPerfectEnabled ? 'emerald' : 'neutral',
        run: () => {
          closePalette();
          void setBitPerfectMode(!bitPerfectEnabled);
        },
      },
      {
        id: 'cmd-open-nowplaying',
        label: '展开正在播放与歌词',
        subtitle: '打开正在播放界面、同步歌词与画册',
        keywords: ['now playing', 'lyrics', 'booklet', 'stage', '正在播放', '歌词', '画册', '展开'],
        icon: BookOpen,
        run: () => {
          closePalette();
          setNowPlayingOpen(true);
        },
      },
      {
        id: 'cmd-goto-dap',
        label: '前往随身播放器',
        subtitle:
          dapConnected && dapDevice
            ? `已连接 ${dapDevice.name} · ${dapSnapshot.totalAlbums} 张专辑`
            : '管理随身播放器、MTP 与存储卡同步',
        keywords: ['dap', 'player', 'fiio', 'mtp', 'tf', '随身', '播放器', '同步'],
        icon: Smartphone,
        badge: dapConnected ? '已连接' : undefined,
        badgeTone: dapConnected ? 'emerald' : 'neutral',
        run: () => {
          closePalette();
          setWorkspace('dap');
        },
      },
      {
        id: 'cmd-goto-optical',
        label: '前往光驱转盘',
        subtitle:
          opticalDiscLoaded && opticalSnapshot
            ? `已载入《${opticalSnapshot.albumTitle || 'Audio CD'}》· ${opticalSnapshot.trackCount} 首${
                opticalSnapshot.activeDrive ? ` (${opticalSnapshot.activeDrive})` : ''
              }`
            : opticalHasDrive
              ? `光驱就绪${opticalSnapshot?.activeDrive ? ` (${opticalSnapshot.activeDrive})` : ''} · CD-DA 播放与光盘抓轨`
              : '管理光驱转盘、CD-DA 播放与光盘抓轨',
        keywords: ['optical', 'cd', 'dvd', 'disc', '光驱', '光盘', '转盘'],
        icon: Disc3,
        badge: opticalDiscLoaded
          ? '碟片就绪'
          : opticalHasDrive
            ? opticalSnapshot?.activeDrive || '已连接'
            : undefined,
        badgeTone: opticalDiscLoaded ? 'emerald' : 'neutral',
        run: () => {
          closePalette();
          setWorkspace('optical');
        },
      },
      {
        id: 'cmd-goto-settings',
        label: '前往设置',
        subtitle: '账号授权、音频输出、曲库存储与备份',
        keywords: ['settings', 'config', 'preferences', 'audio', '设置', '偏好', '配置'],
        icon: SlidersHorizontal,
        run: () => {
          closePalette();
          setWorkspace('settings');
        },
      },
    ];
  }, [
    bitPerfectEnabled,
    clearPlayedQueue,
    closePalette,
    dapConnected,
    dapDevice,
    dapMissingCoverCount,
    dapSnapshot.totalAlbums,
    dapSnapshot.totalTracks,
    deduplicateQueue,
    ejectOpticalDisc,
    failedTaskCount,
    localAlbums.length,
    missingCoverCount,
    openOpticalRipModal,
    opticalDiscLoaded,
    opticalHasDrive,
    opticalSnapshot,
    playOpticalDisc,
    queueIndex,
    queueLength,
    retryAllFailedTasks,
    runOneClickUpdate,
    scanLibraryAll,
    setBatchPurityModalOpen,
    setBitPerfectMode,
    setCoverRematchModalOpen,
    setDuplicateEditionsModalOpen,
    setNowPlayingOpen,
    setWorkspace,
  ]);

  const sections = useMemo<PaletteSection[]>(() => {
    if (!commandPaletteOpen) return [];
    const tokens = normalizeTokens(debouncedQuery);
    const result: PaletteSection[] = [];

    if (tokens.length > 0) {
      // 1. Local Albums (instant client-side match on localAlbums, top 6)
      const matchedLocalAlbums = localAlbums
        .map((album) => {
          const yearStr =
            album.releaseYear && album.releaseYear > 0 ? String(album.releaseYear) : '';
          return {
            album,
            score: computeMatchScore(tokens, [
              album.title,
              album.artist,
              album.composer,
              album.label,
              album.catalogNo,
              yearStr,
              album.formatBadge,
              album.folderPath,
            ]),
          };
        })
        .filter((item) => item.score >= 0)
        .sort((a, b) => b.score - a.score || b.album.addedAt - a.album.addedAt)
        .slice(0, 6);

      if (matchedLocalAlbums.length > 0) {
        result.push({
          id: 'local-albums',
          title: '本地专辑',
          countLabel: `${matchedLocalAlbums.length}`,
          items: matchedLocalAlbums.map(({ album }) => {
            const labelText = album.label?.trim() || '';
            const yearText =
              album.releaseYear && album.releaseYear > 0 ? String(album.releaseYear) : '';
            const catalogText = album.catalogNo?.trim() || '';
            const composerText = album.composer?.trim() || '';
            const subtitleParts: string[] = [album.artist || '未知艺人'];
            if (labelText) subtitleParts.push(labelText);
            if (yearText) subtitleParts.push(yearText);
            if (
              catalogText &&
              !labelText.toLowerCase().includes(catalogText.toLowerCase()) &&
              tokens.some((tok) => catalogText.toLowerCase().includes(tok))
            ) {
              subtitleParts.push(catalogText);
            }
            if (
              composerText &&
              composerText.toLowerCase() !== (album.artist || '').trim().toLowerCase() &&
              tokens.some((tok) => composerText.toLowerCase().includes(tok))
            ) {
              subtitleParts.push(composerText);
            }
            return {
              id: `local-album:${album.id}`,
              kind: 'local-album',
              title: album.title,
              subtitle: subtitleParts.join(' · '),
              coverSrc: resolveCoverSrc(
                album.coverThumbPath || album.coverPath,
                album.coverUpdatedAt,
              ),
              icon: Disc3,
              metaPrimary: formatAudioSpec(album.sampleRate, album.bitDepth, album.formatBadge),
              metaSecondary: `${album.trackCount} 首`,
              onSelect: () => {
                closePalette();
                void playAlbum(album.id);
              },
              secondaryAction: {
                label: '曲库',
                onClick: () => {
                  closePalette();
                  setWorkspace('library');
                },
              },
            };
          }),
        });
      }

      // 2. Local Tracks (via tauriApi.libraryListAllTracks(q, 12))
      if (localTracks.length > 0 || tracksLoading || tracksError) {
        result.push({
          id: 'local-tracks',
          title: '本地单曲',
          countLabel: tracksLoading || tracksError ? undefined : `${localTracks.length}`,
          loading: tracksLoading,
          items: localTracks.map((track) => {
            const parentAlbum = localAlbumById.get(track.albumId);
            const coverSrc = resolveCoverSrc(
              track.coverThumbPath ||
                parentAlbum?.coverThumbPath ||
                track.coverPath ||
                parentAlbum?.coverPath,
              parentAlbum?.coverUpdatedAt,
            );
            const artistText = track.artist || parentAlbum?.artist || '未知艺人';
            const subtitle = parentAlbum?.title
              ? `${artistText} · ${parentAlbum.title}`
              : artistText;
            return {
              id: `local-track:${track.id}`,
              kind: 'local-track',
              title: track.title,
              subtitle,
              coverSrc,
              icon: Music2,
              badge: track.cuePath ? 'CUE' : undefined,
              badgeTone: 'gold',
              metaPrimary: formatAudioSpec(
                track.sampleRate,
                track.bitDepth,
                track.format,
                track.bitrateKbps,
              ),
              metaSecondary: formatDuration(track.durationSecs),
              onSelect: () => {
                closePalette();
                void playTrack(track.id);
              },
            };
          }),
        });
      }

      // 3. Connected Player Albums & Tracks (instant match on dapSnapshot.albums & dapSnapshot.tracks, top 6)
      if (dapConnected && dapDevice) {
        const matchedDapAlbums: Array<{ item: DapAlbum; score: number }> = dapSnapshot.albums
          .map((album) => ({
            item: album,
            score: computeMatchScore(tokens, [
              album.title,
              album.artist,
              album.folderName,
              album.formatBadge,
              album.storageName,
            ]),
          }))
          .filter((x) => x.score >= 0)
          .sort((a, b) => b.score - a.score);

        const matchedDapTracks: Array<{ item: DapTrack; score: number }> = dapSnapshot.tracks
          .map((track) => ({
            item: track,
            score: computeMatchScore(tokens, [
              track.title,
              track.artist,
              track.albumTitle,
              track.fileName,
              track.format,
            ]),
          }))
          .filter((x) => x.score >= 0)
          .sort((a, b) => b.score - a.score);

        const dapEntries: PaletteEntry[] = [];
        const maxDapItems = 6;
        const albumQuota =
          matchedDapTracks.length > 0
            ? Math.min(matchedDapAlbums.length, Math.max(3, maxDapItems - matchedDapTracks.length))
            : Math.min(matchedDapAlbums.length, maxDapItems);
        const trackQuota = Math.min(matchedDapTracks.length, maxDapItems - albumQuota);

        for (const { item: album } of matchedDapAlbums.slice(0, albumQuota)) {
          const targetDeviceId = album.deviceId || dapDevice.deviceId;
          dapEntries.push({
            id: `dap-album:${album.id}`,
            kind: 'dap-album',
            title: album.title,
            subtitle: `${album.artist || '未知艺人'}${album.storageName ? ` · ${album.storageName}` : ''}`,
            coverSrc: resolveCoverSrc(
              album.coverThumbPath || album.coverPath,
              album.coverUpdatedAt,
            ),
            icon: Smartphone,
            badge: '播放器专辑',
            badgeTone: 'emerald',
            metaPrimary: formatAudioSpec(
              album.sampleRate,
              album.bitDepth,
              album.formatBadge,
              album.bitrateKbps,
            ),
            metaSecondary: `${album.trackCount} 首`,
            onSelect: () => {
              closePalette();
              void playDapAlbum(targetDeviceId, album.id);
            },
          });
        }

        for (const { item: track } of matchedDapTracks.slice(0, trackQuota)) {
          const targetDeviceId = track.deviceId || dapDevice.deviceId;
          dapEntries.push({
            id: `dap-track:${track.id}`,
            kind: 'dap-track',
            title: track.title,
            subtitle: `${track.artist || '未知艺人'}${track.albumTitle ? ` · ${track.albumTitle}` : ''}`,
            icon: Smartphone,
            badge: '播放器单曲',
            badgeTone: 'emerald',
            metaPrimary: formatAudioSpec(
              track.sampleRate,
              track.bitDepth,
              track.format,
              track.bitrateKbps,
            ),
            metaSecondary: formatDuration(track.durationSecs),
            onSelect: () => {
              closePalette();
              void playDapTrack(targetDeviceId, track.id);
            },
          });
        }

        if (dapEntries.length > 0) {
          result.push({
            id: 'dap-library',
            title: `随身播放器 · ${dapDevice.name}`,
            countLabel: `${dapEntries.length}`,
            items: dapEntries,
          });
        }
      }

      // 4. Loaded Optical Disc Tracks (instant match on opticalSnapshot.tracks, top 8)
      if (
        opticalSnapshot &&
        (opticalSnapshot.state === 'audioCd' || opticalSnapshot.state === 'dataDisc')
      ) {
        const discTracks = Array.isArray(opticalSnapshot.tracks)
          ? opticalSnapshot.tracks
          : ([] as typeof opticalSnapshot.tracks);
        const matchedOpticalTracks = discTracks
          .map((track) => ({
            track,
            score: computeMatchScore(tokens, [
              track.title,
              track.artist,
              opticalSnapshot.albumTitle,
              track.format,
              track.isrc,
            ]),
          }))
          .filter((x) => x.score >= 0)
          .sort((a, b) => b.score - a.score || a.track.trackNo - b.track.trackNo)
          .slice(0, 8);

        if (matchedOpticalTracks.length > 0) {
          const discCoverSrc = resolveCoverSrc(
            opticalSnapshot.coverPath,
            opticalSnapshot.coverUpdatedAt,
          );
          const discBadge = opticalSnapshot.activeDrive
            ? `光驱 ${opticalSnapshot.activeDrive}`
            : opticalSnapshot.state === 'audioCd'
              ? 'CD-DA'
              : '光盘';

          result.push({
            id: 'optical-disc',
            title: '光驱',
            countLabel: `${matchedOpticalTracks.length}`,
            items: matchedOpticalTracks.map(({ track }) => {
              const artistText = track.artist || opticalSnapshot.artist || '未知艺人';
              const albumText = opticalSnapshot.albumTitle || '';
              const trackNoLabel = `#${String(track.trackNo).padStart(2, '0')}`;
              const subtitleParts = [trackNoLabel, artistText];
              if (albumText) subtitleParts.push(albumText);
              if (track.isrc) subtitleParts.push(track.isrc);

              return {
                id: `optical-track:${track.id}`,
                kind: 'optical-track',
                title: track.title,
                subtitle: subtitleParts.join(' · '),
                coverSrc: discCoverSrc,
                icon: Disc3,
                badge: discBadge,
                badgeTone: 'gold',
                metaPrimary: formatAudioSpec(
                  track.sampleRate,
                  track.bitDepth,
                  track.format,
                  track.bitrateKbps,
                ),
                metaSecondary: formatDuration(track.durationSecs),
                onSelect: () => {
                  closePalette();
                  void playOpticalDisc(track.trackNo);
                },
                secondaryAction: {
                  label: '下一首播放',
                  title: '插入下一首播放',
                  icon: ListMusic,
                  onClick: () => {
                    closePalette();
                    void playOpticalTracks([track.trackNo], 'next');
                  },
                },
              };
            }),
          });
        }
      }

      // 5. Online Catalog Search Action
      result.push({
        id: 'online-catalog',
        title: '在线目录',
        items: [
          {
            id: `online-search:${debouncedQuery}`,
            kind: 'online-search',
            title: `在在线目录搜索 "${debouncedQuery}"`,
            subtitle: '前往官网目录检索 Hi-Res / DSD 专辑与厂牌资源',
            icon: Globe,
            badge: '在线检索',
            badgeTone: 'gold',
            onSelect: () => {
              const queryToRun = debouncedQuery;
              closePalette();
              void searchCatalog(queryToRun);
            },
          },
        ],
      });
    }

    // 5. Quick Commands (shown when query is empty or matches label/keywords)
    const matchedCommands =
      tokens.length === 0
        ? quickCommands
        : quickCommands.filter(
            (cmd) =>
              computeMatchScore(tokens, [cmd.label, cmd.subtitle, cmd.keywords.join(' ')]) >= 0,
          );

    if (matchedCommands.length > 0) {
      result.push({
        id: 'quick-commands',
        title: '快捷命令',
        countLabel: `${matchedCommands.length}`,
        items: matchedCommands.map((cmd) => ({
          id: cmd.id,
          kind: 'command',
          title: cmd.label,
          subtitle: cmd.subtitle,
          icon: cmd.icon,
          badge: cmd.badge,
          badgeTone: cmd.badgeTone,
          onSelect: cmd.run,
        })),
      });
    }

    return result;
  }, [
    commandPaletteOpen,
    debouncedQuery,
    localAlbums,
    localTracks,
    tracksLoading,
    tracksError,
    localAlbumById,
    dapConnected,
    dapDevice,
    dapSnapshot.albums,
    dapSnapshot.tracks,
    opticalSnapshot,
    quickCommands,
    closePalette,
    playAlbum,
    playTrack,
    playDapAlbum,
    playDapTrack,
    playOpticalDisc,
    playOpticalTracks,
    searchCatalog,
    setWorkspace,
  ]);

  const flatItems = useMemo<PaletteEntry[]>(() => {
    const out: PaletteEntry[] = [];
    for (const section of sections) {
      for (const item of section.items) {
        out.push(item);
      }
    }
    return out;
  }, [sections]);

  // Reset active highlight to top whenever query changes
  useEffect(() => {
    navSourceRef.current = 'keyboard';
    setActiveIndex(0);
  }, [debouncedQuery]);

  // Clamp activeIndex if result list shrinks
  useEffect(() => {
    if (flatItems.length === 0) {
      setActiveIndex(0);
    } else if (activeIndex >= flatItems.length) {
      setActiveIndex(flatItems.length - 1);
    }
  }, [flatItems.length, activeIndex]);

  // Scroll highlighted row into view on keyboard navigation
  useEffect(() => {
    if (!commandPaletteOpen || navSourceRef.current !== 'keyboard') return;
    const el = itemRefs.current.get(activeIndex);
    if (el) {
      el.scrollIntoView({ block: 'nearest' });
    }
  }, [activeIndex, commandPaletteOpen]);

  const handleInputKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closePalette();
      return;
    }

    if (e.nativeEvent.isComposing || e.key === 'Process') {
      return;
    }

    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (flatItems.length > 0) {
        navSourceRef.current = 'keyboard';
        setActiveIndex((prev) => (prev + 1) % flatItems.length);
      }
      return;
    }

    if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (flatItems.length > 0) {
        navSourceRef.current = 'keyboard';
        setActiveIndex((prev) => (prev - 1 + flatItems.length) % flatItems.length);
      }
      return;
    }

    if (e.key === 'Enter') {
      e.preventDefault();
      const trimmedRaw = rawQuery.trim();
      if (trimmedRaw.length > 0 && trimmedRaw !== debouncedQuery) {
        closePalette();
        void searchCatalog(trimmedRaw);
        return;
      }
      const selected = flatItems[activeIndex];
      if (selected) {
        selected.onSelect();
      }
    }
  };

  if (!commandPaletteOpen) return null;

  const isDebouncing = rawQuery.trim() !== debouncedQuery;
  let runningIndex = 0;

  const footerStatsLabel = [
    `本地 ${localAlbums.length} 专辑`,
    dapConnected && dapDevice ? `${dapDevice.name} (${dapSnapshot.totalAlbums})` : null,
    opticalDiscLoaded && opticalSnapshot
      ? `光驱${opticalSnapshot.activeDrive ? ` ${opticalSnapshot.activeDrive}` : ''} (${opticalSnapshot.trackCount})`
      : null,
  ]
    .filter(Boolean)
    .join(' · ');

  return (
    <div
      ref={modalRef}
      className="fixed inset-0 z-[70] flex items-start justify-center pt-[9vh] px-4 bg-black/75"
      onClick={(e) => {
        if (e.target === e.currentTarget) closePalette();
      }}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="全局命令与跨库搜索面板"
    >
      <div className="w-full max-w-[660px] max-h-[78vh] rounded-xl bg-[#121419] border border-white/[0.1] shadow-popover overflow-hidden flex flex-col">
        {/* Search Input Header */}
        <div className="px-4 py-3 bg-[#0C0D10]/70 border-b border-white/[0.07] flex items-center gap-3 shrink-0">
          {tracksLoading || isDebouncing ? (
            <Loader2 className="w-4 h-4 text-[#D4A853] animate-spin shrink-0" />
          ) : (
            <Search className="w-4 h-4 text-[#9BA1AE] shrink-0" />
          )}

          <input
            ref={inputRef}
            type="text"
            value={rawQuery}
            onChange={(e) => setRawQuery(e.target.value)}
            onKeyDown={handleInputKeyDown}
            placeholder="搜索本地专辑 / 单曲、随身播放器、光驱碟片、在线目录或快捷命令..."
            spellCheck={false}
            autoComplete="off"
            className="flex-1 min-w-0 bg-transparent text-[15px] text-[#ECEEF2] placeholder:text-[#636978] focus:outline-none"
          />

          {rawQuery.length > 0 && (
            <button
              type="button"
              onClick={() => {
                setRawQuery('');
                setDebouncedQuery('');
                inputRef.current?.focus();
              }}
              className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors shrink-0"
              aria-label="清空搜索词"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={closePalette}
            className="px-1.5 py-0.5 rounded bg-[#161920] hover:bg-[#1C2029] border border-white/[0.08] text-[11px] font-mono text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors shrink-0"
            title="关闭 (Esc)"
          >
            ESC
          </button>
        </div>

        {/* Scrollable Results Viewport */}
        <div className="flex-1 min-h-0 overflow-y-auto px-2 py-2.5 space-y-3">
          {sections.map((section) => (
            <div key={section.id} className="space-y-1">
              <div className="px-2.5 py-0.5 flex items-center justify-between gap-2">
                <span className="text-[11px] font-medium tracking-wide text-[#636978]">
                  {section.title}
                </span>
                {section.loading ? (
                  <span className="inline-flex items-center gap-1 text-[11px] font-mono text-[#9BA1AE]">
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                    <span>检索中</span>
                  </span>
                ) : section.countLabel ? (
                  <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                    {section.countLabel}
                  </span>
                ) : null}
              </div>

              {section.items.length === 0 && section.loading ? (
                <div className="px-3 py-2.5 rounded-lg bg-[#161920]/50 border border-white/[0.05] text-[12px] text-[#636978]">
                  正在检索本地单曲索引...
                </div>
              ) : section.id === 'local-tracks' && section.items.length === 0 && tracksError ? (
                <div className="px-3 py-2.5 rounded-lg bg-rose-500/10 border border-rose-500/25 flex items-center justify-between gap-2.5 text-[12px] text-rose-200">
                  <div className="flex items-center gap-2 min-w-0">
                    <AlertCircle className="w-3.5 h-3.5 text-rose-400 shrink-0" />
                    <span title={tracksError} className="truncate">
                      本地单曲检索异常：{tracksError}
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => setTracksRetryToken((n) => n + 1)}
                    className="px-2 py-0.5 rounded bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[11px] text-[#ECEEF2] inline-flex items-center gap-1 shrink-0 transition-colors"
                  >
                    <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                    <span>重试</span>
                  </button>
                </div>
              ) : (
                <div className="space-y-0.5">
                  {section.items.map((item) => {
                    const currentFlatIndex = runningIndex++;
                    const isActive = currentFlatIndex === activeIndex;
                    const ItemIcon = item.icon || Music2;
                    const isPlayable =
                      item.kind === 'local-album' ||
                      item.kind === 'local-track' ||
                      item.kind === 'dap-album' ||
                      item.kind === 'dap-track' ||
                      item.kind === 'optical-track';

                    return (
                      <button
                        key={item.id}
                        ref={(el) => {
                          if (el) {
                            itemRefs.current.set(currentFlatIndex, el);
                          } else {
                            itemRefs.current.delete(currentFlatIndex);
                          }
                        }}
                        type="button"
                        onMouseMove={() => {
                          if (activeIndex !== currentFlatIndex) {
                            navSourceRef.current = 'pointer';
                            setActiveIndex(currentFlatIndex);
                          }
                        }}
                        onClick={() => item.onSelect()}
                        className={`group relative w-full px-2.5 py-2 rounded-lg border flex items-center gap-3 text-left transition-colors ${
                          isActive
                            ? 'bg-[#161920] border-[#D4A853]/35 text-[#ECEEF2]'
                            : 'bg-transparent border-transparent text-[#ECEEF2] hover:bg-[#161920]/70'
                        }`}
                      >
                        {isActive && (
                          <span className="absolute left-0 top-1.5 bottom-1.5 w-[2.5px] rounded-r-full bg-[#D4A853]" />
                        )}

                        {/* Leading Thumbnail or Icon */}
                        {item.coverSrc ? (
                          <div className="w-9 h-9 rounded-md overflow-hidden bg-[#0C0D10] border border-white/[0.08] shrink-0">
                            <img
                              src={item.coverSrc}
                              alt=""
                              loading="lazy"
                              className="w-full h-full object-cover"
                            />
                          </div>
                        ) : (
                          <div
                            className={`w-9 h-9 rounded-md border flex items-center justify-center shrink-0 transition-colors ${
                              isActive
                                ? 'bg-[#D4A853]/12 border-[#D4A853]/30 text-[#D4A853]'
                                : 'bg-[#0C0D10] border-white/[0.07] text-[#9BA1AE]'
                            }`}
                          >
                            <ItemIcon className="w-4 h-4" />
                          </div>
                        )}

                        {/* Main Label & Subtitle */}
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-2 min-w-0">
                            <span
                              title={item.title}
                              className="text-[13px] font-medium text-[#ECEEF2] truncate"
                            >
                              {item.title}
                            </span>
                            {item.badge && (
                              <span
                                title={item.badge}
                                className={`px-1.5 py-[1px] rounded text-[11px] font-mono tabular-nums font-medium shrink-0 border ${
                                  item.badgeTone === 'gold'
                                    ? 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/25'
                                    : item.badgeTone === 'emerald'
                                      ? 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25'
                                      : 'bg-white/[0.05] text-[#9BA1AE] border-white/[0.07]'
                                }`}
                              >
                                {item.badge}
                              </span>
                            )}
                          </div>
                          <p
                            title={item.subtitle}
                            className="text-[12px] text-[#9BA1AE] tabular-nums truncate mt-0.5"
                          >
                            {item.subtitle}
                          </p>
                        </div>

                        {/* Right Technical Metadata & Hint */}
                        <div className="shrink-0 flex items-center gap-2">
                          {(item.metaPrimary || item.metaSecondary) && (
                            <div className="hidden sm:flex flex-col items-end">
                              {item.metaPrimary && (
                                <span
                                  title={item.metaPrimary}
                                  className="text-[11px] font-mono tabular-nums text-[#9BA1AE] max-w-[155px] truncate"
                                >
                                  {item.metaPrimary}
                                </span>
                              )}
                              {item.metaSecondary && (
                                <span className="text-[11px] font-mono tabular-nums text-[#636978] mt-0.5">
                                  {item.metaSecondary}
                                </span>
                              )}
                            </div>
                          )}

                          {item.secondaryAction && (
                            <span
                              role="button"
                              tabIndex={-1}
                              onClick={(e) => {
                                e.stopPropagation();
                                item.secondaryAction?.onClick();
                              }}
                              title={
                                item.secondaryAction.title || `打开${item.secondaryAction.label}`
                              }
                              className="px-2 py-1 rounded-md bg-[#0C0D10] hover:bg-[#1C2029] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                            >
                              {(() => {
                                const ActionIcon = item.secondaryAction.icon || Library;
                                return <ActionIcon className="w-3 h-3 text-[#D4A853]" />;
                              })()}
                              <span>{item.secondaryAction.label}</span>
                            </span>
                          )}

                          <span
                            className={`w-5 h-5 rounded flex items-center justify-center transition-opacity ${
                              isActive
                                ? 'text-[#D4A853] opacity-100'
                                : 'text-[#636978] opacity-0 group-hover:opacity-70'
                            }`}
                            aria-hidden="true"
                          >
                            {isPlayable ? (
                              <Play className="w-3.5 h-3.5 fill-current" />
                            ) : (
                              <CornerDownLeft className="w-3.5 h-3.5" />
                            )}
                          </span>
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          ))}
        </div>

        {/* Footer Status & Shortcut Bar */}
        <div className="px-4 py-2 bg-[#0C0D10]/70 border-t border-white/[0.07] flex items-center justify-between gap-3 text-[11px] text-[#636978] shrink-0">
          <div className="flex items-center gap-3">
            <span className="inline-flex items-center gap-1">
              <kbd className="px-1.5 py-0.5 rounded bg-[#161920] border border-white/[0.08] font-mono text-[11px] text-[#9BA1AE]">
                ↑↓
              </kbd>
              <span>选择</span>
            </span>
            <span className="inline-flex items-center gap-1">
              <kbd className="px-1.5 py-0.5 rounded bg-[#161920] border border-white/[0.08] font-mono text-[11px] text-[#9BA1AE]">
                Enter
              </kbd>
              <span>播放 / 执行</span>
            </span>
            <span className="inline-flex items-center gap-1">
              <kbd className="px-1.5 py-0.5 rounded bg-[#161920] border border-white/[0.08] font-mono text-[11px] text-[#9BA1AE]">
                Esc
              </kbd>
              <span>关闭</span>
            </span>
          </div>

          <div title={footerStatsLabel} className="font-mono tabular-nums truncate min-w-0">
            <span>本地 {localAlbums.length} 专辑</span>
            {dapConnected && dapDevice && (
              <span className="text-emerald-400/90">
                {' '}
                · {dapDevice.name} ({dapSnapshot.totalAlbums})
              </span>
            )}
            {opticalDiscLoaded && opticalSnapshot && (
              <span className="text-[#D4A853]/90">
                {' '}
                · 光驱{opticalSnapshot.activeDrive ? ` ${opticalSnapshot.activeDrive}` : ''} (
                {opticalSnapshot.trackCount})
              </span>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
