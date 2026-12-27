import { create } from 'zustand';
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog';
import type {
  AbCompareState,
  AbPassageLoopState,
  AlbumCard,
  AlbumCoverUpdateResult,
  AlbumDetail,
  AlbumPlayStat,
  AppSettings,
  AppUpdateCheckResult,
  AppUpdateProgressEvent,
  AudioDeviceInfo,
  AudioSignalPath,
  AuditionTrack,
  AutoFetchCoversSummary,
  BaiduAuthStatus,
  BatchDeleteSummary,
  BatchEnqueueProgressEvent,
  BatchEnqueueResult,
  BatchPurityProgressEvent,
  CatalogPage,
  CatalogSection,
  CloudStreamPlayRequest,
  CloudStreamQueueItem,
  CoverAutoProgressEvent,
  CoverRematchProgressEvent,
  CueSplitPreview,
  CueSplitProgressEvent,
  CueSplitResult,
  DacCapabilities,
  DapBatchProgressEvent,
  DapBatchResult,
  DapBatchTagRequest,
  DapCacheProgressEvent,
  DapCacheStats,
  DapDeleteRequest,
  DapDeleteResult,
  DapDiffSummary,
  DapEnrichProgressEvent,
  DapImportToLocalResult,
  DapJunkCleanupResult,
  DapJunkProgressEvent,
  DapLibrarySnapshot,
  DapModifyResult,
  DapStatusEvent,
  DapSyncProgressEvent,
  DapSyncRequest,
  DapSyncResult,
  DapTrack,
  DapUpdateAlbumRequest,
  DapUpdateTrackRequest,
  DownloadTask,
  EditionDiffRequest,
  EnqueueTaskRequest,
  GracefulStopMode,
  IntegrityProgressEvent,
  JournalSyncResult,
  LanDiscoveredDap,
  LanFavoritesSyncResult,
  LanHandoffResult,
  LanNowPlayingSnapshot,
  LanPairRequest,
  LanTransportCommand,
  LibraryDeleteResult,
  LibraryPlayHistorySnapshot,
  LibraryPruneResult,
  LibraryScanProgressEvent,
  LocalAlbum,
  LocalTrack,
  LoopMode,
  M3uImportResult,
  MasterPurityReport,
  NewReleaseNotice,
  OpticalDiscSnapshot,
  OpticalRipProgressEvent,
  OpticalRipRequest,
  OpticalRipResult,
  OpticalUpdateMetaRequest,
  PcLanServerStatus,
  PipelineUpdatedEvent,
  PlaybackProgressEvent,
  PlaybackState,
  Playlist,
  PlaylistBatchResult,
  RepackageProgressEvent,
  SacdExportProgressEvent,
  SacdExportResult,
  SiteAuthStatus,
  SmartPlaylistRecord,
  SmartPlaylistUpsertRequest,
  TrackBookmark,
  TrackMediaAssets,
  UpdateLocalAlbumMetaRequest,
  WaveformEnvelope,
} from '../types/ipc';
import {
  formatBytes,
  isTauriRuntime,
  parseIpcError,
  pickLrcFile,
  pickOpenBackupFile,
  pickOpenM3u8File,
  pickSaveBackupPath,
  pickSaveM3u8Path,
  tauriApi,
} from '../api/tauri';
import {
  clampTrackSeekPosition,
  isVirtualCueTrack,
  resolveEffectiveTrackDuration,
} from '../utils/audioFormat';

export type WorkspaceTab =
  | 'catalog'
  | 'downloads'
  | 'library'
  | 'dap'
  | 'optical'
  | 'settings';

export interface ToastActionItem {
  label: string;
  primary?: boolean;
  onClick: () => void;
}

export interface ToastItem {
  id: string;
  tone: 'success' | 'info' | 'warning' | 'error';
  title: string;
  description?: string;
  actions?: Array<{ label: string; primary?: boolean; onClick: () => void }>;
}

export interface ActiveLabelContext {
  id: string;
  name: string;
  url?: string;
}

export interface CloudStreamQueueState {
  albumId?: string;
  shareUrl: string;
  sharePwd?: string | null;
  albumTitle: string;
  coverUrl?: string | null;
  artist: string;
  formatBadge?: string;
  unzipPassword?: string | null;
  items: CloudStreamQueueItem[];
  currentIndex: number;
}

const DEFAULT_SETTINGS: AppSettings = {
  defaultDownloadDir: '',
  folderTemplate: '{artist} - {album} [{format}]',
  maxConcurrentDownloads: 2,
  autoDeleteArchives: true,
  autoCleanCloudTemp: true,
  syncIntervalMinutes: 30,
  wasapiExclusive: false,
  releaseExclusiveOnPause: true,
  audioDeviceId: 'auto',
  extraLibraryDirs: [],
  baiduAppDirName: 'HiResDesk',
  preferredDapDeviceId: null,
  dapTargetStorageId: null,
  dapTargetRootDir: 'Music',
  dapCustomRoots: [],
  autoSyncDownloadsToDap: false,
  autoFetchOnlineCovers: true,
  autoMatchOnlineLyrics: true,
  opticalRipTargetDir: null,
  opticalAutoAction: 'notify',
  bitPerfectMode: true,
  audioDeviceName: null,
  autoSwitchUsbDac: true,
  dacLockDelayMs: 150,
  dsdTargetSampleRate: 176400,
  dsdOutputMode: 'pcm',
  ramPreloadMaxMb: 512,
  antiPopDrainEnabled: true,
  channelGuardEnabled: true,
  mediaKeysEnabled: true,
  closeToBackground: false,
  pcLanShareEnabled: false,
};

const DEFAULT_DAP_SNAPSHOT: DapLibrarySnapshot = {
  device: null,
  availableDevices: [],
  albums: [],
  tracks: [],
  totalAlbums: 0,
  totalTracks: 0,
  totalMusicBytes: 0,
  scannedAt: 0,
  scanning: false,
  usbDiagnostic: null,
  enriching: false,
  enrichDone: 0,
  enrichTotal: 0,
  hiddenJunkCount: 0,
  hiddenJunkBytes: 0,
  fromCache: false,
};

const DEFAULT_OPTICAL_SNAPSHOT: OpticalDiscSnapshot = {
  state: 'noDrive',
  drives: [],
  activeDrive: null,
  discId: null,
  freedbId: null,
  discKind: null,
  albumTitle: '',
  artist: '',
  year: null,
  label: null,
  catalogNo: null,
  formatBadge: '',
  sampleRate: 0,
  bitDepth: 0,
  trackCount: 0,
  totalDurationSecs: 0,
  totalBytes: 0,
  hasCdText: false,
  metadataSource: '',
  coverPath: null,
  coverUpdatedAt: 0,
  coverLoading: false,
  bookletImages: [],
  tracks: [],
  ripping: false,
  errorMessage: null,
  updatedAt: 0,
};

const DEFAULT_SIGNAL_PATH: AudioSignalPath = {
  quality: 'idle',
  summaryLabel: '待机',
  sourceCodec: '',
  sourceSampleRate: 0,
  sourceBitDepth: 0,
  sourceChannels: 2,
  sourceBitrateKbps: 0,
  decoderName: 'libmpv',
  dspState: '待机',
  bitPerfectActive: false,
  exclusiveActive: false,
  outputDeviceId: 'auto',
  outputDeviceName: '系统默认',
  outputSampleRate: 0,
  outputFormat: '',
  outputChannels: 2,
};

const DEFAULT_PLAYBACK_PROGRESS: PlaybackProgressEvent = {
  positionSecs: 0,
  durationSecs: 0,
  bitrateKbps: 0,
  isPlaying: false,
};

function progressFromPlayback(state: PlaybackState): PlaybackProgressEvent {
  const effectiveDuration = resolveEffectiveTrackDuration(
    state.currentTrack,
    state.durationSecs,
    state.isAudition,
  );
  const strictCue = !state.isAudition && isVirtualCueTrack(state.currentTrack);
  const positionSecs = clampTrackSeekPosition(
    state.positionSecs || 0,
    effectiveDuration,
    strictCue,
  );
  return {
    positionSecs,
    durationSecs: effectiveDuration,
    bitrateKbps: state.bitrateKbps || state.currentTrack?.bitrateKbps || 0,
    isPlaying: state.isPlaying,
  };
}

export function mergeIncomingPlaybackState(
  prev: PlaybackState,
  next: PlaybackState,
): { merged: PlaybackState; needsFullQueueHydration: boolean } {
  const nextRev = next.queueRevision ?? 0;
  const prevRev = prev.queueRevision ?? 0;

  if (next.queueOmitted === true) {
    const expectedTotal =
      typeof next.queueTotal === 'number' && Number.isFinite(next.queueTotal)
        ? Math.max(0, next.queueTotal)
        : 0;
    if (expectedTotal === 0) {
      return {
        merged: {
          ...next,
          queue: prev.queue.length === 0 ? prev.queue : [],
          queueTotal: 0,
          queueOmitted: false,
        },
        needsFullQueueHydration: false,
      };
    }
    if (
      prev.queue.length === expectedTotal &&
      (nextRev === 0 || prevRev === nextRev)
    ) {
      return {
        merged: {
          ...next,
          queue: prev.queue,
          queueTotal: expectedTotal,
          queueRevision: nextRev || prevRev,
          queueOmitted: false,
        },
        needsFullQueueHydration: false,
      };
    }
    return {
      merged: {
        ...next,
        queue: prev.queue,
        queueTotal: expectedTotal,
        queueRevision: prevRev,
        queueOmitted: false,
      },
      needsFullQueueHydration: true,
    };
  }

  const nextQueue = Array.isArray(next.queue) ? next.queue : [];
  if (
    nextRev > 0 &&
    nextRev === prevRev &&
    nextQueue.length === prev.queue.length &&
    prev.queue.length > 0
  ) {
    return {
      merged: {
        ...next,
        queue: prev.queue,
        queueTotal: prev.queue.length,
        queueOmitted: false,
      },
      needsFullQueueHydration: false,
    };
  }

  return {
    merged: {
      ...next,
      queue: nextQueue,
      queueTotal: nextQueue.length,
      queueOmitted: false,
    },
    needsFullQueueHydration: false,
  };
}

let fullQueueHydrationInFlight = false;

function applyIncomingPlaybackState(
  next: PlaybackState,
  _get: () => AppStoreState,
  set: (
    partial:
      | Partial<AppStoreState>
      | ((state: AppStoreState) => Partial<AppStoreState>),
  ) => void,
  extra?:
    | Partial<AppStoreState>
    | ((state: AppStoreState, merged: PlaybackState) => Partial<AppStoreState>),
): PlaybackState {
  let mergedResult: PlaybackState = next;
  let shouldHydrate = false;

  set((s) => {
    const { merged, needsFullQueueHydration } = mergeIncomingPlaybackState(
      s.playback,
      next,
    );
    mergedResult = merged;
    shouldHydrate = needsFullQueueHydration;
    const extraPatch =
      typeof extra === 'function' ? extra(s, merged) : (extra ?? {});
    return {
      ...extraPatch,
      playback: merged,
      playbackProgress: progressFromPlayback(merged),
    };
  });

  if (shouldHydrate && !fullQueueHydrationInFlight) {
    fullQueueHydrationInFlight = true;
    void tauriApi
      .playerGetState()
      .then((fullState) => {
        set((s) => {
          const { merged } = mergeIncomingPlaybackState(s.playback, fullState);
          return {
            playback: merged,
            playbackProgress: progressFromPlayback(merged),
          };
        });
      })
      .catch(() => {
        // Ignore fallback hydration errors; next event or explicit refresh will retry
      })
      .finally(() => {
        fullQueueHydrationInFlight = false;
      });
  }

  return mergedResult;
}

function isTaskEventUnchanged(prev: DownloadTask, next: DownloadTask): boolean {
  return (
    prev.stage === next.stage &&
    prev.message === next.message &&
    prev.errorDetail === next.errorDetail &&
    prev.outputDir === next.outputDir &&
    Boolean(prev.syncToDap) === Boolean(next.syncToDap) &&
    Boolean(prev.dapSynced) === Boolean(next.dapSynced) &&
    prev.etaSeconds === next.etaSeconds &&
    prev.totalBytes === next.totalBytes &&
    Math.round((prev.progress || 0) * 10) === Math.round((next.progress || 0) * 10) &&
    Math.floor((prev.downloadedBytes || 0) / 65536) ===
      Math.floor((next.downloadedBytes || 0) / 65536) &&
    Math.round((prev.speedBytesPerSec || 0) / 10240) ===
      Math.round((next.speedBytesPerSec || 0) / 10240)
  );
}

let dapSyncProgressClearTimer: number | null = null;
let coverProgressClearTimer: number | null = null;
let coverRematchProgressClearTimer: number | null = null;
let coverRematchListenerUnlisten: (() => void) | null = null;
let coverRematchListenerPending = false;
let libraryScanProgressClearTimer: number | null = null;
let updaterProgressClearTimer: number | null = null;
let lastLibraryLiveRefreshAt = 0;
let manualCoverAutoFetchActive = false;
let lastDapDiagKind: string | null = null;
let mediaAssetsRequestSeq = 0;
let onlineLyricsRequestSeq = 0;
let waveformRequestSeq = 0;
let allTracksRequestSeq = 0;
let purityRequestSeq = 0;
let dacCapsRequestSeq = 0;
let cuePreviewRequestSeq = 0;
let catalogFetchSeq = 0;
let albumDetailFetchSeq = 0;
let libraryRefreshSeq = 0;
let libraryAutoRefreshDebounceTimer: number | null = null;
let libraryAutoRefreshSeq = 0;
let lastWaveformFilePath: string | null = null;
let lastPlayStatTrackId: string | null = null;
let lastAnnouncedOpticalDiscId: string | null = null;
let opticalRipProgressClearTimer: number | null = null;
let trackBookmarksRequestSeq = 0;
let lastBookmarksTrackId: string | null = null;
let abLoopTimerId: number | null = null;
let lastAbLoopSeekAt = 0;

function isBookmarkableTrackId(trackId?: string | null): trackId is string {
  if (!trackId) return false;
  const trimmed = trackId.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith('dap::') || trimmed.startsWith('optical::')) {
    return false;
  }
  return true;
}

function sortTrackBookmarks(list: TrackBookmark[]): TrackBookmark[] {
  return [...list].sort((a, b) => {
    if (a.positionSecs !== b.positionSecs) {
      return a.positionSecs - b.positionSecs;
    }
    return (a.createdAt || 0) - (b.createdAt || 0);
  });
}

function formatBookmarkTimestamp(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return '00:00.0';
  const tenthsTotal = Math.round(seconds * 10);
  const tenths = tenthsTotal % 10;
  const totalWholeSecs = Math.floor(tenthsTotal / 10);
  const hrs = Math.floor(totalWholeSecs / 3600);
  const mins = Math.floor((totalWholeSecs % 3600) / 60);
  const secs = totalWholeSecs % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  if (hrs > 0) {
    return `${hrs}:${pad(mins)}:${pad(secs)}.${tenths}`;
  }
  return `${pad(mins)}:${pad(secs)}.${tenths}`;
}

function stopAbPassageLoopTimer() {
  if (abLoopTimerId !== null) {
    window.clearInterval(abLoopTimerId);
    abLoopTimerId = null;
  }
}

function checkAndEnforceAbPassageLoop(
  get: () => AppStoreState,
  explicitPosSecs?: number,
) {
  const state = get();
  const loop = state.abPassageLoop;
  if (
    loop.mode !== 'looping' ||
    loop.pointASecs === null ||
    loop.pointBSecs === null ||
    !loop.trackId
  ) {
    stopAbPassageLoopTimer();
    return;
  }
  const activeTrackId = !state.playback.isAudition
    ? state.playback.currentTrack?.id?.trim() || null
    : null;
  if (!activeTrackId || activeTrackId !== loop.trackId) {
    state.clearAbPassageLoop();
    return;
  }
  if (!state.playbackProgress.isPlaying) {
    stopAbPassageLoopTimer();
    return;
  }
  const currentPos =
    typeof explicitPosSecs === 'number' && Number.isFinite(explicitPosSecs)
      ? explicitPosSecs
      : state.playbackProgress.positionSecs;
  if (currentPos >= loop.pointBSecs) {
    const now = Date.now();
    if (now - lastAbLoopSeekAt >= 250) {
      lastAbLoopSeekAt = now;
      void state.seekPlayer(loop.pointASecs);
    }
  }
}

function syncAbPassageLoopTimer(get: () => AppStoreState) {
  const state = get();
  const loop = state.abPassageLoop;
  const activeTrackId = !state.playback.isAudition
    ? state.playback.currentTrack?.id?.trim() || null
    : null;
  const shouldRun =
    loop.mode === 'looping' &&
    loop.pointASecs !== null &&
    loop.pointBSecs !== null &&
    Boolean(loop.trackId) &&
    activeTrackId === loop.trackId &&
    Boolean(state.playbackProgress.isPlaying);

  if (!shouldRun) {
    stopAbPassageLoopTimer();
    return;
  }
  if (abLoopTimerId === null) {
    abLoopTimerId = window.setInterval(() => {
      checkAndEnforceAbPassageLoop(get);
    }, 90);
  }
}

function syncBookmarksAndAbLoopForPlayback(
  playback: PlaybackState,
  get: () => AppStoreState,
  set: (partial: Partial<AppStoreState>) => void,
) {
  const nextTrackId = !playback.isAudition
    ? playback.currentTrack?.id?.trim() || null
    : null;

  const loop = get().abPassageLoop;
  if (loop.mode !== 'off' && loop.trackId !== nextTrackId) {
    stopAbPassageLoopTimer();
    lastAbLoopSeekAt = 0;
    set({ abPassageLoop: DEFAULT_AB_PASSAGE_LOOP });
  } else {
    syncAbPassageLoopTimer(get);
  }

  const nextBookmarkTrackId = isBookmarkableTrackId(nextTrackId)
    ? nextTrackId
    : null;
  if (!nextBookmarkTrackId) {
    if (lastBookmarksTrackId !== null || get().currentTrackBookmarks.length > 0) {
      lastBookmarksTrackId = null;
      trackBookmarksRequestSeq += 1;
      set({ currentTrackBookmarks: [] });
    }
    return;
  }
  if (nextBookmarkTrackId !== lastBookmarksTrackId) {
    lastBookmarksTrackId = nextBookmarkTrackId;
    void get().loadCurrentTrackBookmarks(nextBookmarkTrackId);
  }
}

function isReadableLocalPath(path?: string | null): path is string {
  if (!path) return false;
  const trimmed = path.trim();
  if (!trimmed) return false;
  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith('http://') ||
    lower.startsWith('https://') ||
    lower.startsWith('dap::') ||
    lower.startsWith('dap://') ||
    lower.startsWith('dap-pending://')
  ) {
    return false;
  }
  return true;
}

function splitQueueInput(tracksOrIds: LocalTrack[] | string[]): {
  trackIds: string[];
  tracks: LocalTrack[] | null;
} {
  if (!Array.isArray(tracksOrIds) || tracksOrIds.length === 0) {
    return { trackIds: [], tracks: null };
  }
  if (typeof tracksOrIds[0] === 'string') {
    const ids = (tracksOrIds as string[])
      .map((id) => id.trim())
      .filter((id) => id.length > 0);
    return { trackIds: ids, tracks: null };
  }
  const trackObjs = (tracksOrIds as LocalTrack[]).filter(
    (t): t is LocalTrack =>
      Boolean(t && typeof t.id === 'string' && t.id.trim().length > 0),
  );
  return {
    trackIds: trackObjs.map((t) => t.id),
    tracks: trackObjs.length > 0 ? trackObjs : null,
  };
}

function syncPlayStatsForPlayback(
  playback: PlaybackState,
  get: () => AppStoreState,
) {
  const track = !playback.isAudition ? playback.currentTrack : null;
  if (!track || track.id.startsWith('dap::') || track.id.startsWith('optical::')) {
    if (lastPlayStatTrackId !== null) {
      lastPlayStatTrackId = null;
    }
    return;
  }
  if (track.id !== lastPlayStatTrackId) {
    lastPlayStatTrackId = track.id;
    void get().refreshPlayHistory();
  }
}

function syncOpticalSnapshotIntoPlayback(
  snapshot: OpticalDiscSnapshot,
  playback: PlaybackState,
): PlaybackState {
  if (!snapshot.discId || playback.isAudition) {
    return playback;
  }
  const opticalAlbumId = `optical::${snapshot.discId}`;
  const trackMetaById = new Map(snapshot.tracks.map((t) => [t.id, t]));
  let changed = false;

  const patchTrack = (track: LocalTrack): LocalTrack => {
    if (track.albumId !== opticalAlbumId && !track.id.startsWith(`${opticalAlbumId}::`)) {
      return track;
    }
    const meta = trackMetaById.get(track.id);
    const nextCover = snapshot.coverPath ?? track.coverPath ?? null;
    const nextTitle = meta?.title || track.title;
    const nextArtist = meta?.artist || track.artist;
    if (
      track.coverPath === nextCover &&
      track.title === nextTitle &&
      track.artist === nextArtist
    ) {
      return track;
    }
    changed = true;
    return {
      ...track,
      title: nextTitle,
      artist: nextArtist,
      coverPath: nextCover,
    };
  };

  const nextCurrent = playback.currentTrack ? patchTrack(playback.currentTrack) : null;
  const nextQueue =
    playback.queue.length > 0 ? playback.queue.map(patchTrack) : playback.queue;

  if (!changed) {
    return playback;
  }
  return {
    ...playback,
    currentTrack: nextCurrent,
    queue: nextQueue,
  };
}

function normalizeDapJunkProgress(raw: DapJunkProgressEvent): DapJunkProgressEvent {
  const deleted = Number(raw.deleted ?? raw.deletedCount ?? 0) || 0;
  const failed = Number(raw.failed ?? 0) || 0;
  const total = Number(raw.total ?? 0) || 0;
  const done =
    typeof raw.done === 'number' && Number.isFinite(raw.done) ? raw.done : deleted + failed;
  const progress =
    typeof raw.progress === 'number' && Number.isFinite(raw.progress)
      ? raw.progress
      : total > 0
        ? Math.min(100, Math.max(0, (done / total) * 100))
        : raw.running
          ? 0
          : 100;
  return {
    ...raw,
    deleted,
    failed,
    total,
    done,
    deletedCount: deleted,
    progress,
  };
}

function syncWaveformForPlayback(
  playback: PlaybackState,
  get: () => AppStoreState,
  set: (partial: Partial<AppStoreState>) => void,
) {
  const filePath = !playback.isAudition ? playback.currentTrack?.filePath : null;
  if (!isReadableLocalPath(filePath)) {
    if (lastWaveformFilePath !== null || get().currentWaveform !== null) {
      lastWaveformFilePath = null;
      waveformRequestSeq += 1;
      set({ currentWaveform: null });
    }
    return;
  }
  const trimmed = filePath.trim();
  if (trimmed !== lastWaveformFilePath) {
    void get().loadCurrentWaveform(trimmed);
  }
}

function matchesAlbumId(trackAlbumId: string | undefined | null, targetAlbumId: string): boolean {
  if (!trackAlbumId) return false;
  return (
    trackAlbumId === targetAlbumId ||
    trackAlbumId === `dap::${targetAlbumId}` ||
    `dap::${trackAlbumId}` === targetAlbumId
  );
}

function resolveLocalAlbumIdForPath(
  state: AppStoreState,
  targetPath: string,
): string | null {
  const normalized = targetPath.trim().toLowerCase().replace(/\//g, '\\').replace(/\\+$/, '');
  if (!normalized) return null;

  const cur = !state.playback.isAudition ? state.playback.currentTrack : null;
  if (
    cur &&
    cur.albumId &&
    !cur.albumId.startsWith('dap::') &&
    !cur.albumId.startsWith('optical::')
  ) {
    const curPath = cur.filePath.trim().toLowerCase().replace(/\//g, '\\').replace(/\\+$/, '');
    if (curPath === normalized) {
      return cur.albumId;
    }
  }

  let bestAlbumId: string | null = null;
  let bestLen = -1;
  for (const album of state.localAlbums) {
    const folder = album.folderPath
      .trim()
      .toLowerCase()
      .replace(/\//g, '\\')
      .replace(/\\+$/, '');
    if (!folder) continue;
    if (normalized === folder || normalized.startsWith(`${folder}\\`)) {
      if (folder.length > bestLen) {
        bestLen = folder.length;
        bestAlbumId = album.id;
      }
    }
  }
  return bestAlbumId;
}

const DEFAULT_PLAYBACK_STATE: PlaybackState = {
  isPlaying: false,
  isAudition: false,
  currentTrack: null,
  auditionTrack: null,
  positionSecs: 0,
  durationSecs: 0,
  volume: 85,
  muted: false,
  loopMode: 'list',
  codecInfo: '',
  sampleRate: 0,
  bitDepth: 0,
  channels: 2,
  wasapiExclusive: false,
  audioDevice: 'auto',
  activeAudioDevice: 'auto',
  deviceFallbackReason: null,
  standbyDeviceName: null,
  idleExclusiveReleased: false,
  playbackError: null,
  buffering: false,
  bufferingText: null,
  gracefulStopMode: 'off',
  gracefulStopTargetAt: null,
  gracefulStopWaitTrackEnd: true,
  ramPreloadActive: false,
  ramPreloadBytes: 0,
  dopActive: false,
  proAudioActive: false,
  channelGuardEnabled: true,
  channelGuardActive: false,
  channelGuardNote: null,
  queue: [],
  queueIndex: 0,
  queueRevision: 0,
  queueTotal: 0,
  queueOmitted: false,
  bitrateKbps: 0,
  bitPerfectMode: true,
  dsdOutputMode: 'pcm',
  configuredDeviceName: '系统默认',
  activeDeviceName: '系统默认',
  signalPath: DEFAULT_SIGNAL_PATH,
};

const DEFAULT_SITE_AUTH: SiteAuthStatus = {
  loggedIn: false,
  phoneMasked: null,
  checkedAt: 0,
};

const DEFAULT_BAIDU_AUTH: BaiduAuthStatus = {
  configured: false,
  oauthConnected: false,
  webSessionReady: false,
  userName: null,
  vipType: 0,
  totalBytes: 0,
  usedBytes: 0,
};

const DEFAULT_PLAY_HISTORY: LibraryPlayHistorySnapshot = {
  albumStats: [],
  trackStats: [],
};

const DEFAULT_AB_COMPARE: AbCompareState = {
  active: false,
  slotA: null,
  slotB: null,
  currentSlot: 'A',
  displayChannel: 'A',
  blindMode: false,
  blindRevealed: false,
  blindSwapped: false,
  abxActive: false,
  abxListeningTarget: '',
  abxTrialIndex: 0,
  abxTargetTrials: 5,
  abxCompletedTrials: 0,
  abxCorrectCount: 0,
  abxPValue: null,
  abxVerdictLabel: '',
  abxCompleted: false,
  abxHistory: [],
};

const DEFAULT_AB_PASSAGE_LOOP: AbPassageLoopState = {
  mode: 'off',
  trackId: null,
  pointASecs: null,
  pointBSecs: null,
};

interface AppStoreState {
  // Navigation
  activeWorkspace: WorkspaceTab;
  activeSection: CatalogSection;
  searchQuery: string;
  activeFilterParamName: string | null;
  activeFilterParamValue: string | null;
  activeLabel: ActiveLabelContext | null;
  searchFocusToken: number;

  // Site Catalog
  catalogPage: CatalogPage | null;
  catalogLoading: boolean;
  catalogLoadingMore: boolean;
  catalogError: string | null;
  catalogNeedsLogin: boolean;
  newReleaseNotice: NewReleaseNotice | null;
  unreadNewReleases: number;

  // Album Detail Modal
  detailOpen: boolean;
  detailLoading: boolean;
  detailError: string | null;
  selectedAlbumPreview: AlbumCard | null;
  albumDetail: AlbumDetail | null;

  // Auth & Modals
  siteAuth: SiteAuthStatus;
  baiduAuth: BaiduAuthStatus;
  loginModalOpen: boolean;
  baiduWizardModalOpen: boolean;
  passwordPromptTask: DownloadTask | null;
  queueDrawerOpen: boolean;
  nowPlayingOpen: boolean;
  commandPaletteOpen: boolean;
  purityModalOpen: boolean;
  purityModalTab: 'analysis' | 'albumDr' | 'integrity' | 'riplog';
  purityAlbumId: string | null;
  purityTargetPath: string | null;
  purityLoading: boolean;
  purityReport: MasterPurityReport | null;
  purityError: string | null;
  purityTrackTitle: string | null;
  editionDiffModalOpen: boolean;
  editionDiffInitialReq: EditionDiffRequest | null;
  integrityProgress: IntegrityProgressEvent | null;
  repackageModalOpen: boolean;
  repackageAlbumId: string | null;
  repackageAlbumTitle: string | null;
  repackageProgress: RepackageProgressEvent | null;
  tagFilenameModalOpen: boolean;
  tagFilenameAlbumId: string | null;
  tagFilenameAlbumTitle: string | null;
  batchPurityModalOpen: boolean;
  duplicateEditionsModalOpen: boolean;
  coverRematchModalOpen: boolean;
  batchPurityProgress: BatchPurityProgressEvent | null;
  focusLibraryAlbumId: string | null;
  focusDapAlbumId: string | null;
  pendingDapToolModal: 'dedup' | 'coverRematch' | null;

  // Downloads Pipeline
  tasks: DownloadTask[];
  tasksLoading: boolean;
  quickDownloadingIds: Record<string, boolean>;

  // Local Library
  localAlbums: LocalAlbum[];
  allLocalTracks: LocalTrack[];
  allTracksLoading: boolean;
  allLocalTracksLoading: boolean;
  favoriteTracks: LocalTrack[];
  localLoading: boolean;
  localScanning: boolean;
  pruningLibrary: boolean;
  libraryScanProgress: LibraryScanProgressEvent | null;
  playlists: Playlist[];
  smartPlaylists: SmartPlaylistRecord[];
  albumTracksById: Record<string, LocalTrack[]>;
  albumPlayStats: Record<string, AlbumPlayStat>;
  playHistory: LibraryPlayHistorySnapshot;
  coverAutoProgress: CoverAutoProgressEvent | null;
  coverRematchProgress: CoverRematchProgressEvent | null;
  rematchingAlbumIds: Record<string, boolean>;
  currentMediaAssets: TrackMediaAssets | null;
  mediaAssetsLoading: boolean;
  onlineLyricsLoading: boolean;

  // App Self-Updater (GitHub `bwins0668/HIFIdesk`)
  updateInfo: AppUpdateCheckResult | null;
  updateProgress: AppUpdateProgressEvent | null;
  updateBusy: boolean;

  // Portable DAP / Player
  dapSnapshot: DapLibrarySnapshot;
  dapLoading: boolean;
  dapScanning: boolean;
  lanDiscoveredDaps: LanDiscoveredDap[];
  lanDiscovering: boolean;
  pcLanStatus: PcLanServerStatus | null;
  pcLanBusy: boolean;
  handoffBusy: boolean;
  dapFavSyncing: boolean;
  journalSyncing: boolean;
  dapSyncProgress: DapSyncProgressEvent | null;
  dapBatchProgress: DapBatchProgressEvent | null;
  dapEnrichProgress: DapEnrichProgressEvent | null;
  dapJunkProgress: DapJunkProgressEvent | null;
  dapCacheProgress: DapCacheProgressEvent | null;
  dapSyncingKeys: Record<string, boolean>;
  dapCacheStats: DapCacheStats | null;

  // Audio Playback
  playback: PlaybackState;
  playbackProgress: PlaybackProgressEvent;
  currentWaveform: WaveformEnvelope | null;
  currentTrackBookmarks: TrackBookmark[];
  abPassageLoop: AbPassageLoopState;
  audioDevices: AudioDeviceInfo[];
  cloudStreamQueue: CloudStreamQueueState | null;
  cloudStreamLoadingFsId: number | null;

  // v3.0 Reference Transport (DAC Caps, A/B Compare, CUE Split, SACD DSF, Batch Enqueue, Mini Mode)
  dacCapabilities: DacCapabilities | null;
  dacCapabilitiesLoading: boolean;
  abCompare: AbCompareState;
  cueSplitModalOpen: boolean;
  cueSplitPreview: CueSplitPreview | null;
  cueSplitLoading: boolean;
  cueSplitRunning: boolean;
  cueSplitProgress: CueSplitProgressEvent | null;
  sacdExportProgress: SacdExportProgressEvent | null;
  catalogBatchProgress: BatchEnqueueProgressEvent | null;
  miniMode: boolean;

  // v5.0 Physical Optical Drive Transport
  opticalSnapshot: OpticalDiscSnapshot;
  opticalLoading: boolean;
  opticalRipModalOpen: boolean;
  opticalRipPreselectedTracks: number[] | null;
  opticalRipProgress: OpticalRipProgressEvent | null;

  // Settings
  settings: AppSettings;
  settingsLoaded: boolean;

  // Notifications
  toasts: ToastItem[];

  // Actions — Navigation & UI
  setWorkspace: (tab: WorkspaceTab) => void;
  navigateCatalogSection: (section: CatalogSection, opts?: { forceRefresh?: boolean }) => Promise<void>;
  triggerSearchFocus: () => void;
  pushToast: (toast: Omit<ToastItem, 'id'>) => void;
  dismissToast: (id: string) => void;
  setLoginModalOpen: (open: boolean) => void;
  setBaiduWizardModalOpen: (open: boolean) => void;
  setPasswordPromptTask: (task: DownloadTask | null) => void;
  setQueueDrawerOpen: (open: boolean) => void;
  setNowPlayingOpen: (open: boolean) => void;
  setCommandPaletteOpen: (open: boolean) => void;
  setBatchPurityModalOpen: (open: boolean) => void;
  setDuplicateEditionsModalOpen: (open: boolean) => void;
  setCoverRematchModalOpen: (open: boolean) => void;
  setPurityModalTab: (tab: 'analysis' | 'albumDr' | 'integrity' | 'riplog') => void;
  openAlbumDrModal: (albumId: string, folderPath: string, title?: string) => void;
  openIntegrityModal: (albumId: string, folderPath: string, title?: string) => void;
  handleIntegrityProgress: (ev: IntegrityProgressEvent) => void;
  openRipLogModal: (targetPath: string, title?: string, albumId?: string | null) => void;
  inspectTrackPurity: (
    filePath: string,
    trackTitle?: string,
    albumId?: string | null,
  ) => Promise<void>;
  closePurityModal: () => void;
  openEditionDiffModal: (req?: EditionDiffRequest | null) => void;
  closeEditionDiffModal: () => void;
  openRepackageModal: (albumId: string, title: string) => void;
  closeRepackageModal: () => void;
  handleRepackageProgress: (ev: RepackageProgressEvent) => void;
  openTagFilenameModal: (albumId: string, title: string) => void;
  closeTagFilenameModal: () => void;
  setFocusLibraryAlbumId: (albumId: string | null) => void;
  setFocusDapAlbumId: (albumId: string | null) => void;
  setPendingDapToolModal: (modal: 'dedup' | 'coverRematch' | null) => void;
  locateCurrentTrackAlbum: () => void;

  // Actions — Bootstrap
  bootstrapApp: () => Promise<void>;

  // Actions — Site Auth & Catalog
  refreshSiteAuth: () => Promise<SiteAuthStatus>;
  fetchCatalog: (opts?: {
    section?: CatalogSection;
    query?: string;
    filterParamName?: string | null;
    filterParamValue?: string | null;
    label?: ActiveLabelContext | null;
    forceRefresh?: boolean;
  }) => Promise<void>;
  searchCatalog: (query: string) => Promise<void>;
  applyCatalogFilter: (paramName: string | null, paramValue: string | null) => Promise<void>;
  openLabelCatalog: (label: ActiveLabelContext) => Promise<void>;
  loadNextCatalogPage: () => Promise<void>;
  checkNewReleases: (silent?: boolean) => Promise<void>;
  openAlbumDetail: (card: AlbumCard) => Promise<void>;
  openAlbumDetailById: (albumId: string) => Promise<void>;
  closeAlbumDetail: () => void;

  // Actions — Baidu & Pipeline
  setBaiduAuthFromEvent: (status: BaiduAuthStatus) => void;
  refreshBaiduStatus: () => Promise<BaiduAuthStatus>;
  refreshTasks: () => Promise<void>;
  upsertTaskFromEvent: (payload: PipelineUpdatedEvent | DownloadTask) => void;
  enqueueDownload: (input: EnqueueTaskRequest) => Promise<DownloadTask | null>;
  quickDownloadAlbum: (card: AlbumCard) => Promise<DownloadTask | null>;
  submitTaskPassword: (taskId: string, password: string) => Promise<void>;
  retryAllFailedTasks: () => Promise<void>;
  batchControlTasks: (taskIds: string[], action: string) => Promise<void>;
  prioritizeDownloadTasks: (taskIds: string[]) => Promise<void>;
  batchSetTasksDapSync: (taskIds: string[], syncToDap: boolean) => Promise<void>;
  batchSubmitTaskPassword: (password: string, taskIds?: string[] | null) => Promise<void>;

  // Actions — Library
  refreshLibrary: (opts?: { formatFilter?: string | null; query?: string | null; favoritesOnly?: boolean }) => Promise<void>;
  refreshPlayStats: () => Promise<void>;
  refreshPlayHistory: () => Promise<void>;
  refreshAllLocalTracks: (query?: string | null, limit?: number | null) => Promise<LocalTrack[]>;
  refreshFavoriteTracks: () => Promise<void>;
  loadAlbumTracks: (albumId: string) => Promise<LocalTrack[]>;
  scanLibraryAll: () => Promise<void>;
  cancelLibraryScan: () => Promise<void>;
  pruneMissingLibrary: () => Promise<LibraryPruneResult | null>;
  addLibraryFolder: (folderPath: string) => Promise<void>;
  refreshPlaylists: () => Promise<void>;
  loadSmartPlaylists: () => Promise<SmartPlaylistRecord[]>;
  upsertSmartPlaylist: (
    req: SmartPlaylistUpsertRequest,
  ) => Promise<SmartPlaylistRecord | null>;
  deleteSmartPlaylist: (smartId: string) => Promise<boolean>;
  exportPlaylistM3u8: (playlistId: string, playlistName?: string) => Promise<void>;
  importPlaylistM3u8: () => Promise<M3uImportResult | null>;
  loadCurrentTrackMediaAssets: (trackIdOrPath?: string | null) => Promise<void>;
  fetchOnlineLyricsForCurrentTrack: (force?: boolean) => Promise<void>;
  setCurrentTrackLyricOffset: (offsetMs: number) => Promise<void>;
  importLocalLrcForCurrentTrack: () => Promise<void>;
  saveCachedLrcToMusicDir: () => Promise<void>;
  handleLibraryAutoRefreshed: () => Promise<void>;
  toggleAlbumFavorite: (albumId: string) => Promise<void>;
  toggleTrackFavorite: (trackId: string, albumId?: string) => Promise<void>;
  deleteLocalAlbum: (albumId: string, deleteFiles: boolean) => Promise<LibraryDeleteResult | null>;
  deleteLocalTrack: (
    trackId: string,
    albumId: string,
    deleteFiles: boolean,
  ) => Promise<LibraryDeleteResult | null>;
  batchDeleteLocalAlbums: (
    albumIds: string[],
    deleteFiles: boolean,
  ) => Promise<BatchDeleteSummary | null>;
  batchDeleteLocalTracks: (
    trackIds: string[],
    deleteFiles: boolean,
  ) => Promise<BatchDeleteSummary | null>;
  batchSetAlbumsFavorite: (albumIds: string[], favorite: boolean) => Promise<number>;
  batchSetTracksFavorite: (trackIds: string[], favorite: boolean) => Promise<number>;
  batchAddTracksToPlaylist: (playlistId: string, trackIds: string[]) => Promise<number>;
  batchRemoveTracksFromPlaylist: (playlistId: string, trackIds: string[]) => Promise<number>;
  renamePlaylist: (playlistId: string, newName: string) => Promise<Playlist | null>;
  reorderPlaylistTracks: (playlistId: string, orderedTrackIds: string[]) => Promise<number>;
  deduplicatePlaylist: (playlistId: string) => Promise<number>;
  batchDeletePlaylists: (playlistIds: string[]) => Promise<number>;
  batchExportPlaylistsM3u8: (
    playlistIds: string[],
    destDir: string,
  ) => Promise<PlaylistBatchResult | null>;
  autoFetchMissingCovers: (forceRetry?: boolean) => Promise<AutoFetchCoversSummary | null>;
  rematchSingleLocalAlbumCover: (
    albumId: string,
    embedToTracks?: boolean,
  ) => Promise<AlbumCoverUpdateResult | null>;
  setLocalAlbumCoverUrl: (
    albumId: string,
    imageUrl: string,
    embedToTracks: boolean,
  ) => Promise<AlbumCoverUpdateResult | null>;
  setLocalAlbumCoverFile: (
    albumId: string,
    sourceFilePath: string,
    embedToTracks: boolean,
  ) => Promise<AlbumCoverUpdateResult | null>;
  extractLocalAlbumCover: (albumId: string) => Promise<AlbumCoverUpdateResult | null>;
  updateLocalAlbumMeta: (req: UpdateLocalAlbumMetaRequest) => Promise<LocalAlbum | null>;
  updateLocalAlbumOfficialDr: (albumId: string, officialDr: number) => void;
  handleLibraryCoverUpdated: (res: AlbumCoverUpdateResult) => void;
  handleLibraryCoverProgress: (ev: CoverAutoProgressEvent) => void;
  handleLibraryCoverRematchProgress: (ev: CoverRematchProgressEvent) => void;
  handleLibraryScanProgress: (ev: LibraryScanProgressEvent) => void;
  handleBatchPurityProgress: (ev: BatchPurityProgressEvent) => void;

  // Actions — App Self-Updater
  handleUpdaterProgress: (ev: AppUpdateProgressEvent) => void;
  checkUpdateSilent: () => Promise<void>;
  runOneClickUpdate: () => Promise<void>;

  // Actions — Portable DAP / Player
  refreshDapSnapshot: () => Promise<DapLibrarySnapshot>;
  discoverLanDaps: () => Promise<LanDiscoveredDap[]>;
  pairLanDap: (req: LanPairRequest) => Promise<DapLibrarySnapshot>;
  disconnectLanDap: (deviceId: string) => Promise<DapLibrarySnapshot>;
  refreshPcLanStatus: () => Promise<PcLanServerStatus | null>;
  setPcLanShareEnabled: (enabled: boolean) => Promise<void>;
  regeneratePcLanPin: () => Promise<void>;
  pushHandoffToPlayer: (deviceId?: string) => Promise<LanHandoffResult | null>;
  pullHandoffFromPlayer: (deviceId?: string) => Promise<LanHandoffResult | null>;
  syncDapFavorites: (deviceId?: string) => Promise<LanFavoritesSyncResult | null>;
  syncDapJournal: (deviceId?: string) => Promise<JournalSyncResult | null>;
  sendDapRemoteTransport: (
    command: LanTransportCommand,
    deviceId?: string,
  ) => Promise<LanNowPlayingSnapshot | null>;
  loadDapLanAlbumTracks: (deviceId: string, albumId: string) => Promise<DapTrack[]>;
  syncPlaylistToDap: (playlistId: string, deviceId?: string | null) => Promise<void>;
  scanDapLibrary: (deviceId?: string | null) => Promise<DapLibrarySnapshot | null>;
  fixDapUsbConflict: () => Promise<DapLibrarySnapshot | null>;
  selectDapDevice: (deviceId: string) => Promise<DapLibrarySnapshot | null>;
  bindDapCustomFolder: (folderPath: string) => Promise<DapLibrarySnapshot | null>;
  unbindDapCustomFolder: (folderPath: string) => Promise<DapLibrarySnapshot | null>;
  updateDapTrack: (req: DapUpdateTrackRequest) => Promise<DapModifyResult | null>;
  updateDapAlbum: (req: DapUpdateAlbumRequest) => Promise<DapModifyResult | null>;
  deleteDapItems: (req: DapDeleteRequest) => Promise<DapDeleteResult | null>;
  cleanDapJunkFiles: (deviceId: string) => Promise<DapJunkCleanupResult | null>;
  cancelDapJunkCleanup: () => Promise<void>;
  computeDapDiff: (
    deviceIdOrStorageId?: string | null,
    preferredStorageId?: string | null,
  ) => Promise<DapDiffSummary | null>;
  triggerDapEnrich: (deviceId?: string | null, forceOnlineCovers?: boolean) => Promise<void>;
  syncAlbumToDap: (
    localAlbumId: string,
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      overwriteExisting?: boolean;
    },
  ) => Promise<DapSyncResult | null>;
  syncTrackToDap: (
    localTrackId: string,
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      destSubfolderName?: string | null;
      overwriteExisting?: boolean;
    },
  ) => Promise<DapSyncResult | null>;
  syncTaskToDap: (
    downloadTaskId: string,
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      overwriteExisting?: boolean;
    },
  ) => Promise<DapSyncResult | null>;
  syncLocalPathsToDap: (
    localPaths: string[],
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      destSubfolderName?: string | null;
      overwriteExisting?: boolean;
    },
  ) => Promise<DapSyncResult | null>;
  playDapTrack: (deviceId: string, trackId: string) => Promise<void>;
  playDapAlbum: (deviceId: string, albumId: string, startTrackId?: string) => Promise<void>;
  playDapQueue: (deviceId: string, trackIds: string[], startTrackId: string) => Promise<void>;
  setDapAlbumCover: (
    deviceId: string,
    albumId: string,
    opts: { imageUrl?: string | null; sourceFilePath?: string | null; embedToTracks: boolean },
  ) => Promise<AlbumCoverUpdateResult | null>;
  loadDapCacheStats: () => Promise<DapCacheStats | null>;
  clearDapCache: () => Promise<DapCacheStats | null>;
  importDapItemsToLocal: (
    deviceId: string,
    objectIds: string[],
  ) => Promise<DapImportToLocalResult | null>;
  batchSyncAlbumsToDap: (
    albumIds: string[],
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      overwriteExisting?: boolean;
    },
  ) => Promise<DapBatchResult | null>;
  batchImportDapItemsToLocal: (
    deviceId: string,
    objectIds: string[],
    destDir: string,
  ) => Promise<DapBatchResult | null>;
  batchUpdateDapAlbumsArtist: (req: DapBatchTagRequest) => Promise<DapBatchResult | null>;
  cancelDapBatch: () => Promise<void>;
  handleDapStatusEvent: (event: DapStatusEvent) => void;
  handleDapLibraryUpdated: (snapshot: DapLibrarySnapshot) => void;
  handleDapSyncProgress: (progress: DapSyncProgressEvent) => void;
  handleDapBatchProgress: (ev: DapBatchProgressEvent) => void;
  handleDapEnrichProgress: (ev: DapEnrichProgressEvent) => void;
  setDapJunkProgress: (p: DapJunkProgressEvent | null) => void;
  setDapCacheProgress: (p: DapCacheProgressEvent | null) => void;

  // Actions — Player
  setPlaybackFromEvent: (state: PlaybackState) => void;
  handlePlayerProgress: (ev: PlaybackProgressEvent) => void;
  handlePlayerError: (message: string) => void;
  loadCurrentWaveform: (filePath: string) => Promise<void>;
  refreshPlayerState: () => Promise<void>;
  refreshAudioDevices: () => Promise<void>;
  loadAudioDevices: () => Promise<void>;
  setAudioDevice: (deviceId: string) => Promise<void>;
  setWasapiExclusive: (exclusive: boolean) => Promise<void>;
  setBitPerfectMode: (enabled: boolean) => Promise<void>;
  setDsdOutputMode: (mode: 'pcm' | 'native' | string) => Promise<void>;
  applyAudiophileSettings: (opts: {
    autoSwitchUsbDac: boolean;
    dacLockDelayMs: number;
    dsdTargetSampleRate: number;
  }) => Promise<void>;
  playAlbum: (albumId: string, startTrackId?: string) => Promise<void>;
  playTrack: (trackId: string, queueTrackIds?: string[]) => Promise<void>;
  playAudition: (track: AuditionTrack) => Promise<void>;
  playCloudTrack: (
    req: CloudStreamPlayRequest,
    meta?: { albumId?: string; formatBadge?: string; unzipPassword?: string | null },
  ) => Promise<void>;
  downloadCurrentCloudTrack: () => Promise<DownloadTask | null>;
  togglePlay: () => Promise<void>;
  seekPlayer: (positionSecs: number) => Promise<void>;
  nextTrack: () => Promise<void>;
  prevTrack: () => Promise<void>;
  setVolume: (volume: number) => Promise<void>;
  setMuted: (muted: boolean) => Promise<void>;
  cycleLoopMode: () => Promise<void>;
  playNextInQueue: (tracksOrIds: LocalTrack[] | string[]) => Promise<void>;
  appendTracksToQueue: (tracksOrIds: LocalTrack[] | string[]) => Promise<void>;
  removeQueueIndex: (index: number) => Promise<void>;
  removeQueueIndices: (indices: number[]) => Promise<void>;
  promoteQueueIndices: (indices: number[]) => Promise<void>;
  deduplicateQueue: () => Promise<void>;
  clearPlayedQueue: () => Promise<void>;
  groupQueueByClockDomain: () => Promise<void>;
  moveQueueItem: (fromIndex: number, toIndex: number) => Promise<void>;
  clearPlaybackQueue: () => Promise<void>;
  loadCurrentTrackBookmarks: (trackId?: string | null) => Promise<void>;
  upsertTrackBookmark: (positionSecs: number, label?: string) => Promise<TrackBookmark | null>;
  deleteTrackBookmark: (bookmarkId: string) => Promise<void>;
  cycleAbPassageLoop: () => void;
  clearAbPassageLoop: () => void;
  saveQueueAsPlaylist: (name: string) => Promise<Playlist | null>;
  setGracefulStopMode: (mode: GracefulStopMode, waitTrackEnd?: boolean) => Promise<void>;
  setRamPreloadMaxMb: (maxMb: number) => Promise<void>;
  probeDacCapabilities: (deviceId?: string | null) => Promise<DacCapabilities | null>;
  setChannelGuardEnabled: (enabled: boolean) => Promise<void>;
  setReleaseExclusiveOnPause: (enabled: boolean) => Promise<void>;
  adoptSystemDefaultAudioDevice: () => Promise<void>;

  // Actions — Physical Optical Drive Transport
  refreshOpticalStatus: (forceReprobe?: boolean) => Promise<OpticalDiscSnapshot | null>;
  selectOpticalDrive: (driveLetter: string) => Promise<OpticalDiscSnapshot | null>;
  ejectOpticalDisc: (driveLetter?: string) => Promise<OpticalDiscSnapshot | null>;
  playOpticalDisc: (startTrackNo?: number) => Promise<void>;
  playOpticalTracks: (
    trackNumbers: number[],
    mode?: 'replace' | 'next' | 'append',
  ) => Promise<void>;
  updateOpticalDiscMeta: (
    req: OpticalUpdateMetaRequest,
  ) => Promise<OpticalDiscSnapshot | null>;
  refreshOpticalCoverOnline: () => Promise<OpticalDiscSnapshot | null>;
  setOpticalDiscCoverUrl: (
    discId: string,
    imageUrl: string,
  ) => Promise<OpticalDiscSnapshot | null>;
  setOpticalDiscCoverFile: (
    discId: string,
    filePath: string,
  ) => Promise<OpticalDiscSnapshot | null>;
  openOpticalRipModal: (trackNumbers?: number[] | null) => void;
  closeOpticalRipModal: () => void;
  startOpticalRip: (req: OpticalRipRequest) => Promise<OpticalRipResult | null>;
  cancelOpticalRip: () => Promise<boolean>;
  handleOpticalStatusChanged: (snapshot: OpticalDiscSnapshot) => void;
  handleOpticalRipProgress: (ev: OpticalRipProgressEvent) => void;

  // Actions — Master A/B Compare, CUE Split, SACD Export, Catalog Batch & Mini Window
  setAbCompareSlot: (slot: 'A' | 'B', trackId: string) => Promise<AbCompareState | null>;
  switchAbCompare: (targetSlot?: string | null) => Promise<AbCompareState | null>;
  setAbCompareBlindMode: (blind: boolean, reveal?: boolean) => Promise<AbCompareState | null>;
  startAbxCompare: (targetTrials?: number) => Promise<void>;
  listenAbxCompare: (target: 'A' | 'B' | 'X') => Promise<void>;
  submitAbxGuess: (guess: 'A' | 'B') => Promise<void>;
  clearAbCompare: () => Promise<void>;
  openCueSplitModal: (cuePath: string) => Promise<void>;
  closeCueSplitModal: () => void;
  executeCueSplit: (
    outputDir?: string | null,
    autoImport?: boolean,
  ) => Promise<CueSplitResult | null>;
  cancelCueSplit: () => Promise<void>;
  handleCueSplitProgress: (ev: CueSplitProgressEvent) => void;
  extractSacdIsoToDsf: (
    isoPath: string,
    outputDir?: string | null,
    trackNumbers?: number[] | null,
  ) => Promise<SacdExportResult | null>;
  cancelSacdExtract: () => Promise<void>;
  handleSacdExportProgress: (ev: SacdExportProgressEvent) => void;
  enqueueCatalogBatch: (
    albumIds: string[],
    syncToDap?: boolean,
  ) => Promise<BatchEnqueueResult | null>;
  handleCatalogBatchProgress: (ev: BatchEnqueueProgressEvent) => void;
  setMiniMode: (mini: boolean) => Promise<void>;

  // Actions — Settings & System
  refreshSettings: () => Promise<void>;
  saveSettings: (next: AppSettings, opts?: { silent?: boolean }) => Promise<boolean>;
  updateSettings: (patch: Partial<AppSettings>, opts?: { silent?: boolean }) => Promise<boolean>;
  setMediaKeysEnabled: (enabled: boolean) => Promise<void>;
  exportBackupBundle: () => Promise<void>;
  importBackupBundle: () => Promise<void>;
  exportJournalSnapshot: () => Promise<void>;
  importJournalSnapshot: () => Promise<void>;
  handleNewReleaseEvent: (notice: NewReleaseNotice) => void;
}

export const useAppStore = create<AppStoreState>((set, get) => ({
  activeWorkspace: 'catalog',
  activeSection: 'Home',
  searchQuery: '',
  activeFilterParamName: null,
  activeFilterParamValue: null,
  activeLabel: null,
  searchFocusToken: 0,

  catalogPage: null,
  catalogLoading: false,
  catalogLoadingMore: false,
  catalogError: null,
  catalogNeedsLogin: false,
  newReleaseNotice: null,
  unreadNewReleases: 0,

  detailOpen: false,
  detailLoading: false,
  detailError: null,
  selectedAlbumPreview: null,
  albumDetail: null,

  siteAuth: DEFAULT_SITE_AUTH,
  baiduAuth: DEFAULT_BAIDU_AUTH,
  loginModalOpen: false,
  baiduWizardModalOpen: false,
  passwordPromptTask: null,
  queueDrawerOpen: false,
  nowPlayingOpen: false,
  commandPaletteOpen: false,
  purityModalOpen: false,
  purityModalTab: 'analysis',
  purityAlbumId: null,
  purityTargetPath: null,
  purityLoading: false,
  purityReport: null,
  purityError: null,
  purityTrackTitle: null,
  editionDiffModalOpen: false,
  editionDiffInitialReq: null,
  integrityProgress: null,
  repackageModalOpen: false,
  repackageAlbumId: null,
  repackageAlbumTitle: null,
  repackageProgress: null,
  tagFilenameModalOpen: false,
  tagFilenameAlbumId: null,
  tagFilenameAlbumTitle: null,
  batchPurityModalOpen: false,
  duplicateEditionsModalOpen: false,
  coverRematchModalOpen: false,
  batchPurityProgress: null,
  focusLibraryAlbumId: null,
  focusDapAlbumId: null,
  pendingDapToolModal: null,

  tasks: [],
  tasksLoading: false,
  quickDownloadingIds: {},

  localAlbums: [],
  allLocalTracks: [],
  allTracksLoading: false,
  allLocalTracksLoading: false,
  favoriteTracks: [],
  localLoading: false,
  localScanning: false,
  pruningLibrary: false,
  libraryScanProgress: null,
  playlists: [],
  smartPlaylists: [],
  albumTracksById: {},
  albumPlayStats: {},
  playHistory: DEFAULT_PLAY_HISTORY,
  coverAutoProgress: null,
  coverRematchProgress: null,
  rematchingAlbumIds: {},
  currentMediaAssets: null,
  mediaAssetsLoading: false,
  onlineLyricsLoading: false,

  updateInfo: null,
  updateProgress: null,
  updateBusy: false,

  dapSnapshot: DEFAULT_DAP_SNAPSHOT,
  dapLoading: false,
  dapScanning: false,
  lanDiscoveredDaps: [],
  lanDiscovering: false,
  pcLanStatus: null,
  pcLanBusy: false,
  handoffBusy: false,
  dapFavSyncing: false,
  journalSyncing: false,
  dapSyncProgress: null,
  dapBatchProgress: null,
  dapEnrichProgress: null,
  dapJunkProgress: null,
  dapCacheProgress: null,
  dapSyncingKeys: {},
  dapCacheStats: null,

  playback: DEFAULT_PLAYBACK_STATE,
  playbackProgress: DEFAULT_PLAYBACK_PROGRESS,
  currentWaveform: null,
  currentTrackBookmarks: [],
  abPassageLoop: DEFAULT_AB_PASSAGE_LOOP,
  audioDevices: [],
  cloudStreamQueue: null,
  cloudStreamLoadingFsId: null,

  dacCapabilities: null,
  dacCapabilitiesLoading: false,
  abCompare: DEFAULT_AB_COMPARE,
  cueSplitModalOpen: false,
  cueSplitPreview: null,
  cueSplitLoading: false,
  cueSplitRunning: false,
  cueSplitProgress: null,
  sacdExportProgress: null,
  catalogBatchProgress: null,
  miniMode: false,

  opticalSnapshot: DEFAULT_OPTICAL_SNAPSHOT,
  opticalLoading: false,
  opticalRipModalOpen: false,
  opticalRipPreselectedTracks: null,
  opticalRipProgress: null,

  settings: DEFAULT_SETTINGS,
  settingsLoaded: false,

  toasts: [],

  setWorkspace: (tab) => set({ activeWorkspace: tab }),

  navigateCatalogSection: async (section, opts) => {
    const safeSection: CatalogSection = section === 'FreeAudition' ? 'Home' : section;
    set({
      activeWorkspace: 'catalog',
      activeSection: safeSection,
      activeFilterParamName: null,
      activeFilterParamValue: null,
      activeLabel: null,
      ...(safeSection === 'Latest' ? { unreadNewReleases: 0 } : {}),
    });
    await get().fetchCatalog({
      section: safeSection,
      query: safeSection === 'Search' ? get().searchQuery : undefined,
      filterParamName: null,
      filterParamValue: null,
      label: null,
      forceRefresh: opts?.forceRefresh ?? false,
    });
  },

  triggerSearchFocus: () => {
    set((s) => ({
      commandPaletteOpen: true,
      searchFocusToken: s.searchFocusToken + 1,
    }));
  },

  pushToast: (toast) => {
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const hasActions = Boolean(toast.actions && toast.actions.length > 0);
    set((s) => ({ toasts: [...s.toasts.slice(-4), { ...toast, id }] }));
    window.setTimeout(
      () => {
        set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
      },
      hasActions ? 8000 : 4200,
    );
  },

  dismissToast: (id) => {
    set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
  },

  setLoginModalOpen: (open) => set({ loginModalOpen: open }),
  setBaiduWizardModalOpen: (open) => set({ baiduWizardModalOpen: open }),
  setPasswordPromptTask: (task) => set({ passwordPromptTask: task }),
  setQueueDrawerOpen: (open) => set({ queueDrawerOpen: open }),
  setNowPlayingOpen: (open) => set({ nowPlayingOpen: open }),
  setCommandPaletteOpen: (open) => set({ commandPaletteOpen: open }),
  setBatchPurityModalOpen: (open) => set({ batchPurityModalOpen: open }),
  setDuplicateEditionsModalOpen: (open) => set({ duplicateEditionsModalOpen: open }),
  setCoverRematchModalOpen: (open) => set({ coverRematchModalOpen: open }),

  setPurityModalTab: (tab) => set({ purityModalTab: tab }),

  openAlbumDrModal: (albumId, folderPath, title) => {
    const trimmedAlbumId = (albumId || '').trim();
    const trimmedFolder = (folderPath || '').trim();
    const cleanTitle = title?.trim() || null;
    purityRequestSeq += 1;
    if (get().integrityProgress?.running) {
      void tauriApi.libraryCancelIntegrityVerify().catch(() => {});
    }
    set({
      purityModalOpen: true,
      purityModalTab: 'albumDr',
      purityAlbumId: trimmedAlbumId || null,
      purityTargetPath: trimmedFolder || null,
      purityTrackTitle: cleanTitle,
      purityLoading: false,
      purityReport: null,
      purityError: null,
      integrityProgress: null,
    });
  },

  openIntegrityModal: (albumId, folderPath, title) => {
    const trimmedAlbumId = (albumId || '').trim();
    const trimmedFolder = (folderPath || '').trim();
    const cleanTitle = title?.trim() || null;
    purityRequestSeq += 1;
    const prev = get();
    const sameActiveTarget =
      prev.purityModalOpen &&
      prev.purityModalTab === 'integrity' &&
      prev.integrityProgress?.running &&
      prev.integrityProgress.albumId === trimmedAlbumId;
    if (prev.integrityProgress?.running && !sameActiveTarget) {
      void tauriApi.libraryCancelIntegrityVerify().catch(() => {});
    }
    set((s) => ({
      purityModalOpen: true,
      purityModalTab: 'integrity',
      purityAlbumId: trimmedAlbumId || null,
      purityTargetPath: trimmedFolder || null,
      purityTrackTitle: cleanTitle,
      purityLoading: false,
      purityReport: null,
      purityError: null,
      integrityProgress:
        sameActiveTarget &&
        s.integrityProgress?.running &&
        s.integrityProgress.albumId === trimmedAlbumId
          ? s.integrityProgress
          : null,
    }));
  },

  handleIntegrityProgress: (ev) => {
    if (!get().purityModalOpen) {
      if (get().integrityProgress !== null) {
        set({ integrityProgress: null });
      }
      return;
    }
    set({ integrityProgress: ev.running ? ev : null });
  },

  openRipLogModal: (targetPath, title, albumId) => {
    const trimmed = (targetPath || '').trim();
    const cleanTitle = title?.trim() || null;
    const resolvedAlbumId =
      albumId !== undefined
        ? albumId?.trim() || null
        : resolveLocalAlbumIdForPath(get(), trimmed);
    purityRequestSeq += 1;
    if (get().integrityProgress?.running) {
      void tauriApi.libraryCancelIntegrityVerify().catch(() => {});
    }
    set({
      purityModalOpen: true,
      purityModalTab: 'riplog',
      purityAlbumId: resolvedAlbumId,
      purityTargetPath: trimmed || null,
      purityTrackTitle: cleanTitle,
      purityLoading: false,
      purityReport: null,
      purityError: null,
      integrityProgress: null,
    });
  },

  inspectTrackPurity: async (filePath, trackTitle, albumId) => {
    const trimmed = (filePath || '').trim();
    const cleanTitle = trackTitle?.trim() || null;
    const resolvedAlbumId =
      albumId !== undefined
        ? albumId?.trim() || null
        : resolveLocalAlbumIdForPath(get(), trimmed);

    if (get().integrityProgress?.running) {
      void tauriApi.libraryCancelIntegrityVerify().catch(() => {});
    }

    if (!isReadableLocalPath(trimmed)) {
      purityRequestSeq += 1;
      set({
        purityModalOpen: true,
        purityModalTab: 'analysis',
        purityAlbumId: resolvedAlbumId,
        purityTargetPath: trimmed || null,
        purityLoading: false,
        purityReport: null,
        purityError: '仅支持检测本地音频文件',
        purityTrackTitle: cleanTitle,
        integrityProgress: null,
      });
      return;
    }

    if (!isTauriRuntime()) {
      purityRequestSeq += 1;
      set({
        purityModalOpen: true,
        purityModalTab: 'analysis',
        purityAlbumId: resolvedAlbumId,
        purityTargetPath: trimmed,
        purityLoading: false,
        purityReport: null,
        purityError: '请在桌面客户端中运行音源检测',
        purityTrackTitle: cleanTitle,
        integrityProgress: null,
      });
      return;
    }

    const seq = ++purityRequestSeq;
    set({
      purityModalOpen: true,
      purityModalTab: 'analysis',
      purityAlbumId: resolvedAlbumId,
      purityTargetPath: trimmed,
      purityLoading: true,
      purityReport: null,
      purityError: null,
      purityTrackTitle: cleanTitle,
      integrityProgress: null,
    });

    try {
      const report = await tauriApi.libraryInspectTrackPurity(trimmed);
      if (purityRequestSeq !== seq) return;
      set({
        purityReport: report,
        purityLoading: false,
        purityError: null,
      });
    } catch (err) {
      if (purityRequestSeq !== seq) return;
      const parsed = parseIpcError(err);
      set({
        purityReport: null,
        purityLoading: false,
        purityError: parsed.message,
      });
    }
  },

  closePurityModal: () => {
    purityRequestSeq += 1;
    if (get().integrityProgress?.running) {
      void tauriApi.libraryCancelIntegrityVerify().catch(() => {});
    }
    set({
      purityModalOpen: false,
      purityModalTab: 'analysis',
      purityAlbumId: null,
      purityTargetPath: null,
      purityLoading: false,
      purityReport: null,
      purityError: null,
      purityTrackTitle: null,
      integrityProgress: null,
    });
  },

  openEditionDiffModal: (req = null) => {
    set({
      editionDiffModalOpen: true,
      editionDiffInitialReq: req ?? null,
    });
  },

  closeEditionDiffModal: () => {
    set({
      editionDiffModalOpen: false,
      editionDiffInitialReq: null,
    });
  },

  openRepackageModal: (albumId, title) => {
    const trimmedId = (albumId || '').trim();
    if (!trimmedId) return;
    const cleanTitle = (title || '').trim() || null;
    set((s) => ({
      repackageModalOpen: true,
      repackageAlbumId: trimmedId,
      repackageAlbumTitle: cleanTitle,
      repackageProgress:
        s.repackageProgress?.running && s.repackageProgress.albumId === trimmedId
          ? s.repackageProgress
          : null,
    }));
  },

  closeRepackageModal: () => {
    if (get().repackageProgress?.running) return;
    set({
      repackageModalOpen: false,
      repackageAlbumId: null,
      repackageAlbumTitle: null,
      repackageProgress: null,
    });
  },

  handleRepackageProgress: (ev) => {
    set({ repackageProgress: ev.running ? ev : null });
  },

  openTagFilenameModal: (albumId, title) => {
    const trimmedId = (albumId || '').trim();
    if (!trimmedId) return;
    const cleanTitle = (title || '').trim() || null;
    set({
      tagFilenameModalOpen: true,
      tagFilenameAlbumId: trimmedId,
      tagFilenameAlbumTitle: cleanTitle,
    });
  },

  closeTagFilenameModal: () => {
    set({
      tagFilenameModalOpen: false,
      tagFilenameAlbumId: null,
      tagFilenameAlbumTitle: null,
    });
  },

  setFocusLibraryAlbumId: (albumId) => set({ focusLibraryAlbumId: albumId }),
  setFocusDapAlbumId: (albumId) => set({ focusDapAlbumId: albumId }),
  setPendingDapToolModal: (modal) => set({ pendingDapToolModal: modal }),

  locateCurrentTrackAlbum: () => {
    const { playback } = get();
    const cur = playback.currentTrack;
    if (!cur || playback.isAudition) return;
    if (cur.id.startsWith('optical::') || cur.albumId?.startsWith('optical::')) {
      set({
        nowPlayingOpen: false,
        queueDrawerOpen: false,
      });
      get().setWorkspace('optical');
      return;
    }
    if (!cur.albumId) return;
    if (cur.id.startsWith('dap::')) {
      set({
        nowPlayingOpen: false,
        queueDrawerOpen: false,
        focusDapAlbumId: cur.albumId,
        activeWorkspace: 'dap',
      });
    } else {
      set({
        nowPlayingOpen: false,
        queueDrawerOpen: false,
        focusLibraryAlbumId: cur.albumId,
        activeWorkspace: 'library',
      });
    }
  },

  bootstrapApp: async () => {
    if (!isTauriRuntime()) {
      set({ settingsLoaded: true });
      return;
    }

    if (!coverRematchListenerUnlisten && !coverRematchListenerPending) {
      coverRematchListenerPending = true;
      void tauriApi
        .onLibraryCoverRematchProgress((ev) => {
          get().handleLibraryCoverRematchProgress(ev);
        })
        .then((unlisten) => {
          coverRematchListenerUnlisten = unlisten;
          coverRematchListenerPending = false;
        })
        .catch(() => {
          coverRematchListenerPending = false;
        });
    }

    // Stage 1: Hydrate critical local state immediately (no network / USB / optical wait)
    await Promise.allSettled([
      get().refreshSettings(),
      get().refreshLibrary(),
      get().refreshPlayHistory(),
      get().refreshFavoriteTracks(),
      get().refreshPlaylists(),
      get().loadSmartPlaylists(),
      get().refreshPlayerState(),
      get().refreshAudioDevices(),
      get().refreshTasks(),
      tauriApi
        .abCompareGetState()
        .then((abCompare) => set({ abCompare: { ...DEFAULT_AB_COMPARE, ...abCompare } }))
        .catch(() => {}),
    ]);

    // Stage 2: Defer peripheral hardware & network probes off the startup critical path
    window.setTimeout(() => {
      void get()
        .refreshSiteAuth()
        .catch(() => {});
      void get()
        .refreshBaiduStatus()
        .catch(() => {});
      void get()
        .refreshDapSnapshot()
        .catch(() => {});
      void get()
        .refreshOpticalStatus(false)
        .catch(() => null);
      void get()
        .refreshPcLanStatus()
        .catch(() => null);

      const { settings: loadedSettings, localAlbums: loadedAlbums } = get();
      if (
        loadedSettings.autoFetchOnlineCovers !== false &&
        loadedAlbums.some((a) => !a.coverPath)
      ) {
        void tauriApi.libraryAutoFetchMissingCovers(false).catch(() => {
          // Silent background cover backfill
        });
      }

      if (!get().catalogPage && !get().catalogLoading) {
        void get()
          .fetchCatalog({ section: get().activeSection, forceRefresh: false })
          .catch(() => {});
      }
      void get()
        .checkNewReleases(true)
        .catch(() => {});
    }, 0);

    window.setTimeout(() => {
      void get()
        .checkUpdateSilent()
        .catch(() => {});
    }, 5000);
  },

  refreshSiteAuth: async () => {
    try {
      const status = await tauriApi.siteAuthStatus();
      set({ siteAuth: status, ...(status.loggedIn ? { catalogNeedsLogin: false } : {}) });
      return status;
    } catch {
      return get().siteAuth;
    }
  },

  fetchCatalog: async (opts) => {
    const state = get();
    const section = opts?.section ?? state.activeSection;
    const query = opts?.query !== undefined ? opts.query : state.searchQuery;
    const filterParamName =
      opts?.filterParamName !== undefined ? opts.filterParamName : state.activeFilterParamName;
    const filterParamValue =
      opts?.filterParamValue !== undefined ? opts.filterParamValue : state.activeFilterParamValue;
    const label = opts?.label !== undefined ? opts.label : state.activeLabel;

    const seq = ++catalogFetchSeq;
    set({
      activeSection: section,
      searchQuery: query,
      activeFilterParamName: filterParamName,
      activeFilterParamValue: filterParamValue,
      activeLabel: label,
      catalogLoading: true,
      catalogError: null,
    });

    try {
      const page = await tauriApi.siteFetchCatalog({
        section,
        query: section === 'Search' ? query : null,
        filterParamName,
        filterParamValue,
        labelId: section === 'Chanpai' && label ? label.id : null,
        forceRefresh: opts?.forceRefresh ?? false,
      });
      if (seq !== catalogFetchSeq) return;
      set({
        catalogPage: page,
        catalogLoading: false,
        catalogNeedsLogin: false,
        catalogError: null,
      });
    } catch (err) {
      if (seq !== catalogFetchSeq) return;
      const parsed = parseIpcError(err);
      if (parsed.isSiteAuthRequired) {
        set({
          catalogLoading: false,
          catalogNeedsLogin: true,
          catalogError: null,
          siteAuth: { ...get().siteAuth, loggedIn: false },
        });
      } else {
        set({
          catalogLoading: false,
          catalogError: parsed.message,
        });
      }
    }
  },

  searchCatalog: async (query) => {
    const trimmed = query.trim();
    if (!trimmed) {
      await get().navigateCatalogSection('Home');
      return;
    }
    set({
      activeWorkspace: 'catalog',
      activeSection: 'Search',
      searchQuery: trimmed,
      activeFilterParamName: null,
      activeFilterParamValue: null,
      activeLabel: null,
    });
    await get().fetchCatalog({
      section: 'Search',
      query: trimmed,
      filterParamName: null,
      filterParamValue: null,
      label: null,
      forceRefresh: false,
    });
  },

  applyCatalogFilter: async (paramName, paramValue) => {
    const state = get();
    const isSame =
      state.activeFilterParamName === paramName && state.activeFilterParamValue === paramValue;
    await get().fetchCatalog({
      section: state.activeSection,
      filterParamName: isSame ? null : paramName,
      filterParamValue: isSame ? null : paramValue,
      forceRefresh: false,
    });
  },

  openLabelCatalog: async (label) => {
    set({
      activeWorkspace: 'catalog',
      activeSection: 'Chanpai',
      activeLabel: label,
      activeFilterParamName: null,
      activeFilterParamValue: null,
    });
    await get().fetchCatalog({
      section: 'Chanpai',
      label,
      forceRefresh: false,
    });
  },

  loadNextCatalogPage: async () => {
    const { catalogPage, catalogLoadingMore, activeSection } = get();
    if (!catalogPage?.nextCursorUrl || catalogLoadingMore) return;

    const requestedCursor = catalogPage.nextCursorUrl;
    const requestedSection = activeSection;
    set({ catalogLoadingMore: true });
    try {
      const nextPage = await tauriApi.siteFetchNextPage(requestedSection, requestedCursor);
      set((s) => {
        if (!s.catalogPage) {
          return { catalogPage: nextPage, catalogLoadingMore: false };
        }
        if (
          s.activeSection !== requestedSection ||
          s.catalogPage.nextCursorUrl !== requestedCursor
        ) {
          return { catalogLoadingMore: false };
        }
        const seenIds = new Set(s.catalogPage.items.map((item) => item.id));
        const mergedItems = [
          ...s.catalogPage.items,
          ...nextPage.items.filter((item) => !seenIds.has(item.id)),
        ];
        const mergedLatest = s.catalogPage.latestGroups.map((g) => ({
          ...g,
          items: [...g.items],
        }));
        for (const group of nextPage.latestGroups) {
          const existing = mergedLatest.find((g) => g.date === group.date);
          if (existing) {
            const existingIds = new Set(existing.items.map((i) => i.id));
            existing.items = [
              ...existing.items,
              ...group.items.filter((i) => !existingIds.has(i.id)),
            ];
          } else {
            mergedLatest.push(group);
          }
        }
        return {
          catalogPage: {
            ...s.catalogPage,
            items: mergedItems,
            latestGroups: mergedLatest,
            nextCursorUrl: nextPage.nextCursorUrl,
            fetchedAt: nextPage.fetchedAt,
          },
          catalogLoadingMore: false,
        };
      });
    } catch (err) {
      const parsed = parseIpcError(err);
      set({ catalogLoadingMore: false });
      if (parsed.isSiteAuthRequired) {
        set({ catalogNeedsLogin: true, loginModalOpen: true });
      } else {
        get().pushToast({
          tone: 'error',
          title: '加载下一页失败',
          description: parsed.message,
        });
      }
    }
  },

  checkNewReleases: async (silent = false) => {
    try {
      const notice = await tauriApi.siteCheckNewReleases();
      if (notice && notice.newCount > 0) {
        get().handleNewReleaseEvent(notice);
      } else if (!silent) {
        get().pushToast({
          tone: 'info',
          title: '已是最新目录',
          description: '官网暂无新增 Hi-Res 专辑',
        });
      }
    } catch {
      // Ignore silent background poll failures when logged out
    }
  },

  handleNewReleaseEvent: (notice) => {
    set((s) => ({
      newReleaseNotice: notice,
      unreadNewReleases:
        s.activeWorkspace === 'catalog' && s.activeSection === 'Latest'
          ? 0
          : notice.newCount,
    }));
    if (notice.newCount > 0) {
      const preview = notice.latestTitles.slice(0, 2).join('、');
      get().pushToast({
        tone: 'info',
        title: `发现 ${notice.newCount} 张新上架专辑`,
        description: preview ? `${notice.latestDate} · ${preview}` : notice.latestDate,
      });
    }
  },

  openAlbumDetail: async (card) => {
    const seq = ++albumDetailFetchSeq;
    set({
      detailOpen: true,
      detailLoading: true,
      detailError: null,
      selectedAlbumPreview: card,
      albumDetail: null,
    });
    try {
      const detail = await tauriApi.siteFetchAlbumDetail(card.id, false);
      if (seq !== albumDetailFetchSeq) return;
      set({ albumDetail: detail, detailLoading: false, detailError: null });
    } catch (err) {
      if (seq !== albumDetailFetchSeq) return;
      const parsed = parseIpcError(err);
      if (parsed.isSiteAuthRequired) {
        set({
          detailLoading: false,
          detailOpen: false,
          catalogNeedsLogin: true,
          loginModalOpen: true,
        });
      } else {
        set({ detailLoading: false, detailError: parsed.message });
      }
    }
  },

  openAlbumDetailById: async (albumId) => {
    const seq = ++albumDetailFetchSeq;
    set({
      detailOpen: true,
      detailLoading: true,
      detailError: null,
      selectedAlbumPreview: null,
      albumDetail: null,
    });
    try {
      const detail = await tauriApi.siteFetchAlbumDetail(albumId, false);
      if (seq !== albumDetailFetchSeq) return;
      set({ albumDetail: detail, detailLoading: false, detailError: null });
    } catch (err) {
      if (seq !== albumDetailFetchSeq) return;
      const parsed = parseIpcError(err);
      if (parsed.isSiteAuthRequired) {
        set({
          detailLoading: false,
          detailOpen: false,
          catalogNeedsLogin: true,
          loginModalOpen: true,
        });
      } else {
        set({ detailLoading: false, detailError: parsed.message });
      }
    }
  },

  closeAlbumDetail: () => {
    ++albumDetailFetchSeq;
    set({
      detailOpen: false,
      detailLoading: false,
      detailError: null,
    });
  },

  setBaiduAuthFromEvent: (status) => {
    set({ baiduAuth: status });
  },

  refreshBaiduStatus: async () => {
    try {
      const status = await tauriApi.baiduGetStatus();
      set({ baiduAuth: status });
      return status;
    } catch {
      return get().baiduAuth;
    }
  },

  refreshTasks: async () => {
    set({ tasksLoading: true });
    try {
      const tasks = await tauriApi.pipelineListTasks();
      set({ tasks, tasksLoading: false });
    } catch {
      set({ tasksLoading: false });
    }
  },

  upsertTaskFromEvent: (payload) => {
    const task: DownloadTask = 'task' in payload ? payload.task : payload;
    const fullList: DownloadTask[] | null =
      'tasks' in payload && Array.isArray(payload.tasks) ? payload.tasks : null;

    if (task.id === '__pipeline_snapshot__') {
      if (fullList !== null) {
        const curTasks = get().tasks;
        if (
          curTasks.length === fullList.length &&
          fullList.every(
            (item, i) =>
              curTasks[i]?.id === item.id && isTaskEventUnchanged(curTasks[i], item),
          )
        ) {
          return;
        }
        set({ tasks: fullList });
      }
      return;
    }

    const curTasks = get().tasks;
    const existingIdx = curTasks.findIndex((t) => t.id === task.id);
    if (fullList === null && existingIdx >= 0) {
      if (isTaskEventUnchanged(curTasks[existingIdx], task)) {
        return;
      }
    } else if (
      fullList !== null &&
      curTasks.length === fullList.length &&
      fullList.every(
        (item, i) =>
          curTasks[i]?.id === item.id && isTaskEventUnchanged(curTasks[i], item),
      )
    ) {
      return;
    }

    set((s) => {
      const idx = s.tasks.findIndex((t) => t.id === task.id);
      const prevStage = idx >= 0 ? s.tasks[idx].stage : null;
      const nextTasks = fullList
        ? fullList
        : idx >= 0
          ? s.tasks.map((t, i) => (i === idx ? task : t))
          : [task, ...s.tasks];

      // Refresh local library automatically when a task completes
      if (task.stage === 'Completed' && prevStage !== 'Completed') {
        void get().refreshLibrary();
        get().pushToast({
          tone: 'success',
          title: '下载与解压完成',
          description: `${task.albumTitle} 已导入本地曲库`,
        });
      } else if (task.stage === 'NeedPassword' && prevStage !== 'NeedPassword') {
        get().pushToast({
          tone: 'warning',
          title: '请输入解压密码',
          description: `${task.albumTitle} 需手动输入解压密码`,
        });
      } else if (task.stage === 'NeedBaiduLogin' && prevStage !== 'NeedBaiduLogin') {
        get().pushToast({
          tone: 'warning',
          title: '请先登录百度网盘',
          description: `登录后继续转存 ${task.albumTitle}`,
        });
      }

      return { tasks: nextTasks };
    });
  },

  enqueueDownload: async (input) => {
    try {
      const task = await tauriApi.pipelineEnqueue(input);
      set((s) => {
        const exists = s.tasks.some((t) => t.id === task.id);
        return {
          tasks: exists
            ? s.tasks.map((t) => (t.id === task.id ? task : t))
            : [task, ...s.tasks],
        };
      });
      const partialCount =
        input.selectedFsIds?.length || input.selectedTrackNames?.length || 0;
      const willAutoSync = Boolean(
        input.syncToDap || get().settings.autoSyncDownloadsToDap,
      );
      const dapLabel = get().dapSnapshot.device?.name || '播放器';
      get().pushToast({
        tone: 'success',
        title:
          partialCount > 0
            ? `已加入下载队列（${partialCount} 首）`
            : willAutoSync
              ? `已加入下载，完成后同步至${dapLabel}`
              : '已加入下载队列',
        description: task.albumTitle,
      });
      return task;
    } catch (err) {
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: 'error',
        title: '创建下载任务失败',
        description: parsed.message,
      });
      if (parsed.isBaiduLoginRequired) {
        set({ baiduWizardModalOpen: true });
      }
      return null;
    }
  },

  quickDownloadAlbum: async (card) => {
    const { baiduAuth, quickDownloadingIds } = get();
    if (quickDownloadingIds[card.id]) return null;

    const baiduReady =
      baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;
    if (!baiduReady) {
      get().pushToast({
        tone: 'warning',
        title: '请先连接百度网盘',
        description: '授权后即可直接下载专辑',
      });
      set({ baiduWizardModalOpen: true });
      return null;
    }

    set((s) => ({
      quickDownloadingIds: { ...s.quickDownloadingIds, [card.id]: true },
    }));

    try {
      const detail = await tauriApi.siteFetchAlbumDetail(card.id, false);
      const primaryLink = detail.downloadLinks[0];
      if (!primaryLink) {
        get().pushToast({
          tone: 'warning',
          title: '未找到网盘下载链接',
          description: '已打开专辑详情页',
        });
        albumDetailFetchSeq += 1;
        set({
          detailOpen: true,
          detailLoading: false,
          detailError: null,
          selectedAlbumPreview: card,
          albumDetail: detail,
        });
        return null;
      }

      return await get().enqueueDownload({
        albumId: detail.id,
        albumTitle: detail.title || card.title,
        artist: detail.artist || card.artist,
        coverUrl: detail.coverUrl || card.coverUrl,
        formatBadge: detail.formatSpec || card.formatBadge || 'Hi-Res',
        shareUrl: primaryLink.url,
        sharePwd: primaryLink.pwd ?? null,
        unzipPassword: detail.unzipPassword?.trim() || null,
        targetDir: null,
      });
    } catch (err) {
      const parsed = parseIpcError(err);
      if (parsed.isSiteAuthRequired) {
        set({ catalogNeedsLogin: true, loginModalOpen: true });
      } else {
        get().pushToast({
          tone: 'error',
          title: '解析网盘链接失败',
          description: parsed.message,
        });
      }
      return null;
    } finally {
      set((s) => {
        const next = { ...s.quickDownloadingIds };
        delete next[card.id];
        return { quickDownloadingIds: next };
      });
    }
  },

  submitTaskPassword: async (taskId, password) => {
    await tauriApi.pipelineSubmitPassword(taskId, password);
    set({ passwordPromptTask: null });
    get().pushToast({
      tone: 'info',
      title: '已提交解压密码',
      description: '正在重新解压...',
    });
    void get().refreshTasks();
  },

  retryAllFailedTasks: async () => {
    try {
      const res = await tauriApi.pipelineRetryAllFailed();
      await get().refreshTasks();
      get().pushToast({
        tone: res.affectedCount > 0 ? 'success' : 'info',
        title:
          res.message ||
          (res.affectedCount > 0
            ? `已重试 ${res.affectedCount} 个失败任务`
            : '没有需要重试的任务'),
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '重试失败任务出错',
        description: parseIpcError(err).message,
      });
    }
  },

  batchControlTasks: async (taskIds, action) => {
    const uniqueIds = Array.from(
      new Set(taskIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return;
    try {
      const res = await tauriApi.pipelineBatchControl(uniqueIds, action);
      await get().refreshTasks();
      get().pushToast({
        tone: res.failedCount > 0 ? 'warning' : res.affectedCount > 0 ? 'success' : 'info',
        title: res.message || '已完成批量操作',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量操作失败',
        description: parseIpcError(err).message,
      });
    }
  },

  prioritizeDownloadTasks: async (taskIds) => {
    const uniqueIds = Array.from(
      new Set(taskIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return;
    try {
      const res = await tauriApi.pipelinePrioritizeTasks(uniqueIds);
      await get().refreshTasks();
      get().pushToast({
        tone: res.affectedCount > 0 ? 'success' : 'info',
        title: res.message || '已设为优先下载',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '设为优先下载失败',
        description: parseIpcError(err).message,
      });
    }
  },

  batchSetTasksDapSync: async (taskIds, syncToDap) => {
    const uniqueIds = Array.from(
      new Set(taskIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return;
    try {
      const res = await tauriApi.pipelineBatchSetDapSync(uniqueIds, syncToDap);
      await get().refreshTasks();
      get().pushToast({
        tone: res.affectedCount > 0 ? 'success' : 'info',
        title:
          res.message ||
          (syncToDap ? '已开启完成后同步至播放器' : '已关闭完成后同步至播放器'),
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新同步设置失败',
        description: parseIpcError(err).message,
      });
    }
  },

  batchSubmitTaskPassword: async (password, taskIds) => {
    const res = await tauriApi.pipelineBatchSubmitPassword(password, taskIds ?? null);
    set({ passwordPromptTask: null });
    get().pushToast({
      tone: res.affectedCount > 0 ? 'success' : 'info',
      title: '已批量提交解压密码',
      description: res.message,
    });
    await get().refreshTasks();
  },

  refreshLibrary: async (opts) => {
    const seq = ++libraryRefreshSeq;
    set({ localLoading: true });
    try {
      const albums = await tauriApi.libraryListAlbums(opts);
      if (seq !== libraryRefreshSeq) return;
      set({ localAlbums: albums, localLoading: false });
    } catch {
      if (seq !== libraryRefreshSeq) return;
      set({ localLoading: false });
    }
  },

  refreshPlayStats: async () => {
    if (!isTauriRuntime()) return;
    try {
      const rows = await tauriApi.libraryListPlayStats();
      const next: Record<string, AlbumPlayStat> = {};
      for (const row of rows) {
        if (row && row.albumId) {
          next[row.albumId] = row;
        }
      }
      set({ albumPlayStats: next });
    } catch {
      // Silent background refresh
    }
  },

  refreshPlayHistory: async () => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await tauriApi.libraryGetPlayHistory();
      const albumStats = Array.isArray(snapshot.albumStats) ? snapshot.albumStats : [];
      const trackStats = Array.isArray(snapshot.trackStats) ? snapshot.trackStats : [];
      const nextMap: Record<string, AlbumPlayStat> = {};
      for (const row of albumStats) {
        if (row && row.albumId) {
          nextMap[row.albumId] = row;
        }
      }
      set({
        playHistory: { albumStats, trackStats },
        albumPlayStats: nextMap,
      });
    } catch {
      // Silent background refresh
    }
  },

  refreshAllLocalTracks: async (query, limit) => {
    const seq = ++allTracksRequestSeq;
    set({ allTracksLoading: true, allLocalTracksLoading: true });
    try {
      const tracks = await tauriApi.libraryListAllTracks(query ?? null, limit ?? null);
      if (allTracksRequestSeq !== seq) return tracks;
      set({
        allLocalTracks: tracks,
        allTracksLoading: false,
        allLocalTracksLoading: false,
      });
      return tracks;
    } catch {
      if (allTracksRequestSeq === seq) {
        set({ allTracksLoading: false, allLocalTracksLoading: false });
      }
      return get().allLocalTracks;
    }
  },

  handleLibraryAutoRefreshed: async () => {
    if (!isTauriRuntime()) return;
    if (libraryAutoRefreshDebounceTimer !== null) {
      window.clearTimeout(libraryAutoRefreshDebounceTimer);
      libraryAutoRefreshDebounceTimer = null;
    }
    libraryAutoRefreshDebounceTimer = window.setTimeout(() => {
      libraryAutoRefreshDebounceTimer = null;
      const seq = ++libraryAutoRefreshSeq;
      void (async () => {
        try {
          const [albums, favoriteTracks, playlists] = await Promise.all([
            tauriApi.libraryListAlbums(),
            tauriApi.libraryListFavoriteTracks(),
            tauriApi.libraryListPlaylists(),
          ]);
          if (seq !== libraryAutoRefreshSeq) return;
          set({ localAlbums: albums, favoriteTracks, playlists });
          if (get().allLocalTracks.length > 0) {
            const allTracks = await tauriApi.libraryListAllTracks(null, null);
            if (seq !== libraryAutoRefreshSeq) return;
            set({ allLocalTracks: allTracks });
          }
        } catch {
          // Silent background refresh should never disturb active UI
        }
      })();
    }, 250);
  },

  loadCurrentTrackMediaAssets: async (trackIdOrPath) => {
    if (trackIdOrPath === null) {
      mediaAssetsRequestSeq += 1;
      onlineLyricsRequestSeq += 1;
      set({
        currentMediaAssets: null,
        mediaAssetsLoading: false,
        onlineLyricsLoading: false,
      });
      return;
    }

    const state = get();
    let resolvedTrackId = '';
    let resolvedPath = '';

    if (typeof trackIdOrPath === 'string' && trackIdOrPath.trim().length > 0) {
      const key = trackIdOrPath.trim();
      if (state.playback.currentTrack?.id === key) {
        resolvedTrackId = state.playback.currentTrack.id;
        resolvedPath = state.playback.currentTrack.filePath;
      } else {
        let matchedTrack =
          state.playback.queue.find((t) => t.id === key) ??
          state.allLocalTracks.find((t) => t.id === key) ??
          state.favoriteTracks.find((t) => t.id === key);
        if (!matchedTrack) {
          for (const tracks of Object.values(state.albumTracksById)) {
            const hit = tracks.find((t) => t.id === key);
            if (hit) {
              matchedTrack = hit;
              break;
            }
          }
        }
        if (matchedTrack) {
          resolvedTrackId = matchedTrack.id;
          resolvedPath = matchedTrack.filePath;
        } else if (isReadableLocalPath(key) && (key.includes('\\') || key.includes('/'))) {
          resolvedTrackId = state.playback.currentTrack?.id || key;
          resolvedPath = key;
        }
      }
    } else if (!state.playback.isAudition && state.playback.currentTrack) {
      resolvedTrackId = state.playback.currentTrack.id;
      resolvedPath = state.playback.currentTrack.filePath;
    }

    const trimmedPath = resolvedPath.trim();
    const isWirelessLanDapTrack =
      resolvedTrackId.startsWith('dap::') && /^https?:\/\//i.test(trimmedPath);

    if (isWirelessLanDapTrack && isTauriRuntime()) {
      const seq = ++mediaAssetsRequestSeq;
      onlineLyricsRequestSeq += 1;
      set({ mediaAssetsLoading: true, onlineLyricsLoading: false });
      try {
        const remote = await tauriApi.dapRemoteGetLyrics(resolvedTrackId);
        if (mediaAssetsRequestSeq !== seq) return;
        const syncedLyrics = Array.isArray(remote.syncedLyrics) ? remote.syncedLyrics : [];
        const plainLyrics = remote.plainLyrics ?? null;
        set({
          currentMediaAssets: {
            trackId: resolvedTrackId,
            syncedLyrics,
            plainLyrics,
            lyricSource: remote.lyricSource ?? null,
            lyricOffsetMs: remote.lyricOffsetMs ?? 0,
            bookletImages: [],
            bookletPdfs: [],
          },
          mediaAssetsLoading: false,
        });
      } catch {
        if (mediaAssetsRequestSeq !== seq) return;
        set({ currentMediaAssets: null, mediaAssetsLoading: false });
      }
      return;
    }

    if (!isReadableLocalPath(resolvedPath) || !isTauriRuntime()) {
      mediaAssetsRequestSeq += 1;
      onlineLyricsRequestSeq += 1;
      set({
        currentMediaAssets: null,
        mediaAssetsLoading: false,
        onlineLyricsLoading: false,
      });
      return;
    }

    const filePath = trimmedPath;
    const seq = ++mediaAssetsRequestSeq;
    onlineLyricsRequestSeq += 1;
    set({ mediaAssetsLoading: true, onlineLyricsLoading: false });
    try {
      const assets = await tauriApi.libraryGetTrackMediaAssets(filePath);
      if (mediaAssetsRequestSeq !== seq) return;
      set({
        currentMediaAssets: {
          ...assets,
          trackId: resolvedTrackId || assets.trackId || filePath,
        },
        mediaAssetsLoading: false,
      });
    } catch {
      if (mediaAssetsRequestSeq !== seq) return;
      set({ currentMediaAssets: null, mediaAssetsLoading: false });
    }
  },

  fetchOnlineLyricsForCurrentTrack: async (force = false) => {
    if (!isTauriRuntime()) return;
    const { playback, localAlbums, dapSnapshot, opticalSnapshot } = get();
    const track = !playback.isAudition ? playback.currentTrack : null;
    if (!track || !track.title?.trim()) {
      if (force) {
        get().pushToast({ tone: 'info', title: '暂无可匹配曲目信息' });
      }
      return;
    }

    const trackId = track.id;
    const albumName =
      localAlbums.find((a) => a.id === track.albumId)?.title ||
      dapSnapshot.albums.find(
        (a) => a.id === track.albumId || `dap::${a.id}` === track.albumId,
      )?.title ||
      (track.id.startsWith('optical::') ? opticalSnapshot.albumTitle : '') ||
      '';
    const durationSecs = resolveEffectiveTrackDuration(track, playback.durationSecs, false);

    const seq = ++onlineLyricsRequestSeq;
    set({ onlineLyricsLoading: true });
    try {
      const assets = await tauriApi.libraryFetchOnlineLyrics({
        trackId,
        title: track.title.trim(),
        artist: (track.artist || '').trim(),
        album: albumName.trim(),
        durationSecs,
        force,
      });
      if (onlineLyricsRequestSeq !== seq || get().playback.currentTrack?.id !== trackId) {
        if (onlineLyricsRequestSeq === seq) {
          set({ onlineLyricsLoading: false });
        }
        return;
      }

      set((s) => {
        const prev = s.currentMediaAssets?.trackId === trackId ? s.currentMediaAssets : null;
        return {
          currentMediaAssets: {
            ...assets,
            trackId,
            bookletImages:
              assets.bookletImages && assets.bookletImages.length > 0
                ? assets.bookletImages
                : (prev?.bookletImages ?? []),
            bookletPdfs:
              assets.bookletPdfs && assets.bookletPdfs.length > 0
                ? assets.bookletPdfs
                : (prev?.bookletPdfs ?? []),
            lyricOffsetMs: assets.lyricOffsetMs ?? prev?.lyricOffsetMs ?? 0,
          },
          onlineLyricsLoading: false,
        };
      });

      if (force) {
        if (assets.syncedLyrics.length > 0) {
          get().pushToast({ tone: 'success', title: '已匹配同步歌词' });
        } else if (assets.plainLyrics && assets.plainLyrics.trim().length > 0) {
          get().pushToast({ tone: 'success', title: '已匹配文本歌词' });
        } else {
          get().pushToast({ tone: 'info', title: '未找到匹配歌词' });
        }
      }
    } catch (err) {
      if (onlineLyricsRequestSeq === seq) {
        set({ onlineLyricsLoading: false });
      }
      if (force) {
        get().pushToast({
          tone: 'error',
          title: '在线匹配歌词失败',
          description: parseIpcError(err).message,
        });
      }
    }
  },

  setCurrentTrackLyricOffset: async (offsetMs) => {
    if (!isTauriRuntime()) return;
    const track = !get().playback.isAudition ? get().playback.currentTrack : null;
    if (!track) return;

    const clamped = Math.max(-30_000, Math.min(30_000, Math.round(offsetMs)));
    const trackId = track.id;
    const prevOffset =
      get().currentMediaAssets?.trackId === trackId
        ? (get().currentMediaAssets?.lyricOffsetMs ?? 0)
        : 0;

    set((s) => {
      if (s.currentMediaAssets?.trackId === trackId) {
        return {
          currentMediaAssets: {
            ...s.currentMediaAssets,
            lyricOffsetMs: clamped,
          },
        };
      }
      if (s.currentMediaAssets === null) {
        return {
          currentMediaAssets: {
            trackId,
            syncedLyrics: [],
            plainLyrics: null,
            lyricSource: null,
            bookletImages: [],
            bookletPdfs: [],
            lyricOffsetMs: clamped,
          },
        };
      }
      return s;
    });

    try {
      const saved = await tauriApi.librarySetLyricOffset(trackId, clamped);
      set((s) => {
        if (s.currentMediaAssets?.trackId !== trackId) return s;
        return {
          currentMediaAssets: {
            ...s.currentMediaAssets,
            lyricOffsetMs: saved,
          },
        };
      });
    } catch (err) {
      set((s) => {
        if (s.currentMediaAssets?.trackId !== trackId) return s;
        return {
          currentMediaAssets: {
            ...s.currentMediaAssets,
            lyricOffsetMs: prevOffset,
          },
        };
      });
      get().pushToast({
        tone: 'error',
        title: '保存歌词偏移失败',
        description: parseIpcError(err).message,
      });
    }
  },

  importLocalLrcForCurrentTrack: async () => {
    if (!isTauriRuntime()) return;
    const track = !get().playback.isAudition ? get().playback.currentTrack : null;
    if (!track) return;

    const lrcPath = await pickLrcFile('导入本地歌词文件');
    if (!lrcPath) return;

    const trackId = track.id;
    const seq = ++onlineLyricsRequestSeq;
    set({ onlineLyricsLoading: true });
    try {
      const assets = await tauriApi.libraryImportLocalLrc(trackId, lrcPath);
      if (onlineLyricsRequestSeq !== seq || get().playback.currentTrack?.id !== trackId) {
        if (onlineLyricsRequestSeq === seq) {
          set({ onlineLyricsLoading: false });
        }
        return;
      }
      set((s) => {
        const prev = s.currentMediaAssets?.trackId === trackId ? s.currentMediaAssets : null;
        return {
          currentMediaAssets: {
            ...assets,
            trackId,
            bookletImages:
              assets.bookletImages && assets.bookletImages.length > 0
                ? assets.bookletImages
                : (prev?.bookletImages ?? []),
            bookletPdfs:
              assets.bookletPdfs && assets.bookletPdfs.length > 0
                ? assets.bookletPdfs
                : (prev?.bookletPdfs ?? []),
            lyricOffsetMs: assets.lyricOffsetMs ?? prev?.lyricOffsetMs ?? 0,
          },
          onlineLyricsLoading: false,
        };
      });
      get().pushToast({ tone: 'success', title: '已导入本地歌词' });
    } catch (err) {
      if (onlineLyricsRequestSeq === seq) {
        set({ onlineLyricsLoading: false });
      }
      get().pushToast({
        tone: 'error',
        title: '导入歌词失败',
        description: parseIpcError(err).message,
      });
    }
  },

  saveCachedLrcToMusicDir: async () => {
    if (!isTauriRuntime()) return;
    const track = !get().playback.isAudition ? get().playback.currentTrack : null;
    if (!track) return;
    if (!isReadableLocalPath(track.filePath)) {
      get().pushToast({ tone: 'info', title: '仅支持本地文件保存歌词' });
      return;
    }

    const trackId = track.id;
    try {
      const savedPath = await tauriApi.librarySaveCachedLrcToDir(trackId);
      set((s) => {
        if (s.currentMediaAssets?.trackId !== trackId) return s;
        return {
          currentMediaAssets: {
            ...s.currentMediaAssets,
            lyricSource: 'lrcFile',
          },
        };
      });
      get().pushToast({
        tone: 'success',
        title: '歌词已保存至音乐目录',
        description: savedPath,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '保存歌词失败',
        description: parseIpcError(err).message,
      });
    }
  },

  refreshFavoriteTracks: async () => {
    try {
      const favoriteTracks = await tauriApi.libraryListFavoriteTracks();
      set({ favoriteTracks });
    } catch {
      // ignore
    }
  },

  loadAlbumTracks: async (albumId) => {
    try {
      const tracks = await tauriApi.libraryGetAlbumTracks(albumId);
      set((s) => ({
        albumTracksById: { ...s.albumTracksById, [albumId]: tracks },
      }));
      return tracks;
    } catch (err) {
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: 'error',
        title: '读取专辑曲目失败',
        description: parsed.message,
      });
      return [];
    }
  },

  scanLibraryAll: async () => {
    set({ localScanning: true });
    try {
      const summary = await tauriApi.libraryScanAll();
      await Promise.all([get().refreshLibrary(), get().refreshFavoriteTracks()]);
      set({ localScanning: false });
      get().pushToast({
        tone: 'success',
        title: '本地曲库扫描完成',
        description: `共 ${summary.albumsCount} 张专辑 · ${summary.tracksCount} 首曲目`,
      });
    } catch (err) {
      const parsed = parseIpcError(err);
      set({ localScanning: false });
      get().pushToast({
        tone: 'error',
        title: '扫描本地曲库失败',
        description: parsed.message,
      });
    }
  },

  cancelLibraryScan: async () => {
    try {
      await tauriApi.libraryCancelScan();
      get().pushToast({
        tone: 'info',
        title: '正在停止曲库扫描',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '取消扫描失败',
        description: parseIpcError(err).message,
      });
    }
  },

  pruneMissingLibrary: async () => {
    if (get().pruningLibrary) return null;
    set({ pruningLibrary: true });
    try {
      const res = await tauriApi.libraryPruneMissing();
      const refreshOps: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
      ];
      if (get().allLocalTracks.length > 0) {
        refreshOps.push(get().refreshAllLocalTracks());
      }
      await Promise.allSettled(refreshOps);
      if (res.removedAlbums > 0 || res.removedTracks > 0) {
        get().pushToast({
          tone: 'success',
          title: '已清理失效曲库索引',
          description: `移除 ${res.removedAlbums} 张专辑 · ${res.removedTracks} 首曲目`,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '本地曲库索引均有效',
          description: '未发现失效文件记录',
        });
      }
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '清理失效记录失败',
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      set({ pruningLibrary: false });
    }
  },

  addLibraryFolder: async (folderPath) => {
    set({ localScanning: true });
    try {
      const summary = await tauriApi.libraryAddFolder(folderPath);
      await Promise.all([
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshSettings(),
      ]);
      set({ localScanning: false });
      get().pushToast({
        tone: 'success',
        title: '已添加本地音乐目录',
        description: `共 ${summary.albumsCount} 张专辑 · ${summary.tracksCount} 首曲目`,
      });
    } catch (err) {
      const parsed = parseIpcError(err);
      set({ localScanning: false });
      get().pushToast({
        tone: 'error',
        title: '添加目录失败',
        description: parsed.message,
      });
    }
  },

  refreshPlaylists: async () => {
    try {
      const playlists = await tauriApi.libraryListPlaylists();
      set({ playlists });
    } catch {
      // ignore
    }
  },

  loadSmartPlaylists: async () => {
    if (!isTauriRuntime()) return get().smartPlaylists;
    try {
      const list = await tauriApi.smartPlaylistsList();
      const next = Array.isArray(list) ? list : [];
      set({ smartPlaylists: next });
      return next;
    } catch {
      return get().smartPlaylists;
    }
  },

  upsertSmartPlaylist: async (req) => {
    if (!isTauriRuntime()) return null;
    try {
      const saved = await tauriApi.smartPlaylistUpsert(req);
      const refreshed = await tauriApi.smartPlaylistsList().catch(() => null);
      if (Array.isArray(refreshed)) {
        set({ smartPlaylists: refreshed });
      } else {
        set((s) => {
          const exists = s.smartPlaylists.some((sp) => sp.id === saved.id);
          return {
            smartPlaylists: exists
              ? s.smartPlaylists.map((sp) => (sp.id === saved.id ? saved : sp))
              : [...s.smartPlaylists, saved],
          };
        });
      }
      get().pushToast({
        tone: 'success',
        title: req.id ? '动态专题已更新' : '已创建动态专题',
        description: saved.name,
      });
      return saved;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: req.id ? '更新动态专题失败' : '创建动态专题失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  deleteSmartPlaylist: async (smartId) => {
    const trimmedId = (smartId || '').trim();
    if (!trimmedId || !isTauriRuntime()) return false;
    try {
      const deleted = await tauriApi.smartPlaylistDelete(trimmedId);
      if (deleted) {
        set((s) => ({
          smartPlaylists: s.smartPlaylists.filter((sp) => sp.id !== trimmedId),
        }));
        get().pushToast({
          tone: 'info',
          title: '已删除动态专题',
        });
      }
      return deleted;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除动态专题失败',
        description: parseIpcError(err).message,
      });
      return false;
    }
  },

  exportPlaylistM3u8: async (playlistId, playlistName) => {
    try {
      const destPath = await pickSaveM3u8Path(playlistName || 'playlist');
      if (!destPath) return;
      const count = await tauriApi.libraryExportPlaylistM3u8(playlistId, destPath);
      get().pushToast({
        tone: 'success',
        title: '歌单已导出',
        description: `共 ${count} 首曲目 · ${destPath}`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导出歌单失败',
        description: parseIpcError(err).message,
      });
    }
  },

  importPlaylistM3u8: async () => {
    try {
      const srcPath = await pickOpenM3u8File();
      if (!srcPath) return null;
      const res = await tauriApi.libraryImportPlaylistM3u8(srcPath);
      await get().refreshPlaylists();
      get().pushToast({
        tone: res.matchedTracks > 0 ? 'success' : 'warning',
        title: `已导入歌单「${res.playlistName}」`,
        description: `匹配 ${res.matchedTracks} / ${res.totalEntries} 首曲目`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导入歌单失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  toggleAlbumFavorite: async (albumId) => {
    try {
      const isFav = await tauriApi.libraryToggleAlbumFavorite(albumId);
      set((s) => ({
        localAlbums: s.localAlbums.map((a) =>
          a.id === albumId ? { ...a, isFavorite: isFav } : a,
        ),
      }));
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新收藏状态失败',
        description: parseIpcError(err).message,
      });
    }
  },

  toggleTrackFavorite: async (trackId, albumId) => {
    try {
      const isFav = await tauriApi.libraryToggleTrackFavorite(trackId);
      set((s) => {
        const nextMap = { ...s.albumTracksById };
        if (albumId && nextMap[albumId]) {
          nextMap[albumId] = nextMap[albumId].map((t) =>
            t.id === trackId ? { ...t, isFavorite: isFav } : t,
          );
        } else {
          for (const key of Object.keys(nextMap)) {
            nextMap[key] = nextMap[key].map((t) =>
              t.id === trackId ? { ...t, isFavorite: isFav } : t,
            );
          }
        }
        return { albumTracksById: nextMap };
      });
      void get().refreshFavoriteTracks();
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新曲目收藏失败',
        description: parseIpcError(err).message,
      });
    }
  },

  deleteLocalAlbum: async (albumId, deleteFiles) => {
    try {
      const res = await tauriApi.libraryDeleteAlbum(albumId, deleteFiles);
      set((s) => {
        const nextMap = { ...s.albumTracksById };
        delete nextMap[albumId];
        const nextPlayStats = { ...s.albumPlayStats };
        delete nextPlayStats[albumId];
        return {
          localAlbums: s.localAlbums.filter((a) => a.id !== albumId),
          allLocalTracks: s.allLocalTracks.filter((t) => t.albumId !== albumId),
          favoriteTracks: s.favoriteTracks.filter((t) => t.albumId !== albumId),
          albumTracksById: nextMap,
          albumPlayStats: nextPlayStats,
          playHistory: {
            albumStats: s.playHistory.albumStats.filter((a) => a.albumId !== albumId),
            trackStats: s.playHistory.trackStats.filter((t) => t.albumId !== albumId),
          },
        };
      });
      void Promise.allSettled([
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
        get().refreshPlayerState(),
      ]);
      if (deleteFiles) {
        const description = res.folderRemoved
          ? `已清理专辑目录与 ${res.filesDeleted} 个文件`
          : res.filesDeleted > 0
            ? `已清理 ${res.filesDeleted} 个音频文件`
            : undefined;
        get().pushToast({
          tone: 'success',
          title: '已删除专辑及本地文件',
          description,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '已从曲库移除，本地文件已保留',
        });
      }
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除专辑失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  deleteLocalTrack: async (trackId, albumId, deleteFiles) => {
    try {
      const res = await tauriApi.libraryDeleteTrack(trackId, deleteFiles);
      set((s) => {
        const nextMap = { ...s.albumTracksById };
        if (res.albumRemoved) {
          delete nextMap[albumId];
        } else if (nextMap[albumId]) {
          nextMap[albumId] = nextMap[albumId].filter((t) => t.id !== trackId);
        } else {
          for (const key of Object.keys(nextMap)) {
            nextMap[key] = nextMap[key].filter((t) => t.id !== trackId);
          }
        }
        let nextPlayStats = s.albumPlayStats;
        if (res.albumRemoved && albumId in s.albumPlayStats) {
          nextPlayStats = { ...s.albumPlayStats };
          delete nextPlayStats[albumId];
        }
        const nextAlbums = res.albumRemoved
          ? s.localAlbums.filter((a) => a.id !== albumId)
          : s.localAlbums.map((a) =>
              a.id === albumId
                ? { ...a, trackCount: Math.max(0, a.trackCount - 1) }
                : a,
            );
        return {
          localAlbums: nextAlbums,
          allLocalTracks: s.allLocalTracks.filter((t) => t.id !== trackId),
          favoriteTracks: s.favoriteTracks.filter((t) => t.id !== trackId),
          albumTracksById: nextMap,
          albumPlayStats: nextPlayStats,
          playHistory: {
            albumStats: res.albumRemoved
              ? s.playHistory.albumStats.filter((a) => a.albumId !== albumId)
              : s.playHistory.albumStats,
            trackStats: s.playHistory.trackStats.filter((t) => t.trackId !== trackId),
          },
        };
      });
      const refreshTasks: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
        get().refreshPlayerState(),
      ];
      if (!res.albumRemoved && albumId) {
        refreshTasks.push(get().loadAlbumTracks(albumId));
      }
      void Promise.allSettled(refreshTasks);
      if (res.sharedCuePreserved) {
        get().pushToast({
          tone: 'info',
          title: '已移除分轨，CUE 整轨文件已保留',
        });
      } else if (deleteFiles) {
        const description = res.folderRemoved
          ? '已一并清理空专辑目录'
          : res.filesDeleted > 0
            ? `已清理 ${res.filesDeleted} 个本地文件`
            : undefined;
        get().pushToast({
          tone: 'success',
          title: '已删除曲目及本地文件',
          description,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '已从曲库移除，本地文件已保留',
        });
      }
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除单曲失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchDeleteLocalAlbums: async (albumIds, deleteFiles) => {
    const uniqueIds = Array.from(
      new Set(albumIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return null;
    try {
      const res = await tauriApi.libraryBatchDeleteAlbums(uniqueIds, deleteFiles);
      const deletedAlbumSet = new Set<string>([
        ...uniqueIds,
        ...(res.deletedAlbumIds ?? []),
      ]);
      const deletedTrackSet = new Set<string>(res.deletedTrackIds ?? []);
      set((s) => {
        const nextMap: Record<string, LocalTrack[]> = {};
        for (const [aid, list] of Object.entries(s.albumTracksById)) {
          if (deletedAlbumSet.has(aid)) continue;
          nextMap[aid] =
            deletedTrackSet.size > 0
              ? list.filter((t) => !deletedTrackSet.has(t.id))
              : list;
        }
        const nextPlayStats = { ...s.albumPlayStats };
        for (const aid of deletedAlbumSet) {
          delete nextPlayStats[aid];
        }
        return {
          localAlbums: s.localAlbums.filter((a) => !deletedAlbumSet.has(a.id)),
          allLocalTracks: s.allLocalTracks.filter(
            (t) => !deletedAlbumSet.has(t.albumId) && !deletedTrackSet.has(t.id),
          ),
          favoriteTracks: s.favoriteTracks.filter(
            (t) => !deletedAlbumSet.has(t.albumId) && !deletedTrackSet.has(t.id),
          ),
          albumTracksById: nextMap,
          albumPlayStats: nextPlayStats,
          playHistory: {
            albumStats: s.playHistory.albumStats.filter((a) => !deletedAlbumSet.has(a.albumId)),
            trackStats: s.playHistory.trackStats.filter(
              (t) => !deletedAlbumSet.has(t.albumId) && !deletedTrackSet.has(t.trackId),
            ),
          },
        };
      });
      void Promise.allSettled([
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
        get().refreshPlayerState(),
      ]);
      if (deleteFiles) {
        const parts: string[] = [];
        if (res.filesDeleted > 0) parts.push(`清理 ${res.filesDeleted} 个文件`);
        if (res.freedBytes > 0) parts.push(`释放 ${formatBytes(res.freedBytes)}`);
        if (res.sharedCuePreserved > 0) {
          parts.push(`保留 ${res.sharedCuePreserved} 项共享镜像`);
        }
        get().pushToast({
          tone: 'success',
          title: `已删除 ${res.deletedAlbums} 张专辑`,
          description: parts.join(' · ') || `共移除 ${res.deletedTracks} 首曲目`,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: `已移除 ${res.deletedAlbums} 张专辑，本地文件已保留`,
        });
      }
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量删除专辑失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchDeleteLocalTracks: async (trackIds, deleteFiles) => {
    const uniqueIds = Array.from(
      new Set(trackIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return null;
    try {
      const res = await tauriApi.libraryBatchDeleteTracks(uniqueIds, deleteFiles);
      const deletedTrackSet = new Set<string>([
        ...uniqueIds,
        ...(res.deletedTrackIds ?? []),
      ]);
      const deletedAlbumSet = new Set<string>(res.deletedAlbumIds ?? []);
      set((s) => {
        const nextMap: Record<string, LocalTrack[]> = {};
        for (const [aid, list] of Object.entries(s.albumTracksById)) {
          if (deletedAlbumSet.has(aid)) continue;
          nextMap[aid] = list.filter((t) => !deletedTrackSet.has(t.id));
        }
        const nextPlayStats = { ...s.albumPlayStats };
        for (const aid of deletedAlbumSet) {
          delete nextPlayStats[aid];
        }
        return {
          localAlbums: s.localAlbums.filter((a) => !deletedAlbumSet.has(a.id)),
          allLocalTracks: s.allLocalTracks.filter(
            (t) => !deletedTrackSet.has(t.id) && !deletedAlbumSet.has(t.albumId),
          ),
          favoriteTracks: s.favoriteTracks.filter(
            (t) => !deletedTrackSet.has(t.id) && !deletedAlbumSet.has(t.albumId),
          ),
          albumTracksById: nextMap,
          albumPlayStats: nextPlayStats,
          playHistory: {
            albumStats: s.playHistory.albumStats.filter((a) => !deletedAlbumSet.has(a.albumId)),
            trackStats: s.playHistory.trackStats.filter(
              (t) => !deletedTrackSet.has(t.trackId) && !deletedAlbumSet.has(t.albumId),
            ),
          },
        };
      });
      void Promise.allSettled([
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
        get().refreshPlayerState(),
      ]);
      if (deleteFiles) {
        const parts: string[] = [];
        if (res.filesDeleted > 0) parts.push(`清理 ${res.filesDeleted} 个文件`);
        if (res.freedBytes > 0) parts.push(`释放 ${formatBytes(res.freedBytes)}`);
        if (res.deletedAlbums > 0) parts.push(`移除 ${res.deletedAlbums} 张空专辑`);
        if (res.sharedCuePreserved > 0) {
          parts.push(`保留 ${res.sharedCuePreserved} 项整轨文件`);
        }
        get().pushToast({
          tone: 'success',
          title: `已删除 ${res.deletedTracks} 首曲目`,
          description: parts.join(' · ') || undefined,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: `已移除 ${res.deletedTracks} 首曲目，本地文件已保留`,
        });
      }
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量删除单曲失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchSetAlbumsFavorite: async (albumIds, favorite) => {
    const uniqueIds = Array.from(
      new Set(albumIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return 0;
    try {
      const updated = await tauriApi.libraryBatchSetAlbumsFavorite(uniqueIds, favorite);
      const idSet = new Set(uniqueIds);
      set((s) => ({
        localAlbums: s.localAlbums.map((a) =>
          idSet.has(a.id) ? { ...a, isFavorite: favorite } : a,
        ),
      }));
      get().pushToast({
        tone: 'success',
        title: favorite
          ? `已收藏 ${updated} 张专辑`
          : `已取消收藏 ${updated} 张专辑`,
      });
      return updated;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量更新专辑收藏失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  batchSetTracksFavorite: async (trackIds, favorite) => {
    const uniqueIds = Array.from(
      new Set(trackIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return 0;
    try {
      const updated = await tauriApi.libraryBatchSetTracksFavorite(uniqueIds, favorite);
      const idSet = new Set(uniqueIds);
      set((s) => {
        const nextMap: Record<string, LocalTrack[]> = {};
        for (const [aid, list] of Object.entries(s.albumTracksById)) {
          nextMap[aid] = list.map((t) =>
            idSet.has(t.id) ? { ...t, isFavorite: favorite } : t,
          );
        }
        return {
          allLocalTracks: s.allLocalTracks.map((t) =>
            idSet.has(t.id) ? { ...t, isFavorite: favorite } : t,
          ),
          albumTracksById: nextMap,
        };
      });
      await get().refreshFavoriteTracks();
      get().pushToast({
        tone: 'success',
        title: favorite
          ? `已收藏 ${updated} 首曲目`
          : `已取消收藏 ${updated} 首曲目`,
      });
      return updated;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量更新曲目收藏失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  batchAddTracksToPlaylist: async (playlistId, trackIds) => {
    const cleanedIds = Array.from(
      new Set(
        trackIds
          .map((id) => (id || '').trim())
          .filter(
            (id) =>
              id.length > 0 &&
              !id.toLowerCase().startsWith('dap::') &&
              !id.toLowerCase().startsWith('optical::'),
          ),
      ),
    );
    if (!playlistId || cleanedIds.length === 0) return 0;
    try {
      const added = await tauriApi.libraryBatchAddToPlaylist(playlistId, cleanedIds);
      await get().refreshPlaylists();
      const targetName = get().playlists.find((p) => p.id === playlistId)?.name;
      if (added > 0) {
        const skippedDup = Math.max(0, cleanedIds.length - added);
        get().pushToast({
          tone: 'success',
          title: targetName ? `已加入歌单「${targetName}」` : '已加入歌单',
          description:
            skippedDup > 0
              ? `新增 ${added} 首，略过 ${skippedDup} 首已有曲目`
              : `共 ${added} 首曲目`,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '所选曲目已在歌单中',
          description: targetName || undefined,
        });
      }
      return added;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量加入歌单失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  batchRemoveTracksFromPlaylist: async (playlistId, trackIds) => {
    const uniqueIds = Array.from(
      new Set(trackIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (!playlistId || uniqueIds.length === 0) return 0;
    try {
      const removed = await tauriApi.libraryBatchRemoveFromPlaylist(playlistId, uniqueIds);
      await get().refreshPlaylists();
      get().pushToast({
        tone: 'info',
        title: `已从歌单移除 ${removed} 首曲目`,
      });
      return removed;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '从歌单批量移除失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  renamePlaylist: async (playlistId, newName) => {
    const trimmed = (newName || '').trim();
    if (!playlistId || !trimmed) return null;
    try {
      const updated = await tauriApi.libraryRenamePlaylist(playlistId, trimmed);
      set((s) => ({
        playlists: s.playlists.map((p) => (p.id === updated.id ? updated : p)),
      }));
      void get().refreshPlaylists();
      get().pushToast({
        tone: 'success',
        title: `歌单已重命名为「${updated.name}」`,
      });
      return updated;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '重命名歌单失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  reorderPlaylistTracks: async (playlistId, orderedTrackIds) => {
    try {
      return await tauriApi.libraryReorderPlaylistTracks(playlistId, orderedTrackIds);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '调整歌单曲目顺序失败',
        description: parseIpcError(err).message,
      });
      throw err;
    }
  },

  deduplicatePlaylist: async (playlistId) => {
    if (!playlistId) return 0;
    try {
      const removed = await tauriApi.libraryDeduplicatePlaylist(playlistId);
      await get().refreshPlaylists();
      get().pushToast({
        tone: removed > 0 ? 'success' : 'info',
        title:
          removed > 0
            ? `已移除 ${removed} 首重复或失效曲目`
            : '歌单无重复曲目',
      });
      return removed;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '歌单去重失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  batchDeletePlaylists: async (playlistIds) => {
    const uniqueIds = Array.from(
      new Set(playlistIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return 0;
    try {
      const deleted = await tauriApi.libraryBatchDeletePlaylists(uniqueIds);
      await get().refreshPlaylists();
      get().pushToast({
        tone: 'info',
        title: `已删除 ${deleted} 个歌单`,
      });
      return deleted;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除歌单失败',
        description: parseIpcError(err).message,
      });
      return 0;
    }
  },

  batchExportPlaylistsM3u8: async (playlistIds, destDir) => {
    const uniqueIds = Array.from(
      new Set(playlistIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0 || !destDir) return null;
    try {
      const res = await tauriApi.libraryBatchExportPlaylistsM3u8(uniqueIds, destDir);
      get().pushToast({
        tone: 'success',
        title: `已导出 ${res.playlistsExported} 个歌单`,
        description: `共 ${res.affectedCount} 首曲目 · ${destDir}`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量导出歌单失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  handleLibraryCoverUpdated: (res) => {
    const nextCoverThumb = res.coverThumbPath ?? res.coverPath;
    set((s) => {
      const nextLocalAlbums = s.localAlbums.map((album) =>
        album.id === res.albumId
          ? {
              ...album,
              coverPath: res.coverPath,
              coverThumbPath: nextCoverThumb,
              coverUpdatedAt: res.coverUpdatedAt,
            }
          : album,
      );

      let nextAlbumTracksById = s.albumTracksById;
      if (s.albumTracksById[res.albumId]) {
        nextAlbumTracksById = {
          ...s.albumTracksById,
          [res.albumId]: s.albumTracksById[res.albumId].map((track) => ({
            ...track,
            coverPath: res.coverPath,
            coverThumbPath: nextCoverThumb,
          })),
        };
      }

      const nextFavoriteTracks = s.favoriteTracks.map((track) =>
        track.albumId === res.albumId
          ? { ...track, coverPath: res.coverPath, coverThumbPath: nextCoverThumb }
          : track,
      );

      const hasMatchingDapAlbum = s.dapSnapshot.albums.some((a) => a.id === res.albumId);
      const nextDapSnapshot = hasMatchingDapAlbum
        ? {
            ...s.dapSnapshot,
            albums: s.dapSnapshot.albums.map((album) =>
              album.id === res.albumId
                ? {
                    ...album,
                    coverPath: res.coverPath,
                    coverThumbPath: nextCoverThumb,
                    coverUpdatedAt: res.coverUpdatedAt,
                  }
                : album,
            ),
          }
        : s.dapSnapshot;

      const currentTrackMatches = matchesAlbumId(s.playback.currentTrack?.albumId, res.albumId);
      const queueMatches = s.playback.queue.some((t) => matchesAlbumId(t.albumId, res.albumId));
      const nextPlayback =
        currentTrackMatches || queueMatches
          ? {
              ...s.playback,
              currentTrack:
                currentTrackMatches && s.playback.currentTrack
                  ? {
                      ...s.playback.currentTrack,
                      coverPath: res.coverPath,
                      coverThumbPath: nextCoverThumb,
                    }
                  : s.playback.currentTrack,
              queue: queueMatches
                ? s.playback.queue.map((t) =>
                    matchesAlbumId(t.albumId, res.albumId)
                      ? { ...t, coverPath: res.coverPath, coverThumbPath: nextCoverThumb }
                      : t,
                  )
                : s.playback.queue,
            }
          : s.playback;

      return {
        localAlbums: nextLocalAlbums,
        albumTracksById: nextAlbumTracksById,
        favoriteTracks: nextFavoriteTracks,
        dapSnapshot: nextDapSnapshot,
        playback: nextPlayback,
      };
    });
  },

  handleLibraryCoverProgress: (ev) => {
    if (coverProgressClearTimer !== null) {
      window.clearTimeout(coverProgressClearTimer);
      coverProgressClearTimer = null;
    }

    if (ev.running) {
      set({ coverAutoProgress: ev });
      return;
    }

    if (ev.updated > 0) {
      void get().refreshLibrary();
      if (!manualCoverAutoFetchActive) {
        get().pushToast({
          tone: 'success',
          title: `已自动补全 ${ev.updated} 张专辑封面`,
        });
      }
    }

    if (ev.total === 0) {
      set({ coverAutoProgress: null });
      return;
    }

    set({ coverAutoProgress: ev });
    coverProgressClearTimer = window.setTimeout(() => {
      if (!get().coverAutoProgress?.running) {
        set({ coverAutoProgress: null });
      }
      coverProgressClearTimer = null;
    }, 2200);
  },

  handleLibraryCoverRematchProgress: (ev) => {
    if (coverRematchProgressClearTimer !== null) {
      window.clearTimeout(coverRematchProgressClearTimer);
      coverRematchProgressClearTimer = null;
    }

    if (ev.running) {
      set({ coverRematchProgress: ev });
      return;
    }

    if (ev.updated > 0) {
      void get().refreshLibrary();
    }

    if (ev.total === 0) {
      set({ coverRematchProgress: null });
      return;
    }

    set({ coverRematchProgress: ev });
    coverRematchProgressClearTimer = window.setTimeout(() => {
      if (!get().coverRematchProgress?.running) {
        set({ coverRematchProgress: null });
      }
      coverRematchProgressClearTimer = null;
    }, 2200);
  },

  handleLibraryScanProgress: (ev) => {
    if (libraryScanProgressClearTimer !== null) {
      window.clearTimeout(libraryScanProgressClearTimer);
      libraryScanProgressClearTimer = null;
    }

    if (ev.running) {
      const now = Date.now();
      if (ev.albumsIndexed > 0 && now - lastLibraryLiveRefreshAt >= 2500) {
        lastLibraryLiveRefreshAt = now;
        void get().refreshLibrary();
      }
      const prev = get().libraryScanProgress;
      if (
        prev &&
        prev.running &&
        get().localScanning &&
        prev.stage === ev.stage &&
        prev.dirsDone === ev.dirsDone &&
        prev.dirsTotal === ev.dirsTotal &&
        prev.filesDone === ev.filesDone &&
        prev.filesTotal === ev.filesTotal &&
        prev.albumsIndexed === ev.albumsIndexed &&
        prev.tracksIndexed === ev.tracksIndexed &&
        prev.etaSeconds === ev.etaSeconds &&
        prev.currentDir === ev.currentDir &&
        Math.round((prev.progress || 0) * 10) === Math.round((ev.progress || 0) * 10)
      ) {
        return;
      }
      set({ libraryScanProgress: ev, localScanning: true });
      return;
    }

    set({ libraryScanProgress: ev });
    libraryScanProgressClearTimer = window.setTimeout(() => {
      if (!get().libraryScanProgress?.running) {
        set({ libraryScanProgress: null });
      }
      libraryScanProgressClearTimer = null;
    }, 1800);
  },

  handleBatchPurityProgress: (ev) => {
    if (!ev.running) {
      if (get().batchPurityProgress !== null) {
        set({ batchPurityProgress: null });
      }
      return;
    }
    const prev = get().batchPurityProgress;
    if (
      prev &&
      prev.running &&
      prev.done === ev.done &&
      prev.total === ev.total &&
      prev.anomaliesFound === ev.anomaliesFound &&
      prev.currentTitle === ev.currentTitle &&
      prev.cancelled === ev.cancelled &&
      Math.round((prev.progress || 0) * 10) === Math.round((ev.progress || 0) * 10)
    ) {
      return;
    }
    set({ batchPurityProgress: ev });
  },

  handleUpdaterProgress: (ev) => {
    if (updaterProgressClearTimer !== null) {
      window.clearTimeout(updaterProgressClearTimer);
      updaterProgressClearTimer = null;
    }

    set({ updateProgress: ev });
    if (ev.stage === 'upToDate' || ev.stage === 'failed') {
      updaterProgressClearTimer = window.setTimeout(() => {
        const cur = get().updateProgress;
        if (cur && (cur.stage === 'upToDate' || cur.stage === 'failed')) {
          set({ updateProgress: null });
        }
        updaterProgressClearTimer = null;
      }, 2800);
    }
  },

  checkUpdateSilent: async () => {
    if (!isTauriRuntime()) return;
    try {
      const info = await tauriApi.updaterCheck();
      set({ updateInfo: info });
    } catch {
      // Silent startup check failure should never disturb playback
    }
  },

  runOneClickUpdate: async () => {
    if (get().updateBusy) return;
    if (!isTauriRuntime()) {
      get().pushToast({
        tone: 'info',
        title: '请在桌面客户端中检查更新',
      });
      return;
    }
    set({ updateBusy: true });
    try {
      const res = await tauriApi.updaterCheckAndInstall();
      set({ updateInfo: res });
      if (!res.hasUpdate) {
        set({ updateBusy: false });
        get().pushToast({
          tone: 'success',
          title: `已是最新版本 (v${res.currentVersion})`,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: `已更新至 v${res.latestVersion}，正在重启`,
        });
      }
    } catch (err) {
      set({ updateBusy: false });
      get().pushToast({
        tone: 'error',
        title: '检查更新失败',
        description: parseIpcError(err).message,
      });
    }
  },

  autoFetchMissingCovers: async (forceRetry = false) => {
    manualCoverAutoFetchActive = true;
    try {
      const summary = await tauriApi.libraryAutoFetchMissingCovers(forceRetry);
      await get().refreshLibrary();
      if (summary.updatedCount > 0) {
        get().pushToast({
          tone: 'success',
          title: `已补全 ${summary.updatedCount} 张专辑封面`,
          description:
            summary.failedCount > 0
              ? `${summary.failedCount} 张未匹配`
              : undefined,
        });
      } else if (summary.checkedCount === 0) {
        get().pushToast({
          tone: 'info',
          title: '专辑封面均已完整',
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '未匹配到新封面',
          description: '可在专辑详情中手动更换',
        });
      }
      return summary;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '自动补全封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      manualCoverAutoFetchActive = false;
    }
  },

  rematchSingleLocalAlbumCover: async (albumId, embedToTracks = false) => {
    const trimmedId = (albumId || '').trim();
    if (!trimmedId) return null;
    if (get().rematchingAlbumIds[trimmedId]) return null;

    const targetAlbum = get().localAlbums.find((a) => a.id === trimmedId);
    set((s) => ({
      rematchingAlbumIds: { ...s.rematchingAlbumIds, [trimmedId]: true },
    }));
    try {
      const res = await tauriApi.libraryRematchAlbumCover(trimmedId, embedToTracks);
      get().handleLibraryCoverUpdated(res);
      void get().refreshLibrary();
      if (res.coverPath || res.writtenToFolder) {
        get().pushToast({
          tone: 'success',
          title: targetAlbum ? `已更新《${targetAlbum.title}》封面` : '专辑封面已更新',
          description:
            res.embeddedTracksUpdated > 0
              ? `已同步写入 ${res.embeddedTracksUpdated} 首曲目内嵌封面`
              : undefined,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '未找到更匹配的封面',
          description: '可在「更换封面」中手动选择',
        });
      }
      return res;
    } catch (err) {
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: parsed.code === 'NotFound' ? 'info' : 'error',
        title:
          parsed.code === 'NotFound'
            ? '未找到更匹配的封面'
            : '匹配封面失败',
        description: parsed.message,
      });
      return null;
    } finally {
      set((s) => {
        const next = { ...s.rematchingAlbumIds };
        delete next[trimmedId];
        return { rematchingAlbumIds: next };
      });
    }
  },

  setLocalAlbumCoverUrl: async (albumId, imageUrl, embedToTracks) => {
    try {
      const res = await tauriApi.librarySetAlbumCoverUrl(albumId, imageUrl, embedToTracks);
      get().handleLibraryCoverUpdated(res);
      get().pushToast({
        tone: 'success',
        title: '专辑封面已更新',
        description:
          res.embeddedTracksUpdated > 0
            ? `已同步写入 ${res.embeddedTracksUpdated} 首曲目内嵌标签`
            : undefined,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '应用在线封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setLocalAlbumCoverFile: async (albumId, sourceFilePath, embedToTracks) => {
    try {
      const res = await tauriApi.librarySetAlbumCoverFile(
        albumId,
        sourceFilePath,
        embedToTracks,
      );
      get().handleLibraryCoverUpdated(res);
      get().pushToast({
        tone: 'success',
        title: '已从本地图片更新封面',
        description:
          res.embeddedTracksUpdated > 0
            ? `已同步写入 ${res.embeddedTracksUpdated} 首曲目内嵌标签`
            : undefined,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '设置本地封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  extractLocalAlbumCover: async (albumId) => {
    try {
      const res = await tauriApi.libraryExtractEmbeddedCover(albumId);
      get().handleLibraryCoverUpdated(res);
      get().pushToast({
        tone: 'success',
        title: '已提取音频内嵌封面',
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '提取内嵌封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  updateLocalAlbumMeta: async (req) => {
    try {
      const updated = await tauriApi.libraryUpdateAlbumMeta(req);
      const refreshOps: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
      ];
      if (get().albumTracksById[req.albumId]) {
        refreshOps.push(get().loadAlbumTracks(req.albumId));
      }
      await Promise.allSettled(refreshOps);
      get().pushToast({
        tone: 'success',
        title: '专辑信息已更新',
        description: `${updated.artist || '未知艺人'} - ${updated.title}`,
      });
      return updated;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新专辑信息失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  updateLocalAlbumOfficialDr: (albumId, officialDr) => {
    const trimmedId = (albumId || '').trim();
    if (!trimmedId || !Number.isFinite(officialDr)) return;
    const clampedDr = Math.max(0, Math.min(24, Math.round(officialDr)));
    set((s) => {
      let changed = false;
      const nextAlbums = s.localAlbums.map((album) => {
        if (album.id !== trimmedId) return album;
        if ((album.officialDr ?? 0) === clampedDr) return album;
        changed = true;
        return { ...album, officialDr: clampedDr };
      });
      return changed ? { localAlbums: nextAlbums } : s;
    });
  },

  // --- Portable DAP / Player Actions ---
  refreshDapSnapshot: async () => {
    set({ dapLoading: true });
    try {
      const snapshot = await tauriApi.dapGetSnapshot();
      set({
        dapSnapshot: snapshot,
        dapScanning: snapshot.scanning,
        dapLoading: false,
      });
      const diag = snapshot.usbDiagnostic ?? null;
      if (diag && diag.kind !== lastDapDiagKind) {
        lastDapDiagKind = diag.kind;
        get().pushToast({
          tone: 'warning',
          title: diag.title,
          description: diag.detail,
        });
      } else if (!diag) {
        lastDapDiagKind = null;
      }
      return snapshot;
    } catch {
      set({ dapLoading: false });
      return get().dapSnapshot;
    }
  },

  discoverLanDaps: async () => {
    if (!isTauriRuntime()) {
      set({ lanDiscoveredDaps: [], lanDiscovering: false });
      return [];
    }
    set({ lanDiscovering: true });
    try {
      const devices = await tauriApi.dapDiscoverLanDevices();
      set({ lanDiscoveredDaps: devices, lanDiscovering: false });
      return devices;
    } catch (err) {
      set({ lanDiscovering: false });
      get().pushToast({
        tone: 'error',
        title: '发现无线播放器失败',
        description: parseIpcError(err).message,
      });
      return get().lanDiscoveredDaps;
    }
  },

  pairLanDap: async (req) => {
    set({ dapLoading: true, dapScanning: true });
    try {
      const snapshot = await tauriApi.dapPairLanDevice(req);
      set((s) => ({
        dapSnapshot: snapshot,
        dapScanning: snapshot.scanning,
        dapLoading: false,
        lanDiscoveredDaps: s.lanDiscoveredDaps.map((d) =>
          d.ip === req.ip && (!req.port || d.httpPort === req.port)
            ? { ...d, paired: true }
            : d,
        ),
      }));
      get().pushToast({
        tone: 'success',
        title: '已连接无线播放器',
        description: snapshot.device?.name || req.ip,
      });
      return snapshot;
    } catch (err) {
      set({ dapLoading: false, dapScanning: false });
      const parsed = parseIpcError(err);
      if (parsed.isLanPinRequired) {
        get().pushToast({
          tone: 'warning',
          title: '配对码验证失败',
          description: '请输入设备端 4 位配对码',
        });
      } else {
        get().pushToast({
          tone: 'error',
          title: '无线连接失败',
          description: parsed.message,
        });
      }
      throw err;
    }
  },

  disconnectLanDap: async (deviceId) => {
    set({ dapLoading: true });
    try {
      const snapshot = await tauriApi.dapDisconnectLanDevice(deviceId);
      set((s) => ({
        dapSnapshot: snapshot,
        dapScanning: snapshot.scanning,
        dapLoading: false,
        lanDiscoveredDaps: s.lanDiscoveredDaps.map((d) =>
          d.deviceId === deviceId ? { ...d, paired: false } : d,
        ),
      }));
      get().pushToast({
        tone: 'info',
        title: '已断开无线播放器',
      });
      return snapshot;
    } catch (err) {
      set({ dapLoading: false });
      get().pushToast({
        tone: 'error',
        title: '断开无线连接失败',
        description: parseIpcError(err).message,
      });
      throw err;
    }
  },

  refreshPcLanStatus: async () => {
    if (!isTauriRuntime()) return null;
    try {
      const status = await tauriApi.pcLanGetStatus();
      set((s) => ({
        pcLanStatus: status,
        settings:
          s.settings.pcLanShareEnabled === status.enabled
            ? s.settings
            : { ...s.settings, pcLanShareEnabled: status.enabled },
      }));
      return status;
    } catch {
      return get().pcLanStatus;
    }
  },

  setPcLanShareEnabled: async (enabled) => {
    if (!isTauriRuntime() || get().pcLanBusy) return;
    set({ pcLanBusy: true });
    try {
      const status = await tauriApi.pcLanSetEnabled(enabled);
      set((s) => ({
        pcLanStatus: status,
        pcLanBusy: false,
        settings: { ...s.settings, pcLanShareEnabled: status.enabled },
      }));
      if (status.error) {
        get().pushToast({
          tone: 'warning',
          title: enabled ? '局域网共享启动异常' : '局域网共享已关闭',
          description: status.error,
        });
      } else {
        get().pushToast({
          tone: status.running ? 'success' : 'info',
          title: status.running ? '已开启家庭局域网共享' : '已关闭家庭局域网共享',
          description:
            status.running && status.localIp
              ? `${status.localIp}:${status.httpPort} · 配对码 ${status.pin}`
              : undefined,
        });
      }
    } catch (err) {
      set({ pcLanBusy: false });
      get().pushToast({
        tone: 'error',
        title: enabled ? '开启家庭局域网共享失败' : '关闭家庭局域网共享失败',
        description: parseIpcError(err).message,
      });
    }
  },

  regeneratePcLanPin: async () => {
    if (!isTauriRuntime() || get().pcLanBusy) return;
    set({ pcLanBusy: true });
    try {
      const status = await tauriApi.pcLanRegeneratePin();
      set({ pcLanStatus: status, pcLanBusy: false });
      get().pushToast({
        tone: 'success',
        title: '已更新局域网配对码',
        description: status.pin ? `新配对码：${status.pin}` : undefined,
      });
    } catch (err) {
      set({ pcLanBusy: false });
      get().pushToast({
        tone: 'error',
        title: '更新局域网配对码失败',
        description: parseIpcError(err).message,
      });
    }
  },

  pushHandoffToPlayer: async (deviceId) => {
    if (!isTauriRuntime() || get().handoffBusy) return null;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    set({ handoffBusy: true });
    try {
      const result = await tauriApi.handoffPushToPlayer(targetDeviceId);
      await Promise.allSettled([
        get().refreshPlayerState(),
        get().refreshPcLanStatus(),
      ]);
      set({ handoffBusy: false });
      const deviceName =
        result.deviceName?.trim() || get().dapSnapshot.device?.name || '播放器';
      const trackInfo = result.trackTitle?.trim() || '';
      get().pushToast({
        tone: 'success',
        title: `已接力至 ${deviceName} 续播`,
        description: trackInfo
          ? result.queueCount > 1
            ? `${trackInfo} · 共 ${result.queueCount} 首`
            : trackInfo
          : undefined,
      });
      return result;
    } catch (err) {
      set({ handoffBusy: false });
      get().pushToast({
        tone: 'error',
        title: '推送至播放器续播失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  pullHandoffFromPlayer: async (deviceId) => {
    if (!isTauriRuntime() || get().handoffBusy) return null;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    set({ handoffBusy: true });
    try {
      const result = await tauriApi.handoffPullFromPlayer(targetDeviceId);
      await get().refreshPlayerState();
      set({ handoffBusy: false });
      const deviceName =
        result.deviceName?.trim() || get().dapSnapshot.device?.name || '播放器';
      const sourceLabel = result.matchedLocal ? '(本地母带)' : '(无线直拉)';
      const trackInfo = result.trackTitle?.trim() || '';
      get().pushToast({
        tone: 'success',
        title: `已从 ${deviceName} 接力续播 ${sourceLabel}`,
        description: trackInfo
          ? result.queueCount > 1
            ? `${trackInfo} · 共 ${result.queueCount} 首`
            : trackInfo
          : undefined,
      });
      return result;
    } catch (err) {
      set({ handoffBusy: false });
      get().pushToast({
        tone: 'error',
        title: '拉取播放器当前播放失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  syncDapFavorites: async (deviceId) => {
    if (!isTauriRuntime() || get().dapFavSyncing) return null;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    set({ dapFavSyncing: true });
    try {
      const result = await tauriApi.dapSyncFavoritesWithPlayer(targetDeviceId);
      if (result.pulledCount > 0) {
        await Promise.allSettled([
          get().refreshFavoriteTracks(),
          get().refreshLibrary(),
        ]);
        if (get().allLocalTracks.length > 0) {
          void get().refreshAllLocalTracks();
        }
      }
      set({ dapFavSyncing: false });
      get().pushToast({
        tone: 'success',
        title: `已同步收藏：推送 ${result.pushedCount} · 合并 ${result.pulledCount}`,
        description: result.note?.trim() || undefined,
      });
      return result;
    } catch (err) {
      set({ dapFavSyncing: false });
      get().pushToast({
        tone: 'error',
        title: '同步收藏失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  syncDapJournal: async (deviceId) => {
    if (!isTauriRuntime() || get().journalSyncing) return null;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    set({ journalSyncing: true });
    try {
      const result = await tauriApi.dapSyncJournalWithPlayer(targetDeviceId);
      const reloadOps: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshPlayHistory(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
      ];
      if (get().allLocalTracks.length > 0) {
        reloadOps.push(get().refreshAllLocalTracks());
      }
      await Promise.allSettled(reloadOps);
      set({ journalSyncing: false });

      const s = result.summary;
      const addedFavs = (s.addedFavoriteAlbums || 0) + (s.addedFavoriteTracks || 0);
      const mergedPlaylists = s.mergedPlaylists || 0;
      const mergedPlaylistTracks = s.mergedPlaylistTracks || 0;
      const updatedPlays =
        (s.updatedAlbumPlayStats || 0) + (s.updatedTrackPlayStats || 0);
      const updatedOffsets = s.updatedLyricOffsets || 0;
      const playlistSegment =
        mergedPlaylists > 0
          ? `歌单 +${mergedPlaylists}`
          : mergedPlaylistTracks > 0
            ? `歌单曲目 +${mergedPlaylistTracks}`
            : '歌单 +0';
      const titleParts = [
        `收藏 +${addedFavs}`,
        playlistSegment,
        `播放记录 +${updatedPlays}`,
      ];
      if (updatedOffsets > 0) {
        titleParts.push(`歌词偏移 +${updatedOffsets}`);
      }

      get().pushToast({
        tone: 'success',
        title: `日志已同步：${titleParts.join(' · ')}`,
        description: result.note?.trim() || undefined,
      });
      return result;
    } catch (err) {
      set({ journalSyncing: false });
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: parsed.isLanPinRequired ? 'warning' : 'error',
        title: parsed.isLanPinRequired ? '配对码验证失败' : '同步典藏日志失败',
        description: parsed.message,
      });
      return null;
    }
  },

  sendDapRemoteTransport: async (command, deviceId) => {
    if (!isTauriRuntime()) return null;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    try {
      return await tauriApi.dapRemoteSendTransport(command, targetDeviceId);
    } catch (err) {
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: parsed.isLanPinRequired ? 'warning' : 'error',
        title: parsed.isLanPinRequired ? '配对码验证失败' : '无线遥控指令失败',
        description: parsed.message,
      });
      return null;
    }
  },

  loadDapLanAlbumTracks: async (deviceId, albumId) => {
    if (!isTauriRuntime() || !deviceId || !albumId) return [];
    try {
      const fetched = await tauriApi.dapLoadLanAlbumTracks(deviceId, albumId);
      const tracks = Array.isArray(fetched) ? fetched : [];
      set((s) => {
        if (
          s.dapSnapshot.device &&
          s.dapSnapshot.device.deviceId !== deviceId &&
          !s.dapSnapshot.albums.some((a) => a.id === albumId)
        ) {
          return s;
        }
        const stripped = albumId.replace(/^dap::/, '');
        const matchedAlbum = s.dapSnapshot.albums.find(
          (a) => a.id === albumId || a.id === stripped || `dap::${a.id}` === albumId,
        );
        const canonicalAlbumId = matchedAlbum ? matchedAlbum.id : albumId;
        const normalizedTracks: DapTrack[] = tracks.map((t) => ({
          ...t,
          deviceId: t.deviceId || deviceId,
          albumId: canonicalAlbumId,
        }));
        const incomingIds = new Set(normalizedTracks.map((t) => t.id));
        const retainedTracks = s.dapSnapshot.tracks.filter(
          (t) => t.albumId !== canonicalAlbumId && !incomingIds.has(t.id),
        );
        const nextTracks = [...retainedTracks, ...normalizedTracks];
        const totalAlbumBytes = normalizedTracks.reduce(
          (sum, t) => sum + (t.sizeBytes || 0),
          0,
        );
        const totalAlbumDuration = normalizedTracks.reduce(
          (sum, t) => sum + (t.durationSecs || 0),
          0,
        );
        const nextAlbums =
          normalizedTracks.length > 0
            ? s.dapSnapshot.albums.map((a) =>
                a.id === canonicalAlbumId
                  ? {
                      ...a,
                      trackCount: Math.max(a.trackCount, normalizedTracks.length),
                      totalBytes: a.totalBytes > 0 ? a.totalBytes : totalAlbumBytes,
                      totalDurationSecs:
                        a.totalDurationSecs > 0
                          ? a.totalDurationSecs
                          : totalAlbumDuration,
                    }
                  : a,
              )
            : s.dapSnapshot.albums;
        return {
          dapSnapshot: {
            ...s.dapSnapshot,
            albums: nextAlbums,
            tracks: nextTracks,
            totalTracks: Math.max(s.dapSnapshot.totalTracks, nextTracks.length),
          },
        };
      });
      return tracks;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '读取无线专辑曲目失败',
        description: parseIpcError(err).message,
      });
      return [];
    }
  },

  syncPlaylistToDap: async (playlistId, deviceId) => {
    const trimmedId = (playlistId || '').trim();
    if (!trimmedId) return;
    const syncKey = `playlist:${trimmedId}`;
    if (get().dapSyncingKeys[syncKey]) return;
    const targetDeviceId =
      deviceId ??
      get().dapSnapshot.device?.deviceId ??
      get().settings.preferredDapDeviceId ??
      null;
    set((s) => ({ dapSyncingKeys: { ...s.dapSyncingKeys, [syncKey]: true } }));
    try {
      const res = await tauriApi.dapSyncPlaylistToPlayer(trimmedId, targetDeviceId);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: '歌单已同步至播放器',
        description: `写入 ${res.filesCopied} 个文件${
          res.filesSkipped > 0 ? `，略过 ${res.filesSkipped} 个` : ''
        }`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '同步歌单失败',
        description: parseIpcError(err).message,
      });
    } finally {
      set((s) => {
        const next = { ...s.dapSyncingKeys };
        delete next[syncKey];
        return { dapSyncingKeys: next };
      });
    }
  },

  scanDapLibrary: async (deviceId) => {
    set({ dapScanning: true });
    try {
      const snapshot = await tauriApi.dapScanLibrary(deviceId ?? null);
      set({
        dapSnapshot: snapshot,
        dapScanning: snapshot.scanning,
      });
      const diag = snapshot.usbDiagnostic ?? null;
      lastDapDiagKind = diag?.kind ?? null;
      if (diag) {
        get().pushToast({
          tone: 'warning',
          title: diag.title,
          description: diag.detail,
        });
      } else if (snapshot.device) {
        get().pushToast({
          tone: 'success',
          title: `${snapshot.device.name} 扫描完成`,
          description: `${snapshot.totalAlbums} 张专辑 · ${snapshot.totalTracks} 首曲目`,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '未检测到播放器或存储卡',
          description: '请确认 USB 处于文件传输模式',
        });
      }
      return snapshot;
    } catch (err) {
      set({ dapScanning: false });
      get().pushToast({
        tone: 'error',
        title: '扫描播放器曲库失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  fixDapUsbConflict: async () => {
    set({ dapScanning: true });
    try {
      const snapshot = await tauriApi.dapFixUsbConflict();
      set({
        dapSnapshot: snapshot,
        dapScanning: snapshot.scanning,
      });
      const diag = snapshot.usbDiagnostic ?? null;
      lastDapDiagKind = diag?.kind ?? null;
      if (snapshot.device && !diag) {
        get().pushToast({
          tone: 'success',
          title: `已恢复连接 ${snapshot.device.name}`,
          description: `共读取 ${snapshot.totalAlbums} 张专辑 · ${snapshot.totalTracks} 首曲目`,
        });
      } else if (diag) {
        get().pushToast({
          tone: 'warning',
          title: diag.title,
          description: diag.detail,
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '已完成 USB 连接重置',
          description: '请接入播放器并开启文件传输模式',
        });
      }
      return snapshot;
    } catch (err) {
      set({ dapScanning: false });
      get().pushToast({
        tone: 'error',
        title: '修复 USB 连接冲突失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  selectDapDevice: async (deviceId) => {
    set({ dapLoading: true, dapScanning: true });
    try {
      const snapshot = await tauriApi.dapSelectDevice(deviceId);
      set({
        dapSnapshot: snapshot,
        dapLoading: false,
        dapScanning: snapshot.scanning,
      });
      void get().refreshSettings();
      if (snapshot.device) {
        get().pushToast({
          tone: 'success',
          title: `已切换至 ${snapshot.device.name}`,
          description: `共索引 ${snapshot.totalAlbums} 张专辑 · ${snapshot.totalTracks} 首曲目`,
        });
      }
      return snapshot;
    } catch (err) {
      set({ dapLoading: false, dapScanning: false });
      get().pushToast({
        tone: 'error',
        title: '切换设备失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  bindDapCustomFolder: async (folderPath) => {
    set({ dapLoading: true, dapScanning: true });
    try {
      const snapshot = await tauriApi.dapBindCustomFolder(folderPath);
      set({
        dapSnapshot: snapshot,
        dapLoading: false,
        dapScanning: snapshot.scanning,
      });
      void get().refreshSettings();
      get().pushToast({
        tone: 'success',
        title: '已绑定 TF 卡 / 播放器目录',
        description: `${folderPath} · ${snapshot.totalAlbums} 张专辑 / ${snapshot.totalTracks} 首曲目`,
      });
      return snapshot;
    } catch (err) {
      set({ dapLoading: false, dapScanning: false });
      get().pushToast({
        tone: 'error',
        title: '绑定目录失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  unbindDapCustomFolder: async (folderPath) => {
    set({ dapLoading: true });
    try {
      const snapshot = await tauriApi.dapUnbindCustomFolder(folderPath);
      set({
        dapSnapshot: snapshot,
        dapLoading: false,
        dapScanning: snapshot.scanning,
      });
      void get().refreshSettings();
      get().pushToast({
        tone: 'info',
        title: '已解除目录绑定',
        description: folderPath,
      });
      return snapshot;
    } catch (err) {
      set({ dapLoading: false });
      get().pushToast({
        tone: 'error',
        title: '解除绑定失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  updateDapTrack: async (req) => {
    try {
      const res = await tauriApi.dapUpdateTrack(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: '已更新曲目信息',
        description: res.message,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '修改曲目失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  updateDapAlbum: async (req) => {
    try {
      const res = await tauriApi.dapUpdateAlbum(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: '已更新专辑信息',
        description: res.message,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '修改专辑失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  deleteDapItems: async (req) => {
    try {
      const res = await tauriApi.dapDeleteItems(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: `已从设备删除 ${res.deletedCount} 项`,
        description:
          res.freedBytes > 0
            ? `已释放 ${formatBytes(res.freedBytes)} 空间${res.message ? ` · ${res.message}` : ''}`
            : res.message,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除设备文件失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  cleanDapJunkFiles: async (deviceId) => {
    try {
      const res = await tauriApi.dapCleanJunkFiles(deviceId);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
        dapJunkProgress: null,
      });
      get().pushToast({
        tone: 'success',
        title: `已清理 ${res.deletedCount} 个系统残留文件`,
        description:
          res.freedBytes > 0
            ? `已释放 ${formatBytes(res.freedBytes)}`
            : res.message || undefined,
      });
      return res;
    } catch (err) {
      set({ dapJunkProgress: null });
      get().pushToast({
        tone: 'error',
        title: '清理系统残留文件失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  cancelDapJunkCleanup: async () => {
    set((s) => ({
      dapJunkProgress: s.dapJunkProgress
        ? { ...s.dapJunkProgress, cancelled: true }
        : null,
    }));
    try {
      await tauriApi.dapCancelJunkCleanup();
      get().pushToast({
        tone: 'info',
        title: '已取消清理系统残留文件',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '取消清理失败',
        description: parseIpcError(err).message,
      });
    }
  },

  computeDapDiff: async (deviceIdOrStorageId, preferredStorageId) => {
    const resolvedStorageId =
      preferredStorageId !== undefined
        ? (preferredStorageId ?? null)
        : (deviceIdOrStorageId ?? null);
    try {
      return await tauriApi.dapComputeDiff(resolvedStorageId);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '计算播放器差异失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  triggerDapEnrich: async (deviceId, forceOnlineCovers = false) => {
    try {
      await tauriApi.dapTriggerEnrich(deviceId ?? null, forceOnlineCovers);
      get().pushToast({
        tone: 'info',
        title: '正在后台补全封面与音频规格',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '启动元数据补全失败',
        description: parseIpcError(err).message,
      });
    }
  },

  syncAlbumToDap: async (localAlbumId, opts) => {
    const syncKey = `album:${localAlbumId}`;
    if (get().dapSyncingKeys[syncKey]) return null;
    const { settings, dapSnapshot } = get();
    set((s) => ({ dapSyncingKeys: { ...s.dapSyncingKeys, [syncKey]: true } }));
    try {
      const req: DapSyncRequest = {
        deviceId: opts?.deviceId ?? dapSnapshot.device?.deviceId ?? settings.preferredDapDeviceId ?? null,
        storageId: opts?.storageId ?? settings.dapTargetStorageId ?? null,
        targetRootDir:
          opts?.targetRootDir !== undefined
            ? opts.targetRootDir
            : settings.dapTargetRootDir || 'Music',
        localAlbumId,
        localTrackIds: null,
        downloadTaskId: null,
        localPaths: null,
        destSubfolderName: null,
        overwriteExisting: opts?.overwriteExisting ?? false,
      };
      const res = await tauriApi.dapSyncToPlayer(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: `已同步专辑至 ${res.deviceName}`,
        description: `写入 ${res.filesCopied} 个文件${res.filesSkipped > 0 ? `，跳过已存在 ${res.filesSkipped} 个` : ''}（${formatBytes(res.bytesTransferred)}）· ${res.storageName}/${res.targetRelativePath}`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `同步专辑至${dapSnapshot.device?.name || '播放器'}失败`,
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      set((s) => {
        const next = { ...s.dapSyncingKeys };
        delete next[syncKey];
        return { dapSyncingKeys: next };
      });
    }
  },

  syncTrackToDap: async (localTrackId, opts) => {
    const syncKey = `track:${localTrackId}`;
    if (get().dapSyncingKeys[syncKey]) return null;
    const { settings, dapSnapshot } = get();
    set((s) => ({ dapSyncingKeys: { ...s.dapSyncingKeys, [syncKey]: true } }));
    try {
      const req: DapSyncRequest = {
        deviceId: opts?.deviceId ?? dapSnapshot.device?.deviceId ?? settings.preferredDapDeviceId ?? null,
        storageId: opts?.storageId ?? settings.dapTargetStorageId ?? null,
        targetRootDir:
          opts?.targetRootDir !== undefined
            ? opts.targetRootDir
            : settings.dapTargetRootDir || 'Music',
        localAlbumId: null,
        localTrackIds: [localTrackId],
        downloadTaskId: null,
        localPaths: null,
        destSubfolderName: opts?.destSubfolderName ?? null,
        overwriteExisting: opts?.overwriteExisting ?? false,
      };
      const res = await tauriApi.dapSyncToPlayer(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: `已同步单曲至 ${res.deviceName}`,
        description: `写入 ${res.filesCopied} 个文件${res.filesSkipped > 0 ? `，跳过 ${res.filesSkipped} 个` : ''} · ${res.storageName}/${res.targetRelativePath}`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `同步单曲至${dapSnapshot.device?.name || '播放器'}失败`,
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      set((s) => {
        const next = { ...s.dapSyncingKeys };
        delete next[syncKey];
        return { dapSyncingKeys: next };
      });
    }
  },

  syncTaskToDap: async (downloadTaskId, opts) => {
    const syncKey = `task:${downloadTaskId}`;
    if (get().dapSyncingKeys[syncKey]) return null;
    const { settings, dapSnapshot } = get();
    set((s) => ({ dapSyncingKeys: { ...s.dapSyncingKeys, [syncKey]: true } }));
    try {
      const req: DapSyncRequest = {
        deviceId: opts?.deviceId ?? dapSnapshot.device?.deviceId ?? settings.preferredDapDeviceId ?? null,
        storageId: opts?.storageId ?? settings.dapTargetStorageId ?? null,
        targetRootDir:
          opts?.targetRootDir !== undefined
            ? opts.targetRootDir
            : settings.dapTargetRootDir || 'Music',
        localAlbumId: null,
        localTrackIds: null,
        downloadTaskId,
        localPaths: null,
        destSubfolderName: null,
        overwriteExisting: opts?.overwriteExisting ?? false,
      };
      const res = await tauriApi.dapSyncToPlayer(req);
      set((s) => ({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
        tasks: s.tasks.map((t) =>
          t.id === downloadTaskId ? { ...t, dapSynced: true } : t,
        ),
      }));
      void get().refreshTasks();
      get().pushToast({
        tone: 'success',
        title: `已入库 ${res.deviceName}`,
        description: `传输 ${res.filesCopied} 个文件${res.filesSkipped > 0 ? `，跳过 ${res.filesSkipped} 个` : ''}（${formatBytes(res.bytesTransferred)}）`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `入库${dapSnapshot.device?.name || '播放器'}失败`,
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      set((s) => {
        const next = { ...s.dapSyncingKeys };
        delete next[syncKey];
        return { dapSyncingKeys: next };
      });
    }
  },

  syncLocalPathsToDap: async (localPaths, opts) => {
    if (!localPaths || localPaths.length === 0) return null;
    const syncKey = `paths:${opts?.destSubfolderName || localPaths[0]}`;
    if (get().dapSyncingKeys[syncKey]) return null;
    const { settings, dapSnapshot } = get();
    set((s) => ({ dapSyncingKeys: { ...s.dapSyncingKeys, [syncKey]: true } }));
    try {
      const req: DapSyncRequest = {
        deviceId: opts?.deviceId ?? dapSnapshot.device?.deviceId ?? settings.preferredDapDeviceId ?? null,
        storageId: opts?.storageId ?? settings.dapTargetStorageId ?? null,
        targetRootDir:
          opts?.targetRootDir !== undefined
            ? opts.targetRootDir
            : settings.dapTargetRootDir || 'Music',
        localAlbumId: null,
        localTrackIds: null,
        downloadTaskId: null,
        localPaths,
        destSubfolderName: opts?.destSubfolderName ?? null,
        overwriteExisting: opts?.overwriteExisting ?? false,
      };
      const res = await tauriApi.dapSyncToPlayer(req);
      set({
        dapSnapshot: res.snapshot,
        dapScanning: res.snapshot.scanning,
      });
      get().pushToast({
        tone: 'success',
        title: `已导入本地音乐至 ${res.deviceName}`,
        description: `写入 ${res.filesCopied} 个文件${res.filesSkipped > 0 ? `，跳过 ${res.filesSkipped} 个` : ''}（${formatBytes(res.bytesTransferred)}）`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `导入音乐至${dapSnapshot.device?.name || '播放器'}失败`,
        description: parseIpcError(err).message,
      });
      return null;
    } finally {
      set((s) => {
        const next = { ...s.dapSyncingKeys };
        delete next[syncKey];
        return { dapSyncingKeys: next };
      });
    }
  },

  playDapTrack: async (deviceId, trackId) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.dapPlayTrack(deviceId, trackId);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放设备曲目失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playDapAlbum: async (deviceId, albumId, startTrackId) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.dapPlayAlbum(deviceId, albumId, startTrackId ?? null);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放播放器专辑失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playDapQueue: async (deviceId, trackIds, startTrackId) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.dapPlayQueue(deviceId, trackIds, startTrackId);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放播放器曲目失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setDapAlbumCover: async (deviceId, albumId, opts) => {
    const dapLabel = get().dapSnapshot.device?.name || '播放器';
    try {
      const res = await tauriApi.dapSetAlbumCover(deviceId, albumId, opts);
      get().handleLibraryCoverUpdated(res);
      get().pushToast({
        tone: 'success',
        title: `${dapLabel}专辑封面已更新`,
        description:
          res.embeddedTracksUpdated > 0
            ? `已同步写入 ${res.embeddedTracksUpdated} 首曲目内嵌标签`
            : undefined,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `更新${dapLabel}封面失败`,
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  loadDapCacheStats: async () => {
    try {
      const stats = await tauriApi.dapGetCacheStats();
      set({ dapCacheStats: stats });
      return stats;
    } catch {
      return get().dapCacheStats;
    }
  },

  clearDapCache: async () => {
    try {
      const stats = await tauriApi.dapClearCache();
      set({ dapCacheStats: stats });
      get().pushToast({
        tone: 'success',
        title: '已清理播放器播放缓存',
      });
      return stats;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '清理播放缓存失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  importDapItemsToLocal: async (deviceId, objectIds) => {
    if (!objectIds || objectIds.length === 0) return null;
    try {
      const res = await tauriApi.dapImportToLocal(deviceId, objectIds);
      await Promise.allSettled([
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
      ]);
      get().pushToast({
        tone: 'success',
        title: '已导出至电脑本地曲库',
        description: `共导入 ${res.filesImported} 个文件（${formatBytes(res.bytesCopied)}）至 ${res.destDir}`,
      });
      return res;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导出至本地曲库失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchSyncAlbumsToDap: async (albumIds, opts) => {
    const uniqueIds = Array.from(
      new Set(albumIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0 || get().dapBatchProgress?.running) return null;
    const { settings, dapSnapshot } = get();
    const dapLabel = dapSnapshot.device?.name || '播放器';
    try {
      const res = await tauriApi.dapBatchSyncAlbums(uniqueIds, {
        deviceId:
          opts?.deviceId ??
          dapSnapshot.device?.deviceId ??
          settings.preferredDapDeviceId ??
          null,
        storageId: opts?.storageId ?? settings.dapTargetStorageId ?? null,
        targetRootDir:
          opts?.targetRootDir !== undefined
            ? opts.targetRootDir
            : settings.dapTargetRootDir || 'Music',
        overwriteExisting: opts?.overwriteExisting ?? false,
      });
      if (res.snapshot) {
        set({
          dapSnapshot: res.snapshot,
          dapScanning: res.snapshot.scanning,
          dapBatchProgress: null,
        });
      } else {
        set({ dapBatchProgress: null });
        void get().refreshDapSnapshot();
      }
      get().pushToast({
        tone: res.cancelled || res.failedCount > 0 ? 'warning' : 'success',
        title: res.cancelled
          ? `已停止同步至${dapLabel}`
          : `已同步至${dapLabel}`,
        description:
          res.message ||
          `成功 ${res.succeededCount} 张${
            res.skippedCount > 0 ? ` · 跳过 ${res.skippedCount} 张` : ''
          }${res.failedCount > 0 ? ` · 失败 ${res.failedCount} 张` : ''}`,
      });
      return res;
    } catch (err) {
      set({ dapBatchProgress: null });
      get().pushToast({
        tone: 'error',
        title: `批量同步至${dapLabel}失败`,
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchImportDapItemsToLocal: async (deviceId, objectIds, destDir) => {
    const uniqueIds = Array.from(
      new Set(objectIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (!deviceId || uniqueIds.length === 0 || !destDir) return null;
    try {
      const res = await tauriApi.dapBatchImportItems(deviceId, uniqueIds, destDir);
      if (res.snapshot) {
        set({
          dapSnapshot: res.snapshot,
          dapScanning: res.snapshot.scanning,
          dapBatchProgress: null,
        });
      } else {
        set({ dapBatchProgress: null });
      }
      const refreshOps: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
      ];
      if (get().allLocalTracks.length > 0) {
        refreshOps.push(get().refreshAllLocalTracks());
      }
      await Promise.allSettled(refreshOps);
      get().pushToast({
        tone: res.cancelled || res.failedCount > 0 ? 'warning' : 'success',
        title: res.cancelled ? '已停止导出至本地曲库' : '已导出至本地曲库',
        description:
          res.message ||
          `已导入 ${res.succeededCount} 项（${formatBytes(res.bytesTransferred)}）`,
      });
      return res;
    } catch (err) {
      set({ dapBatchProgress: null });
      get().pushToast({
        tone: 'error',
        title: '导出至本地曲库失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  batchUpdateDapAlbumsArtist: async (req) => {
    if (!req.deviceId || !req.albumIds || req.albumIds.length === 0) return null;
    try {
      const res = await tauriApi.dapBatchUpdateAlbumsArtist(req);
      if (res.snapshot) {
        set({
          dapSnapshot: res.snapshot,
          dapScanning: res.snapshot.scanning,
          dapBatchProgress: null,
        });
      } else {
        set({ dapBatchProgress: null });
        void get().refreshDapSnapshot();
      }
      get().pushToast({
        tone: res.cancelled || res.failedCount > 0 ? 'warning' : 'success',
        title: res.cancelled ? '已停止更新专辑艺人' : '已更新播放器专辑艺人',
        description: res.message,
      });
      return res;
    } catch (err) {
      set({ dapBatchProgress: null });
      get().pushToast({
        tone: 'error',
        title: '更新播放器专辑艺人失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  cancelDapBatch: async () => {
    set((s) => ({
      dapBatchProgress: s.dapBatchProgress
        ? { ...s.dapBatchProgress, cancelled: true }
        : null,
    }));
    try {
      await tauriApi.dapCancelBatch();
      get().pushToast({
        tone: 'info',
        title: '正在停止批量任务',
        description: '当前文件传输完成后停止',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '停止批量任务失败',
        description: parseIpcError(err).message,
      });
    }
  },

  handleDapStatusEvent: (event) => {
    const prevDevice = get().dapSnapshot.device;
    const prevConnected = Boolean(prevDevice?.connected);
    const prevDeviceId = prevDevice?.deviceId ?? null;
    const prevStorageCount = prevDevice?.storages?.length ?? 0;
    const nextDeviceId = event.device?.deviceId ?? null;
    const nextStorageCount = event.device?.storages?.length ?? 0;
    const diag = event.usbDiagnostic ?? null;

    set((s) => ({
      dapScanning: event.scanning,
      dapSnapshot: {
        ...s.dapSnapshot,
        device: event.device,
        availableDevices: event.availableDevices,
        scanning: event.scanning,
        usbDiagnostic: diag,
        ...(!event.connected && !event.device
          ? {
              albums: [],
              tracks: [],
              totalAlbums: 0,
              totalTracks: 0,
              totalMusicBytes: 0,
              scannedAt: 0,
            }
          : {}),
      },
    }));

    if (diag && diag.kind !== lastDapDiagKind) {
      lastDapDiagKind = diag.kind;
      get().pushToast({
        tone: 'warning',
        title: diag.title,
        description: diag.detail,
      });
    } else if (!diag) {
      lastDapDiagKind = null;
    }

    if (
      event.connected &&
      event.device &&
      (!prevConnected ||
        prevDeviceId !== nextDeviceId ||
        (prevStorageCount === 0 && nextStorageCount > 0))
    ) {
      if (!diag) {
        get().pushToast({
          tone: 'success',
          title: `已连接 ${event.device.name}`,
          description: event.message || '正在扫描播放器曲库...',
        });
      }
    } else if (!event.connected && prevConnected) {
      get().pushToast({
        tone: 'info',
        title: `${prevDevice?.name || '播放器'} 已断开连接`,
        description: event.message || undefined,
      });
    }
  },

  handleDapLibraryUpdated: (snapshot) => {
    set({
      dapSnapshot: snapshot,
      dapScanning: snapshot.scanning,
      dapLoading: false,
    });
    const diag = snapshot.usbDiagnostic ?? null;
    if (diag && diag.kind !== lastDapDiagKind) {
      lastDapDiagKind = diag.kind;
      get().pushToast({
        tone: 'warning',
        title: diag.title,
        description: diag.detail,
      });
    } else if (!diag) {
      lastDapDiagKind = null;
    }
  },

  handleDapSyncProgress: (progress) => {
    if (dapSyncProgressClearTimer !== null) {
      window.clearTimeout(dapSyncProgressClearTimer);
      dapSyncProgressClearTimer = null;
    }

    const isDone = progress.stage === 'Completed' || progress.stage === 'Failed';
    const curState = get();
    const keyNeedsUpdate = Boolean(
      progress.sourceKey &&
        (isDone
          ? Boolean(curState.dapSyncingKeys[progress.sourceKey])
          : !curState.dapSyncingKeys[progress.sourceKey]),
    );

    if (!isDone && !keyNeedsUpdate) {
      const prev = curState.dapSyncProgress;
      if (
        prev &&
        prev.jobId === progress.jobId &&
        prev.stage === progress.stage &&
        prev.filesDone === progress.filesDone &&
        prev.filesTotal === progress.filesTotal &&
        prev.currentFile === progress.currentFile &&
        prev.message === progress.message &&
        Math.round((prev.progress || 0) * 10) ===
          Math.round((progress.progress || 0) * 10) &&
        Math.floor((prev.bytesTransferred || 0) / 65536) ===
          Math.floor((progress.bytesTransferred || 0) / 65536) &&
        Math.round((prev.speedBytesPerSec || 0) / 10240) ===
          Math.round((progress.speedBytesPerSec || 0) / 10240)
      ) {
        return;
      }
    }

    set((s) => {
      let nextKeys = s.dapSyncingKeys;
      if (progress.sourceKey) {
        if (isDone) {
          if (s.dapSyncingKeys[progress.sourceKey]) {
            nextKeys = { ...s.dapSyncingKeys };
            delete nextKeys[progress.sourceKey];
          }
        } else if (!s.dapSyncingKeys[progress.sourceKey]) {
          nextKeys = { ...s.dapSyncingKeys, [progress.sourceKey]: true };
        }
      }
      return {
        dapSyncProgress: progress,
        dapSyncingKeys: nextKeys,
      };
    });

    if (progress.stage === 'Completed') {
      void get().refreshTasks();
    }

    if (isDone) {
      const finishedJobId = progress.jobId;
      dapSyncProgressClearTimer = window.setTimeout(() => {
        if (get().dapSyncProgress?.jobId === finishedJobId) {
          set({ dapSyncProgress: null });
        }
        dapSyncProgressClearTimer = null;
      }, 3600);
    }
  },

  handleDapBatchProgress: (ev) => {
    if (!ev.running) {
      if (get().dapBatchProgress !== null) {
        set({ dapBatchProgress: null });
      }
      return;
    }
    set({ dapBatchProgress: ev });
  },

  handleDapEnrichProgress: (ev) => {
    if (ev.running) {
      set({ dapEnrichProgress: ev });
      return;
    }

    set((s) => ({
      dapEnrichProgress: null,
      dapSnapshot: s.dapSnapshot.enriching
        ? {
            ...s.dapSnapshot,
            enriching: false,
            enrichDone: ev.done,
            enrichTotal: ev.total,
          }
        : s.dapSnapshot,
    }));

    if (ev.coversFound > 0 || ev.specsProbed > 0) {
      const parts: string[] = [];
      if (ev.coversFound > 0) parts.push(`已补全 ${ev.coversFound} 张封面`);
      if (ev.specsProbed > 0) parts.push(`已解析 ${ev.specsProbed} 首曲目规格与码率`);
      get().pushToast({
        tone: 'success',
        title: `${get().dapSnapshot.device?.name || '播放器'}元数据补全完成`,
        description: parts.join(' · '),
      });
    }
  },

  setDapJunkProgress: (p) => {
    if (!p || !p.running) {
      if (get().dapJunkProgress !== null) {
        set({ dapJunkProgress: null });
      }
      return;
    }
    set({ dapJunkProgress: normalizeDapJunkProgress(p) });
  },

  setDapCacheProgress: (p) => {
    if (!p || !p.running) {
      if (get().dapCacheProgress !== null) {
        set({ dapCacheProgress: null });
      }
      return;
    }
    set({ dapCacheProgress: p });
  },

  loadCurrentWaveform: async (filePath) => {
    const trimmed = (filePath || '').trim();
    if (!isReadableLocalPath(trimmed) || !isTauriRuntime()) {
      lastWaveformFilePath = null;
      waveformRequestSeq += 1;
      set({ currentWaveform: null });
      return;
    }
    const existing = get().currentWaveform;
    if (existing && existing.filePath === trimmed && lastWaveformFilePath === trimmed) {
      return;
    }
    if (existing && existing.filePath !== trimmed) {
      set({ currentWaveform: null });
    }
    lastWaveformFilePath = trimmed;
    const seq = ++waveformRequestSeq;
    try {
      const envelope = await tauriApi.playerGetWaveform(trimmed, 128);
      if (waveformRequestSeq !== seq) return;
      set({ currentWaveform: envelope });
    } catch {
      if (waveformRequestSeq !== seq) return;
      set({ currentWaveform: null });
    }
  },

  setPlaybackFromEvent: (next) => {
    const {
      playback: prev,
      playbackProgress: prevProg,
      cloudStreamQueue,
      cloudStreamLoadingFsId,
    } = get();
    const merged = applyIncomingPlaybackState(next, get, set);
    syncWaveformForPlayback(merged, get, set);
    syncPlayStatsForPlayback(merged, get);
    syncBookmarksAndAbLoopForPlayback(merged, get, set);
    const prevPos = Math.max(prev.positionSecs || 0, prevProg.positionSecs || 0);
    const prevDur = prevProg.durationSecs || prev.durationSecs || 0;
    const reachedCloudEof =
      Boolean(cloudStreamQueue && cloudStreamQueue.items.length > 1) &&
      cloudStreamLoadingFsId === null &&
      merged.loopMode !== 'one' &&
      (prev.isPlaying || prevProg.isPlaying) &&
      prev.isAudition &&
      Boolean(prev.auditionTrack?.isCloudStream) &&
      prevDur > 1 &&
      prevPos >= prevDur - 2.0 &&
      !merged.isPlaying &&
      merged.isAudition &&
      merged.positionSecs === 0 &&
      merged.auditionTrack?.fsId === prev.auditionTrack?.fsId;
    if (reachedCloudEof) {
      void get().nextTrack();
    }
  },

  handlePlayerProgress: (ev) => {
    const { playback, playbackProgress: prev } = get();
    const reportedDur =
      (ev.durationSecs > 0 ? ev.durationSecs : 0) || playback.durationSecs || 0;
    const effectiveDuration = resolveEffectiveTrackDuration(
      playback.currentTrack,
      reportedDur,
      playback.isAudition,
    );
    const strictCue =
      !playback.isAudition && isVirtualCueTrack(playback.currentTrack);
    const nextDurationSecs =
      effectiveDuration > 0 ? effectiveDuration : Math.max(0, ev.durationSecs || 0);
    const nextPositionSecs = clampTrackSeekPosition(
      ev.positionSecs || 0,
      nextDurationSecs,
      strictCue,
    );
    const nextBitrateKbps = Math.max(0, Math.round(ev.bitrateKbps || 0));
    const nextIsPlaying = Boolean(ev.isPlaying);

    const unchanged =
      prev.isPlaying === nextIsPlaying &&
      (prev.positionSecs === 0) === (nextPositionSecs === 0) &&
      Math.abs(prev.positionSecs - nextPositionSecs) < 0.05 &&
      Math.abs(prev.durationSecs - nextDurationSecs) < 0.05 &&
      Math.round(prev.bitrateKbps || 0) === nextBitrateKbps;

    if (!unchanged) {
      set({
        playbackProgress: {
          positionSecs: nextPositionSecs,
          durationSecs: nextDurationSecs,
          bitrateKbps: nextBitrateKbps,
          isPlaying: nextIsPlaying,
        },
      });
    }

    syncAbPassageLoopTimer(get);
    checkAndEnforceAbPassageLoop(get, nextPositionSecs);
  },

  handlePlayerError: (message) => {
    stopAbPassageLoopTimer();
    set((s) => ({
      playback: {
        ...s.playback,
        isPlaying: false,
        buffering: false,
        bufferingText: null,
        playbackError: message,
      },
      playbackProgress: {
        ...s.playbackProgress,
        isPlaying: false,
      },
      dapCacheProgress: null,
    }));
    get().pushToast({
      tone: 'error',
      title: '播放失败',
      description: message,
    });
  },

  refreshPlayerState: async () => {
    try {
      const rawPlayback = await tauriApi.playerGetState();
      const cur = !rawPlayback.isAudition ? rawPlayback.currentTrack : null;
      lastPlayStatTrackId =
        cur && !cur.id.startsWith('dap::') && !cur.id.startsWith('optical::')
          ? cur.id
          : null;
      const playback = applyIncomingPlaybackState(rawPlayback, get, set);
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch {
      // ignore
    }
  },

  refreshAudioDevices: async () => {
    try {
      const audioDevices = await tauriApi.playerListDevices();
      set({ audioDevices });
    } catch {
      // ignore
    }
  },

  loadAudioDevices: async () => {
    await get().refreshAudioDevices();
  },

  setAudioDevice: async (deviceId) => {
    const normalized = deviceId || 'auto';
    try {
      const rawPlayback = await tauriApi.playerSetDevice(normalized);
      const matchedName =
        normalized === 'auto'
          ? null
          : rawPlayback.configuredDeviceName && rawPlayback.configuredDeviceName !== '系统默认'
            ? rawPlayback.configuredDeviceName
            : get().audioDevices.find((d) => d.id === normalized)?.name ?? null;
      applyIncomingPlaybackState(rawPlayback, get, set, {
        dacCapabilities: null,
      });
      await get().updateSettings(
        { audioDeviceId: normalized, audioDeviceName: matchedName },
        { silent: true },
      );
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换音频输出设备失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setWasapiExclusive: async (exclusive) => {
    try {
      const rawPlayback = await tauriApi.playerSetWasapiExclusive(exclusive);
      applyIncomingPlaybackState(rawPlayback, get, set);
      await get().updateSettings({ wasapiExclusive: exclusive }, { silent: true });
      get().pushToast({
        tone: 'success',
        title: exclusive ? '已开启 WASAPI 独占模式' : '已切换为 WASAPI 共享模式',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换 WASAPI 模式失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setBitPerfectMode: async (enabled) => {
    try {
      const rawPlayback = await tauriApi.playerSetBitPerfect(enabled);
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: { ...s.settings, bitPerfectMode: enabled },
      }));
      await get().updateSettings({ bitPerfectMode: enabled }, { silent: true });
      get().pushToast({
        tone: 'success',
        title: enabled ? '已开启 0.0 dB 源码直通' : '已切换为软件音量',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换源码直通失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setDsdOutputMode: async (mode) => {
    try {
      const rawPlayback = await tauriApi.playerSetDsdMode(mode);
      const resolvedMode =
        rawPlayback.dsdOutputMode ||
        (mode.trim().toLowerCase() === 'native' || mode.trim().toLowerCase() === 'dop'
          ? 'native'
          : 'pcm');
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: { ...s.settings, dsdOutputMode: resolvedMode },
      }));
      get().pushToast({
        tone: 'success',
        title:
          resolvedMode === 'native'
            ? '已切换为 DoP 原生输出'
            : '已切换为 DSD 转 28-bit PCM',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换 DSD 输出方式失败',
        description: parseIpcError(err).message,
      });
    }
  },

  applyAudiophileSettings: async (opts) => {
    try {
      const rawPlayback = await tauriApi.playerApplyAudiophileSettings(opts);
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: {
          ...s.settings,
          autoSwitchUsbDac: opts.autoSwitchUsbDac,
          dacLockDelayMs: opts.dacLockDelayMs,
          dsdTargetSampleRate: opts.dsdTargetSampleRate,
        },
      }));
      await get().updateSettings(
        {
          autoSwitchUsbDac: opts.autoSwitchUsbDac,
          dacLockDelayMs: opts.dacLockDelayMs,
          dsdTargetSampleRate: opts.dsdTargetSampleRate,
        },
        { silent: true },
      );
      get().pushToast({
        tone: 'success',
        title: '音频输出设置已更新',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '应用音频引擎设置失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playAlbum: async (albumId, startTrackId) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.playerPlayAlbum(albumId, startTrackId);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放专辑失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playTrack: async (trackId, queueTrackIds) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.playerPlayTrack(trackId, queueTrackIds ?? null);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放音轨失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playAudition: async (track) => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.playerPlayAudition(track);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      get().pushToast({
        tone: 'info',
        title: '开始在线试听',
        description: `${track.title}${track.artist ? ` · ${track.artist}` : ''}`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '在线试听失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playCloudTrack: async (req, meta) => {
    get().clearAbPassageLoop();
    set({ cloudStreamLoadingFsId: req.fsId });
    try {
      const rawPlayback = await tauriApi.playerPlayCloudTrack(req);
      const prevQueue = get().cloudStreamQueue;
      let items: CloudStreamQueueItem[];
      if (req.queue && req.queue.length > 0) {
        items = req.queue;
      } else if (prevQueue && prevQueue.shareUrl === req.shareUrl && prevQueue.items.length > 0) {
        items = prevQueue.items;
      } else {
        items = [{ fsId: req.fsId, title: req.title, artist: req.artist, size: 0 }];
      }
      const foundIdx = items.findIndex((it) => it.fsId === req.fsId);
      const nextQueue: CloudStreamQueueState = {
        albumId: meta?.albumId ?? (prevQueue?.shareUrl === req.shareUrl ? prevQueue.albumId : undefined),
        shareUrl: req.shareUrl,
        sharePwd: req.sharePwd ?? null,
        albumTitle: req.albumTitle,
        coverUrl: req.coverUrl ?? null,
        artist: req.artist,
        formatBadge:
          meta?.formatBadge ??
          (prevQueue?.shareUrl === req.shareUrl ? prevQueue.formatBadge : undefined),
        unzipPassword:
          meta?.unzipPassword ??
          (prevQueue?.shareUrl === req.shareUrl ? prevQueue.unzipPassword : null),
        items,
        currentIndex: foundIdx >= 0 ? foundIdx : 0,
      };
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: nextQueue,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      const parsed = parseIpcError(err);
      get().pushToast({
        tone: 'error',
        title: '云端播放失败',
        description: parsed.message,
      });
      if (parsed.isBaiduLoginRequired) {
        set({ baiduWizardModalOpen: true });
      }
    } finally {
      if (get().cloudStreamLoadingFsId === req.fsId) {
        set({ cloudStreamLoadingFsId: null });
      }
    }
  },

  downloadCurrentCloudTrack: async () => {
    const { playback, cloudStreamQueue, baiduAuth } = get();
    const audition = playback.auditionTrack;
    const activeItem =
      cloudStreamQueue && cloudStreamQueue.items[cloudStreamQueue.currentIndex]
        ? cloudStreamQueue.items[cloudStreamQueue.currentIndex]
        : null;

    const shareUrl = audition?.shareUrl || cloudStreamQueue?.shareUrl || '';
    const sharePwd = audition?.sharePwd ?? cloudStreamQueue?.sharePwd ?? null;
    const fsId = audition?.fsId ?? activeItem?.fsId ?? null;

    if (!shareUrl || fsId == null) {
      get().pushToast({
        tone: 'warning',
        title: '当前音轨不支持单曲下载',
        description: '仅网盘音频支持单曲下载',
      });
      return null;
    }

    const baiduReady =
      baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;
    if (!baiduReady) {
      get().pushToast({
        tone: 'warning',
        title: '请先连接百度网盘',
        description: '授权后即可下载当前单曲',
      });
      set({ baiduWizardModalOpen: true });
      return null;
    }

    const trackTitle = audition?.title || activeItem?.title || '无损单曲';
    const albumTitle = cloudStreamQueue?.albumTitle || trackTitle;
    const artist = audition?.artist || activeItem?.artist || cloudStreamQueue?.artist || '';
    const coverUrl = audition?.coverUrl || cloudStreamQueue?.coverUrl || '';

    return await get().enqueueDownload({
      albumId: cloudStreamQueue?.albumId || `cloud-${fsId}`,
      albumTitle:
        albumTitle && albumTitle !== trackTitle ? `${albumTitle} · ${trackTitle}` : trackTitle,
      artist,
      coverUrl,
      formatBadge: cloudStreamQueue?.formatBadge || playback.codecInfo || 'Hi-Res',
      shareUrl,
      sharePwd,
      unzipPassword: cloudStreamQueue?.unzipPassword ?? null,
      targetDir: null,
      selectedFsIds: [fsId],
      selectedTrackNames: null,
    });
  },

  togglePlay: async () => {
    try {
      const rawPlayback = await tauriApi.playerTogglePlay();
      applyIncomingPlaybackState(rawPlayback, get, set);
      syncAbPassageLoopTimer(get);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放控制失败',
        description: parseIpcError(err).message,
      });
    }
  },

  seekPlayer: async (positionSecs) => {
    const { playback, playbackProgress } = get();
    const reportedDur =
      (playbackProgress.durationSecs > 0 ? playbackProgress.durationSecs : 0) ||
      playback.durationSecs ||
      0;
    const effectiveDuration = resolveEffectiveTrackDuration(
      playback.currentTrack,
      reportedDur,
      playback.isAudition,
    );
    const strictCue =
      !playback.isAudition && isVirtualCueTrack(playback.currentTrack);
    const clampedTarget = clampTrackSeekPosition(
      positionSecs,
      effectiveDuration,
      strictCue,
    );
    set((s) => ({
      playbackProgress: {
        ...s.playbackProgress,
        positionSecs: clampedTarget,
        ...(effectiveDuration > 0 ? { durationSecs: effectiveDuration } : {}),
      },
    }));
    try {
      const rawNextPlayback = await tauriApi.playerSeek(clampedTarget);
      applyIncomingPlaybackState(rawNextPlayback, get, set);
      syncAbPassageLoopTimer(get);
    } catch {
      // ignore rapid scrub errors
    }
  },

  nextTrack: async () => {
    get().clearAbPassageLoop();
    const { playback, cloudStreamQueue } = get();
    if (
      playback.isAudition &&
      playback.auditionTrack?.isCloudStream &&
      cloudStreamQueue &&
      cloudStreamQueue.items.length > 1
    ) {
      const len = cloudStreamQueue.items.length;
      const nextIdx =
        playback.loopMode === 'shuffle'
          ? (cloudStreamQueue.currentIndex + 1 + Math.floor(Math.random() * (len - 1))) % len
          : (cloudStreamQueue.currentIndex + 1) % len;
      const target = cloudStreamQueue.items[nextIdx];
      await get().playCloudTrack({
        shareUrl: cloudStreamQueue.shareUrl,
        sharePwd: cloudStreamQueue.sharePwd ?? null,
        fsId: target.fsId,
        title: target.title,
        artist: target.artist || cloudStreamQueue.artist,
        albumTitle: cloudStreamQueue.albumTitle,
        coverUrl: cloudStreamQueue.coverUrl ?? null,
        queue: cloudStreamQueue.items,
      });
      return;
    }
    try {
      const rawPlaybackNext = await tauriApi.playerNext();
      const playbackNext = applyIncomingPlaybackState(rawPlaybackNext, get, set);
      syncWaveformForPlayback(playbackNext, get, set);
      syncPlayStatsForPlayback(playbackNext, get);
      syncBookmarksAndAbLoopForPlayback(playbackNext, get, set);
    } catch {
      // ignore
    }
  },

  prevTrack: async () => {
    get().clearAbPassageLoop();
    const { playback, cloudStreamQueue } = get();
    if (
      playback.isAudition &&
      playback.auditionTrack?.isCloudStream &&
      cloudStreamQueue &&
      cloudStreamQueue.items.length > 1
    ) {
      const len = cloudStreamQueue.items.length;
      const prevIdx =
        playback.loopMode === 'shuffle'
          ? (cloudStreamQueue.currentIndex + 1 + Math.floor(Math.random() * (len - 1))) % len
          : (cloudStreamQueue.currentIndex - 1 + len) % len;
      const target = cloudStreamQueue.items[prevIdx];
      await get().playCloudTrack({
        shareUrl: cloudStreamQueue.shareUrl,
        sharePwd: cloudStreamQueue.sharePwd ?? null,
        fsId: target.fsId,
        title: target.title,
        artist: target.artist || cloudStreamQueue.artist,
        albumTitle: cloudStreamQueue.albumTitle,
        coverUrl: cloudStreamQueue.coverUrl ?? null,
        queue: cloudStreamQueue.items,
      });
      return;
    }
    try {
      const rawPlaybackPrev = await tauriApi.playerPrev();
      const playbackPrev = applyIncomingPlaybackState(rawPlaybackPrev, get, set);
      syncWaveformForPlayback(playbackPrev, get, set);
      syncPlayStatsForPlayback(playbackPrev, get);
      syncBookmarksAndAbLoopForPlayback(playbackPrev, get, set);
    } catch {
      // ignore
    }
  },

  setVolume: async (volume) => {
    const clamped = Math.max(0, Math.min(100, Math.round(volume)));
    set((s) => ({ playback: { ...s.playback, volume: clamped } }));
    try {
      const rawPlayback = await tauriApi.playerSetVolume(clamped);
      applyIncomingPlaybackState(rawPlayback, get, set);
    } catch {
      // ignore
    }
  },

  setMuted: async (muted) => {
    set((s) => ({ playback: { ...s.playback, muted } }));
    try {
      const rawPlayback = await tauriApi.playerSetMuted(muted);
      applyIncomingPlaybackState(rawPlayback, get, set);
    } catch {
      // ignore
    }
  },

  cycleLoopMode: async () => {
    const current = get().playback.loopMode;
    const next: LoopMode =
      current === 'list' ? 'one' : current === 'one' ? 'shuffle' : 'list';
    try {
      const rawPlayback = await tauriApi.playerSetLoopMode(next);
      applyIncomingPlaybackState(rawPlayback, get, set);
    } catch {
      // ignore
    }
  },

  playNextInQueue: async (tracksOrIds) => {
    const { trackIds, tracks } = splitQueueInput(tracksOrIds);
    if (trackIds.length === 0) return;
    try {
      const rawPlayback = await tauriApi.playerPlayNext(trackIds, tracks);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, (_s, merged) =>
        merged.isAudition ? {} : { cloudStreamQueue: null },
      );
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      get().pushToast({
        tone: 'success',
        title: '已加入下一首播放',
        description: trackIds.length > 1 ? `共 ${trackIds.length} 首曲目` : undefined,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '加入下一首播放失败',
        description: parseIpcError(err).message,
      });
    }
  },

  appendTracksToQueue: async (tracksOrIds) => {
    const { trackIds, tracks } = splitQueueInput(tracksOrIds);
    if (trackIds.length === 0) return;
    try {
      const rawPlayback = await tauriApi.playerAppendQueue(trackIds, tracks);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, (_s, merged) =>
        merged.isAudition ? {} : { cloudStreamQueue: null },
      );
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      get().pushToast({
        tone: 'success',
        title: '已加入播放队列',
        description: trackIds.length > 1 ? `共 ${trackIds.length} 首曲目` : undefined,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '加入播放队列失败',
        description: parseIpcError(err).message,
      });
    }
  },

  removeQueueIndex: async (index) => {
    try {
      const rawPlayback = await tauriApi.playerRemoveQueueIndex(index);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set);
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '移除队列曲目失败',
        description: parseIpcError(err).message,
      });
    }
  },

  removeQueueIndices: async (indices) => {
    if (!indices || indices.length === 0) return;
    const prevLen = get().playback.queue.length;
    try {
      const rawPlayback = await tauriApi.playerRemoveQueueIndices(indices);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, (_s, merged) =>
        merged.queue.length === 0 ? { cloudStreamQueue: null } : {},
      );
      syncWaveformForPlayback(playback, get, set);
      syncPlayStatsForPlayback(playback, get);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      const removed = Math.max(0, prevLen - playback.queue.length);
      if (removed > 0) {
        get().pushToast({
          tone: 'info',
          title: `已从播放队列移除 ${removed} 首曲目`,
        });
      }
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量移除队列曲目失败',
        description: parseIpcError(err).message,
      });
    }
  },

  promoteQueueIndices: async (indices) => {
    if (!indices || indices.length === 0) return;
    try {
      const rawPlayback = await tauriApi.playerPromoteQueueIndices(indices);
      applyIncomingPlaybackState(rawPlayback, get, set);
      get().pushToast({
        tone: 'success',
        title: '已移至下一首播放',
        description: indices.length > 1 ? `共前移 ${indices.length} 首曲目` : undefined,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '批量调整队列顺序失败',
        description: parseIpcError(err).message,
      });
    }
  },

  deduplicateQueue: async () => {
    const prevLen = get().playback.queue.length;
    try {
      const rawPlayback = await tauriApi.playerDeduplicateQueue();
      const playback = applyIncomingPlaybackState(rawPlayback, get, set);
      const removed = Math.max(0, prevLen - playback.queue.length);
      get().pushToast({
        tone: removed > 0 ? 'success' : 'info',
        title:
          removed > 0
            ? `播放队列已去重（移除 ${removed} 首重复曲目）`
            : '当前播放队列无重复曲目',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放队列去重失败',
        description: parseIpcError(err).message,
      });
    }
  },

  clearPlayedQueue: async () => {
    const prevLen = get().playback.queue.length;
    try {
      const rawPlayback = await tauriApi.playerClearPlayedQueue();
      const playback = applyIncomingPlaybackState(rawPlayback, get, set);
      const removed = Math.max(0, prevLen - playback.queue.length);
      if (removed > 0) {
        get().pushToast({
          tone: 'info',
          title: `已清理 ${removed} 首已播记录`,
        });
      }
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '清理已播记录失败',
        description: parseIpcError(err).message,
      });
    }
  },

  groupQueueByClockDomain: async () => {
    try {
      const rawPlayback = await tauriApi.playerGroupQueueClockDomain();
      applyIncomingPlaybackState(rawPlayback, get, set);
      get().pushToast({
        tone: 'success',
        title: '已按 DAC 晶振域归并待播队列',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '归并待播队列失败',
        description: parseIpcError(err).message,
      });
    }
  },

  moveQueueItem: async (fromIndex, toIndex) => {
    if (fromIndex === toIndex) return;
    try {
      const rawPlayback = await tauriApi.playerMoveQueueItem(fromIndex, toIndex);
      applyIncomingPlaybackState(rawPlayback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '调整队列顺序失败',
        description: parseIpcError(err).message,
      });
    }
  },

  clearPlaybackQueue: async () => {
    get().clearAbPassageLoop();
    try {
      const rawPlayback = await tauriApi.playerClearQueue();
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      get().pushToast({
        tone: 'info',
        title: '已清空播放队列',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '清空播放队列失败',
        description: parseIpcError(err).message,
      });
    }
  },

  loadCurrentTrackBookmarks: async (trackId) => {
    const { playback } = get();
    const resolvedTrackId =
      trackId !== undefined
        ? (trackId || '').trim() || null
        : !playback.isAudition
          ? playback.currentTrack?.id?.trim() || null
          : null;

    if (
      !isBookmarkableTrackId(resolvedTrackId) ||
      (trackId === undefined && playback.isAudition)
    ) {
      trackBookmarksRequestSeq += 1;
      lastBookmarksTrackId = null;
      set({ currentTrackBookmarks: [] });
      return;
    }

    const seq = ++trackBookmarksRequestSeq;
    lastBookmarksTrackId = resolvedTrackId;
    set((s) =>
      s.currentTrackBookmarks.some((bm) => bm.trackId !== resolvedTrackId)
        ? { currentTrackBookmarks: [] }
        : s,
    );

    if (!isTauriRuntime()) {
      return;
    }

    try {
      const list = await tauriApi.trackBookmarksList(resolvedTrackId);
      if (trackBookmarksRequestSeq !== seq) return;
      const safeList = Array.isArray(list) ? sortTrackBookmarks(list) : [];
      set({ currentTrackBookmarks: safeList });
    } catch {
      if (trackBookmarksRequestSeq !== seq) return;
      set((s) =>
        s.currentTrackBookmarks.some((bm) => bm.trackId !== resolvedTrackId)
          ? { currentTrackBookmarks: [] }
          : s,
      );
    }
  },

  upsertTrackBookmark: async (positionSecs, label) => {
    const { playback, playbackProgress } = get();
    const trackId = !playback.isAudition
      ? playback.currentTrack?.id?.trim() || null
      : null;
    if (!isBookmarkableTrackId(trackId)) {
      get().pushToast({
        tone: 'warning',
        title: '仅本地曲目支持乐段书签',
      });
      return null;
    }

    const reportedDur =
      (playbackProgress.durationSecs > 0 ? playbackProgress.durationSecs : 0) ||
      playback.durationSecs ||
      0;
    const effectiveDuration = resolveEffectiveTrackDuration(
      playback.currentTrack,
      reportedDur,
      playback.isAudition,
    );
    const strictCue = isVirtualCueTrack(playback.currentTrack);
    const rawPos = Number.isFinite(positionSecs) && positionSecs >= 0 ? positionSecs : 0;
    const clampedPos = clampTrackSeekPosition(rawPos, effectiveDuration, strictCue);
    const roundedPos = Math.round(clampedPos * 100) / 100;
    const cleanLabel = (label ?? '').trim().slice(0, 64);

    if (!isTauriRuntime()) return null;

    try {
      const saved = await tauriApi.trackBookmarkUpsert({
        trackId,
        positionSecs: roundedPos,
        label: cleanLabel || null,
      });
      set((s) => {
        const filtered = s.currentTrackBookmarks.filter(
          (bm) => bm.id !== saved.id && bm.trackId === trackId,
        );
        return {
          currentTrackBookmarks: sortTrackBookmarks([...filtered, saved]),
        };
      });
      lastBookmarksTrackId = trackId;
      const tsLabel = formatBookmarkTimestamp(saved.positionSecs);
      get().pushToast({
        tone: 'success',
        title: saved.label
          ? `已添加书签 ${tsLabel} · ${saved.label}`
          : `已添加书签 ${tsLabel}`,
      });
      return saved;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '保存书签失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  deleteTrackBookmark: async (bookmarkId) => {
    const trimmed = (bookmarkId || '').trim();
    if (!trimmed || !isTauriRuntime()) return;
    try {
      await tauriApi.trackBookmarkDelete(trimmed);
      set((s) => ({
        currentTrackBookmarks: s.currentTrackBookmarks.filter((bm) => bm.id !== trimmed),
      }));
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '删除书签失败',
        description: parseIpcError(err).message,
      });
    }
  },

  clearAbPassageLoop: () => {
    stopAbPassageLoopTimer();
    lastAbLoopSeekAt = 0;
    const current = get().abPassageLoop;
    if (
      current.mode === 'off' &&
      current.trackId === null &&
      current.pointASecs === null &&
      current.pointBSecs === null
    ) {
      return;
    }
    set({ abPassageLoop: DEFAULT_AB_PASSAGE_LOOP });
  },

  cycleAbPassageLoop: () => {
    const { playback, playbackProgress, abPassageLoop } = get();
    const trackId = !playback.isAudition
      ? playback.currentTrack?.id?.trim() || null
      : null;
    if (!trackId) return;

    const hasLiveProgress =
      playbackProgress.positionSecs > 0 ||
      playbackProgress.durationSecs > 0 ||
      playbackProgress.isPlaying;
    const rawPos = hasLiveProgress
      ? playbackProgress.positionSecs
      : playback.positionSecs || 0;
    const reportedDur =
      (hasLiveProgress && playbackProgress.durationSecs > 0
        ? playbackProgress.durationSecs
        : 0) ||
      playback.durationSecs ||
      0;
    const effectiveDuration = resolveEffectiveTrackDuration(
      playback.currentTrack,
      reportedDur,
      playback.isAudition,
    );
    const strictCue = isVirtualCueTrack(playback.currentTrack);
    const clampedPos = clampTrackSeekPosition(
      Number.isFinite(rawPos) && rawPos > 0 ? rawPos : 0,
      effectiveDuration,
      strictCue,
    );
    const pos = Math.round(clampedPos * 100) / 100;

    if (abPassageLoop.mode === 'looping' && abPassageLoop.trackId === trackId) {
      get().clearAbPassageLoop();
      return;
    }

    if (
      abPassageLoop.mode === 'pointA' &&
      abPassageLoop.trackId === trackId &&
      abPassageLoop.pointASecs !== null
    ) {
      const pointA = abPassageLoop.pointASecs;
      if (pos >= pointA + 0.5) {
        set({
          abPassageLoop: {
            mode: 'looping',
            trackId,
            pointASecs: pointA,
            pointBSecs: pos,
          },
        });
        syncAbPassageLoopTimer(get);
        return;
      }
      if (pos <= pointA - 0.5) {
        set({
          abPassageLoop: {
            mode: 'looping',
            trackId,
            pointASecs: pos,
            pointBSecs: pointA,
          },
        });
        lastAbLoopSeekAt = Date.now();
        void get().seekPlayer(pos);
        syncAbPassageLoopTimer(get);
        return;
      }
      get().pushToast({
        tone: 'info',
        title: 'B 点需与 A 点间隔至少 0.5 秒',
      });
      return;
    }

    stopAbPassageLoopTimer();
    lastAbLoopSeekAt = 0;
    set({
      abPassageLoop: {
        mode: 'pointA',
        trackId,
        pointASecs: pos,
        pointBSecs: null,
      },
    });
  },

  saveQueueAsPlaylist: async (name) => {
    const trimmed = name.trim();
    if (!trimmed) return null;

    const queue = get().playback.queue;
    if (queue.length === 0) {
      get().pushToast({
        tone: 'warning',
        title: '播放队列为空',
      });
      return null;
    }

    const seen = new Set<string>();
    const localTrackIds: string[] = [];
    let skippedDapCount = 0;

    for (const track of queue) {
      if (!track?.id) continue;
      if (track.id.startsWith('dap::') || track.id.startsWith('optical::')) {
        skippedDapCount += 1;
        continue;
      }
      if (seen.has(track.id)) continue;
      seen.add(track.id);
      localTrackIds.push(track.id);
    }

    if (localTrackIds.length === 0) {
      get().pushToast({
        tone: 'warning',
        title: '队列中无本地曲目',
        description:
          skippedDapCount > 0
            ? '请先将播放器曲目导入本地曲库'
            : undefined,
      });
      return null;
    }

    try {
      const created = await tauriApi.libraryCreatePlaylist(trimmed);
      const addedCount = await tauriApi.libraryBatchAddToPlaylist(created.id, localTrackIds);
      await get().refreshPlaylists();
      get().pushToast({
        tone: 'success',
        title: `已存为歌单「${created.name}」`,
        description:
          skippedDapCount > 0
            ? `保存 ${addedCount} 首，略过 ${skippedDapCount} 首播放器曲目`
            : `共保存 ${addedCount} 首曲目`,
      });
      return { ...created, trackCount: addedCount };
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '存为歌单失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setGracefulStopMode: async (mode, waitTrackEnd) => {
    const prevMode = (get().playback.gracefulStopMode || 'off') as string;
    const prevWait = get().playback.gracefulStopWaitTrackEnd ?? true;
    try {
      const rawPlayback = await tauriApi.playerSetGracefulStop(mode, waitTrackEnd);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set);
      const resolved = (playback.gracefulStopMode || mode) as string;
      const resolvedWait =
        playback.gracefulStopWaitTrackEnd ?? waitTrackEnd ?? prevWait;
      if (
        resolved === prevMode &&
        waitTrackEnd !== undefined &&
        resolvedWait !== prevWait
      ) {
        get().pushToast({
          tone: 'info',
          title: resolvedWait ? '到点后等待当前曲播完' : '到点后立即停止播放',
        });
        return;
      }
      const labelMap: Record<string, string> = {
        off: '已关闭定时停止',
        afterTrack: '播完当前曲后停止',
        afterAlbum: '播完本张专辑后停止',
        timer15: '已设 15 分钟定时停止',
        timer30: '已设 30 分钟定时停止',
        timer60: '已设 60 分钟定时停止',
        timer90: '已设 90 分钟定时停止',
      };
      get().pushToast({
        tone: resolved === 'off' ? 'info' : 'success',
        title: labelMap[resolved] || '定时停止已更新',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '设置定时停止失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setRamPreloadMaxMb: async (maxMb) => {
    try {
      const rawPlayback = await tauriApi.playerSetRamPreload(maxMb);
      const normalized =
        maxMb <= 0 ? 0 : maxMb <= 256 ? 256 : maxMb <= 512 ? 512 : 1024;
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: { ...s.settings, ramPreloadMaxMb: normalized },
      }));
      await get().updateSettings({ ramPreloadMaxMb: normalized }, { silent: true });
      get().pushToast({
        tone: normalized === 0 ? 'info' : 'success',
        title:
          normalized === 0
            ? '已关闭内存播放预载'
            : `已开启内存播放预载（上限 ${normalized} MB）`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '设置内存播放预载失败',
        description: parseIpcError(err).message,
      });
    }
  },

  probeDacCapabilities: async (deviceId) => {
    if (!isTauriRuntime()) return null;
    const seq = ++dacCapsRequestSeq;
    set({ dacCapabilitiesLoading: true });
    try {
      const caps = await tauriApi.playerProbeDacCapabilities(deviceId ?? null);
      if (dacCapsRequestSeq !== seq) return caps;
      set({ dacCapabilities: caps, dacCapabilitiesLoading: false });
      return caps;
    } catch (err) {
      if (dacCapsRequestSeq === seq) {
        set({ dacCapabilitiesLoading: false });
      }
      get().pushToast({
        tone: 'error',
        title: '检测设备采样率失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setChannelGuardEnabled: async (enabled) => {
    try {
      const rawPlayback = await tauriApi.playerSetChannelGuard(enabled);
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: { ...s.settings, channelGuardEnabled: enabled },
      }));
      await get().updateSettings({ channelGuardEnabled: enabled }, { silent: true });
      get().pushToast({
        tone: enabled ? 'success' : 'info',
        title: enabled ? '已开启多声道折混保护' : '已关闭多声道折混保护',
        description: enabled
          ? '双声道设备播放多声道时自动折混为立体声'
          : '直接输出原始声道布局',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新多声道折混设置失败',
        description: parseIpcError(err).message,
      });
    }
  },

  setReleaseExclusiveOnPause: async (enabled) => {
    try {
      const rawPlayback = await tauriApi.playerSetReleaseExclusiveOnPause(enabled);
      applyIncomingPlaybackState(rawPlayback, get, set, (s) => ({
        settings: { ...s.settings, releaseExclusiveOnPause: enabled },
      }));
      get().pushToast({
        tone: enabled ? 'success' : 'info',
        title: enabled
          ? '已开启暂停自动释放独占锁'
          : '已关闭暂停自动释放独占锁',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新独占锁设置失败',
        description: parseIpcError(err).message,
      });
    }
  },

  adoptSystemDefaultAudioDevice: async () => {
    await get().setAudioDevice('auto');
    get().pushToast({
      tone: 'success',
      title: '输出设备已设为系统默认',
    });
  },

  // --- Physical Optical Drive Transport Actions ---
  refreshOpticalStatus: async (forceReprobe = false) => {
    if (!isTauriRuntime()) {
      return get().opticalSnapshot;
    }
    if (forceReprobe) {
      set({ opticalLoading: true });
    }
    try {
      const snapshot = await tauriApi.opticalGetStatus(forceReprobe);
      get().handleOpticalStatusChanged(snapshot);
      return snapshot;
    } catch (err) {
      set({ opticalLoading: false });
      if (forceReprobe) {
        get().pushToast({
          tone: 'error',
          title: '读取光驱状态失败',
          description: parseIpcError(err).message,
        });
      }
      return null;
    }
  },

  selectOpticalDrive: async (driveLetter) => {
    set({ opticalLoading: true });
    try {
      const snapshot = await tauriApi.opticalSelectDrive(driveLetter);
      get().handleOpticalStatusChanged(snapshot);
      return snapshot;
    } catch (err) {
      set({ opticalLoading: false });
      get().pushToast({
        tone: 'error',
        title: '切换光驱设备失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  ejectOpticalDisc: async (driveLetter) => {
    const wasPlayingOptical = Boolean(
      !get().playback.isAudition &&
        get().playback.currentTrack?.id.startsWith('optical::'),
    );
    try {
      const snapshot = await tauriApi.opticalEjectDisc(driveLetter ?? null);
      lastAnnouncedOpticalDiscId = null;
      set({
        opticalSnapshot: snapshot,
        opticalLoading: false,
        opticalRipProgress: null,
      });
      if (wasPlayingOptical) {
        void get().refreshPlayerState();
      }
      get().pushToast({
        tone: 'info',
        title: '已弹出光驱碟仓',
      });
      return snapshot;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '弹出光驱碟片失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  playOpticalDisc: async (startTrackNo) => {
    get().clearAbPassageLoop();
    try {
      const tracks = await tauriApi.opticalGetPlayableTracks(null);
      if (!tracks || tracks.length === 0) {
        get().pushToast({
          tone: 'warning',
          title: '当前光盘未检出可播放音轨',
        });
        return;
      }
      const matchedIdx =
        typeof startTrackNo === 'number' && startTrackNo > 0
          ? tracks.findIndex((track) => track.trackNo === startTrackNo)
          : 0;
      const startIndex = matchedIdx >= 0 ? matchedIdx : 0;
      const rawPlayback = await tauriApi.playerPlayTracks(tracks, startIndex);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
        cloudStreamQueue: null,
      });
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '光盘播放失败',
        description: parseIpcError(err).message,
      });
    }
  },

  playOpticalTracks: async (trackNumbers, mode = 'replace') => {
    if (!trackNumbers || trackNumbers.length === 0) return;
    try {
      const tracks = await tauriApi.opticalGetPlayableTracks(trackNumbers);
      if (!tracks || tracks.length === 0) {
        get().pushToast({
          tone: 'warning',
          title: '未找到所选光盘音轨',
        });
        return;
      }

      if (mode === 'replace') {
        get().clearAbPassageLoop();
        const rawPlayback = await tauriApi.playerPlayTracks(tracks, 0);
        const playback = applyIncomingPlaybackState(rawPlayback, get, set, {
          cloudStreamQueue: null,
        });
        syncWaveformForPlayback(playback, get, set);
        syncBookmarksAndAbLoopForPlayback(playback, get, set);
        return;
      }

      if (mode === 'next') {
        const rawPlayback = await tauriApi.playerQueueNext(undefined, tracks);
        const playback = applyIncomingPlaybackState(rawPlayback, get, set, (_s, merged) =>
          merged.isAudition ? {} : { cloudStreamQueue: null },
        );
        syncWaveformForPlayback(playback, get, set);
        syncBookmarksAndAbLoopForPlayback(playback, get, set);
        get().pushToast({
          tone: 'success',
          title: '已加入下一首播放',
          description:
            tracks.length > 1 ? `共 ${tracks.length} 首光盘音轨` : tracks[0]?.title,
        });
        return;
      }

      const rawPlayback = await tauriApi.playerQueueAppend(undefined, tracks);
      const playback = applyIncomingPlaybackState(rawPlayback, get, set, (_s, merged) =>
        merged.isAudition ? {} : { cloudStreamQueue: null },
      );
      syncWaveformForPlayback(playback, get, set);
      syncBookmarksAndAbLoopForPlayback(playback, get, set);
      get().pushToast({
        tone: 'success',
        title: '已追加至播放队列',
        description:
          tracks.length > 1 ? `共 ${tracks.length} 首光盘音轨` : tracks[0]?.title,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '播放或排入光盘音轨失败',
        description: parseIpcError(err).message,
      });
    }
  },

  updateOpticalDiscMeta: async (req) => {
    try {
      const snapshot = await tauriApi.opticalUpdateDiscMeta(req);
      set((s) => ({
        opticalSnapshot: snapshot,
        playback: syncOpticalSnapshotIntoPlayback(snapshot, s.playback),
      }));
      get().pushToast({
        tone: 'success',
        title: '碟片信息已保存',
        description: `${snapshot.artist || '未知艺人'} - ${snapshot.albumTitle}`,
      });
      return snapshot;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '保存碟片信息失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  refreshOpticalCoverOnline: async () => {
    try {
      const snapshot = await tauriApi.opticalRefreshOnlineCover(true);
      set((s) => ({
        opticalSnapshot: snapshot,
        playback: syncOpticalSnapshotIntoPlayback(snapshot, s.playback),
      }));
      const namedTracks = (snapshot.tracks || []).filter(
        (t) => !/^track\s*0*\d+$/i.test((t.title || '').trim()),
      ).length;
      if (namedTracks > 0 || snapshot.coverPath) {
        const parts: string[] = [];
        if (namedTracks > 0) {
          parts.push(`更新 ${namedTracks}/${snapshot.tracks.length} 首曲目`);
        }
        if (snapshot.coverPath) {
          parts.push('已更新封面');
        }
        get().pushToast({
          tone: 'success',
          title: `已匹配《${snapshot.albumTitle || '光盘'}》`,
          description: parts.join(' · '),
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '未找到匹配的光盘信息',
          description: '可手动编辑碟片信息或更换封面',
        });
      }
      return snapshot;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '匹配光盘信息失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setOpticalDiscCoverUrl: async (discId, imageUrl) => {
    try {
      const snapshot = await tauriApi.opticalSetCoverUrl(discId, imageUrl);
      set((s) => ({
        opticalSnapshot: snapshot,
        playback: syncOpticalSnapshotIntoPlayback(snapshot, s.playback),
      }));
      get().pushToast({
        tone: 'success',
        title: '光盘高清封面已更新',
      });
      return snapshot;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '应用在线光盘封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setOpticalDiscCoverFile: async (discId, filePath) => {
    try {
      const snapshot = await tauriApi.opticalSetCoverFile(discId, filePath);
      set((s) => ({
        opticalSnapshot: snapshot,
        playback: syncOpticalSnapshotIntoPlayback(snapshot, s.playback),
      }));
      get().pushToast({
        tone: 'success',
        title: '已从本地图片更新光盘封面',
      });
      return snapshot;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '设置本地光盘封面失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  openOpticalRipModal: (trackNumbers) => {
    set({
      opticalRipModalOpen: true,
      opticalRipPreselectedTracks:
        trackNumbers && trackNumbers.length > 0 ? [...trackNumbers] : null,
    });
  },

  closeOpticalRipModal: () => {
    set({
      opticalRipModalOpen: false,
      opticalRipPreselectedTracks: null,
    });
  },

  startOpticalRip: async (req) => {
    try {
      const res = await tauriApi.opticalStartRip(req);
      set((s) => ({
        opticalRipProgress: null,
        opticalSnapshot: { ...s.opticalSnapshot, ripping: false },
      }));

      if (!res.cancelled && res.tracksRipped > 0) {
        await get().refreshLibrary();
        if (get().allLocalTracks.length > 0) {
          void get().refreshAllLocalTracks();
        }
        get().pushToast({
          tone: 'success',
          title: '光盘抓轨完成',
          description: `已导入 ${res.tracksRipped} 首曲目（${formatBytes(res.bytesWritten)}）`,
        });

        if (req.syncToDap && res.importedAlbumId && get().dapSnapshot.device?.connected) {
          void get().syncAlbumToDap(res.importedAlbumId);
        }
      } else if (res.cancelled && res.tracksRipped > 0) {
        void get().refreshLibrary();
      }

      return res;
    } catch (err) {
      set((s) => ({
        opticalRipProgress: null,
        opticalSnapshot: { ...s.opticalSnapshot, ripping: false },
      }));
      if (!get().opticalRipModalOpen) {
        get().pushToast({
          tone: 'error',
          title: '光盘抓轨失败',
          description: parseIpcError(err).message,
        });
      }
      throw err;
    }
  },

  cancelOpticalRip: async () => {
    set((s) => ({
      opticalRipProgress: s.opticalRipProgress
        ? {
            ...s.opticalRipProgress,
            cancelled: true,
            message: '正在停止光驱抓轨...',
          }
        : null,
    }));
    return await tauriApi.opticalCancelRip();
  },

  handleOpticalStatusChanged: (snapshot) => {
    set((s) => ({
      opticalSnapshot: snapshot,
      opticalLoading: snapshot.state === 'loading',
      playback: syncOpticalSnapshotIntoPlayback(snapshot, s.playback),
    }));

    if (snapshot.state === 'empty' || snapshot.state === 'noDrive') {
      lastAnnouncedOpticalDiscId = null;
      return;
    }

    if (
      (snapshot.state === 'audioCd' || snapshot.state === 'dataDisc') &&
      snapshot.discId &&
      snapshot.discId !== lastAnnouncedOpticalDiscId
    ) {
      lastAnnouncedOpticalDiscId = snapshot.discId;
      const albumTitle =
        snapshot.albumTitle?.trim() ||
        (snapshot.state === 'dataDisc' ? 'Hi-Res 数据光盘' : 'Audio CD');
      const autoAction = get().settings.opticalAutoAction ?? 'notify';

      if (autoAction === 'play') {
        get().pushToast({
          tone: 'success',
          title: `已识别《${albumTitle}》，开始播放`,
        });
        void get().playOpticalDisc();
      } else if (autoAction === 'open') {
        set({ activeWorkspace: 'optical' });
        get().pushToast({
          tone: 'info',
          title: `已识别光盘《${albumTitle}》(${snapshot.trackCount} 首)`,
        });
      } else if (get().activeWorkspace !== 'optical') {
        get().pushToast({
          tone: 'info',
          title: `已识别光盘《${albumTitle}》`,
          description: `${snapshot.artist || '未知艺人'} · ${snapshot.trackCount} 首 · ${
            snapshot.formatBadge ||
            (snapshot.state === 'audioCd' ? 'CD-DA 16bit/44.1kHz' : 'Hi-Res 数据光盘')
          }`,
          actions: [
            {
              label: '整碟播放',
              primary: true,
              onClick: () => void get().playOpticalDisc(),
            },
            {
              label: '打开光驱',
              onClick: () => get().setWorkspace('optical'),
            },
          ],
        });
      }
    }
  },

  handleOpticalRipProgress: (ev) => {
    if (opticalRipProgressClearTimer !== null) {
      window.clearTimeout(opticalRipProgressClearTimer);
      opticalRipProgressClearTimer = null;
    }
    if (ev.running) {
      set((s) => ({
        opticalRipProgress: ev,
        opticalSnapshot: { ...s.opticalSnapshot, ripping: true },
      }));
      return;
    }
    set((s) => ({
      opticalRipProgress: null,
      opticalSnapshot: { ...s.opticalSnapshot, ripping: false },
    }));
  },

  setAbCompareSlot: async (slot, trackId) => {
    try {
      const abCompare = await tauriApi.abCompareSetSlot(slot, trackId);
      set({ abCompare });
      const chosen = slot === 'A' ? abCompare.slotA : abCompare.slotB;
      const bothReady = Boolean(abCompare.slotA && abCompare.slotB);
      const label = chosen
        ? [chosen.track?.title, chosen.specBadge].filter(Boolean).join(' · ')
        : undefined;
      get().pushToast({
        tone: 'success',
        title: `已设为对比 ${slot} 版`,
        description: bothReady
          ? `${label ? `${label} · ` : ''}按 Alt+B 切换 A/B 版本`
          : label
            ? `${label} · 请再选择另一对比版本`
            : '请再选择另一对比版本',
      });
      return abCompare;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `设置对比 ${slot} 版失败`,
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  switchAbCompare: async (targetSlot) => {
    try {
      const abCompare = await tauriApi.abCompareSwitch(targetSlot ?? null);
      set({ abCompare });
      const isBlindMasked = abCompare.blindMode && !abCompare.blindRevealed;
      if (isBlindMasked) {
        get().pushToast({
          tone: 'info',
          title: `已切换至盲听通道 ${abCompare.displayChannel}`,
          description: '版本与规格已隐藏，时间轴保持同步',
        });
      } else {
        const activeSlot =
          abCompare.currentSlot.toUpperCase() === 'B' ? abCompare.slotB : abCompare.slotA;
        const summary = activeSlot
          ? [activeSlot.editionLabel || activeSlot.track?.title, activeSlot.specBadge]
              .filter(Boolean)
              .join(' · ')
          : undefined;
        get().pushToast({
          tone: 'info',
          title: `已切换至 ${abCompare.currentSlot} 版`,
          description: summary,
        });
      }
      return abCompare;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: 'A/B 切换失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  setAbCompareBlindMode: async (blind, reveal = false) => {
    try {
      const abCompare = await tauriApi.abCompareSetBlindMode(blind, reveal);
      set({ abCompare });
      if (blind && reveal) {
        const mapping = abCompare.blindSwapped ? 'X = B 版 · Y = A 版' : 'X = A 版 · Y = B 版';
        get().pushToast({
          tone: 'success',
          title: '已揭晓盲听对比结果',
          description: mapping,
        });
      } else if (blind) {
        get().pushToast({
          tone: 'info',
          title: '已开启盲听对比',
          description: '已隐藏版本与音频规格',
        });
      } else {
        get().pushToast({
          tone: 'info',
          title: '已退出盲听对比',
        });
      }
      return abCompare;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换盲听模式失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  startAbxCompare: async (targetTrials) => {
    try {
      const abCompare = await tauriApi.abCompareStartAbx(targetTrials ?? null);
      set({ abCompare });
      get().pushToast({
        tone: 'info',
        title: `已开启盲听 ABX（${abCompare.abxTargetTrials} 轮）`,
        description: '试听 A / B / X 后判定 X 对应通道',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '启动盲听 ABX 失败',
        description: parseIpcError(err).message,
      });
    }
  },

  listenAbxCompare: async (target) => {
    try {
      const abCompare = await tauriApi.abCompareListenAbx(target);
      set({ abCompare });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: `切换试听 ${target} 失败`,
        description: parseIpcError(err).message,
      });
    }
  },

  submitAbxGuess: async (guess) => {
    try {
      const abCompare = await tauriApi.abCompareSubmitAbxGuess(guess);
      set({ abCompare });
      if (abCompare.abxCompleted) {
        const pStr =
          abCompare.abxPValue != null && Number.isFinite(abCompare.abxPValue)
            ? `p = ${abCompare.abxPValue < 0.001 ? abCompare.abxPValue.toFixed(4) : abCompare.abxPValue.toFixed(3)}`
            : '';
        get().pushToast({
          tone: 'success',
          title: `ABX 完成：命中 ${abCompare.abxCorrectCount} / ${abCompare.abxCompletedTrials}`,
          description:
            [pStr, abCompare.abxVerdictLabel].filter(Boolean).join(' · ') || undefined,
        });
      }
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '提交 ABX 判定失败',
        description: parseIpcError(err).message,
      });
    }
  },

  clearAbCompare: async () => {
    try {
      const abCompare = await tauriApi.abCompareClear();
      set({ abCompare });
      get().pushToast({
        tone: 'info',
        title: '已退出 A/B 对比',
      });
    } catch (err) {
      set({ abCompare: DEFAULT_AB_COMPARE });
      get().pushToast({
        tone: 'error',
        title: '退出 A/B 对比失败',
        description: parseIpcError(err).message,
      });
    }
  },

  openCueSplitModal: async (cuePath) => {
    const trimmed = (cuePath || '').trim();
    if (!trimmed) return;
    const seq = ++cuePreviewRequestSeq;
    set({
      cueSplitModalOpen: true,
      cueSplitLoading: true,
      cueSplitPreview: null,
      cueSplitProgress: null,
    });
    try {
      const preview = await tauriApi.cuePreviewSplit(trimmed);
      if (cuePreviewRequestSeq !== seq) return;
      set({
        cueSplitPreview: preview,
        cueSplitLoading: false,
      });
    } catch (err) {
      if (cuePreviewRequestSeq !== seq) return;
      set({
        cueSplitPreview: null,
        cueSplitLoading: false,
      });
      get().pushToast({
        tone: 'error',
        title: '解析 CUE 分轨预览失败',
        description: parseIpcError(err).message,
      });
    }
  },

  closeCueSplitModal: () => {
    if (get().cueSplitRunning) return;
    cuePreviewRequestSeq += 1;
    set({
      cueSplitModalOpen: false,
      cueSplitPreview: null,
      cueSplitLoading: false,
      cueSplitProgress: null,
    });
  },

  executeCueSplit: async (outputDir, autoImport = true) => {
    const { cueSplitPreview, cueSplitRunning } = get();
    if (!cueSplitPreview || cueSplitRunning) return null;

    const totalTracks = cueSplitPreview.tracks.length;
    set({
      cueSplitRunning: true,
      cueSplitProgress: {
        running: true,
        cuePath: cueSplitPreview.cuePath,
        currentTrack: '',
        tracksDone: 0,
        tracksTotal: totalTracks,
        progress: 0,
        cancelled: false,
        message: '正在分轨写入 WAV...',
      },
    });

    try {
      const result = await tauriApi.cueExecuteSplit(
        cueSplitPreview.cuePath,
        outputDir ?? null,
        autoImport,
      );
      set({
        cueSplitRunning: false,
        cueSplitProgress: null,
      });

      if (result.cancelled) {
        get().pushToast({
          tone: 'warning',
          title: '已停止 CUE 分轨',
          description:
            result.tracksSplit > 0
              ? `已完成 ${result.tracksSplit} 首分轨`
              : undefined,
        });
        return result;
      }

      set({
        cueSplitModalOpen: false,
        cueSplitPreview: null,
      });

      if (autoImport) {
        await get().refreshLibrary();
        if (get().allLocalTracks.length > 0) {
          void get().refreshAllLocalTracks();
        }
      }

      get().pushToast({
        tone: 'success',
        title: 'CUE 分轨完成',
        description: `已生成 ${result.tracksSplit} 首 WAV（${formatBytes(result.bytesWritten)}）`,
      });
      return result;
    } catch (err) {
      set({
        cueSplitRunning: false,
        cueSplitProgress: null,
      });
      get().pushToast({
        tone: 'error',
        title: 'CUE 分轨失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  cancelCueSplit: async () => {
    set((s) => ({
      cueSplitProgress: s.cueSplitProgress
        ? { ...s.cueSplitProgress, cancelled: true, message: '正在停止并清理临时文件...' }
        : null,
    }));
    try {
      await tauriApi.cueCancelSplit();
    } catch {
      // ignore
    }
  },

  handleCueSplitProgress: (ev) => {
    set({
      cueSplitProgress: ev.running ? ev : null,
      ...(ev.running ? { cueSplitRunning: true } : {}),
    });
  },

  extractSacdIsoToDsf: async (isoPath, outputDir, trackNumbers) => {
    const trimmed = (isoPath || '').trim();
    if (!trimmed) return null;
    if (get().sacdExportProgress?.running) {
      get().pushToast({
        tone: 'warning',
        title: '已有 SACD 提取任务正在运行',
      });
      return null;
    }

    set({
      sacdExportProgress: {
        running: true,
        isoPath: trimmed,
        currentTrack: '',
        tracksDone: 0,
        tracksTotal: 0,
        progress: 0,
        cancelled: false,
        message: '正在读取 SACD ISO 音轨目录...',
      },
    });

    try {
      const result = await tauriApi.sacdExtractDsf(
        trimmed,
        outputDir ?? null,
        trackNumbers ?? null,
      );
      set({ sacdExportProgress: null });

      if (result.cancelled) {
        get().pushToast({
          tone: 'warning',
          title: '已取消 SACD 提取',
          description:
            result.tracksExported > 0
              ? `已保留 ${result.tracksExported} 首已提取文件`
              : undefined,
        });
        return result;
      }

      void get().refreshLibrary();
      get().pushToast({
        tone: 'success',
        title: 'SACD 提取完成',
        description: `已提取 ${result.tracksExported} 首 DSF（${formatBytes(result.bytesWritten)}）`,
      });
      return result;
    } catch (err) {
      set({ sacdExportProgress: null });
      get().pushToast({
        tone: 'error',
        title: 'SACD 提取失败',
        description: parseIpcError(err).message,
      });
      return null;
    }
  },

  cancelSacdExtract: async () => {
    set((s) => ({
      sacdExportProgress: s.sacdExportProgress
        ? { ...s.sacdExportProgress, cancelled: true, message: '正在停止 SACD 提取...' }
        : null,
    }));
    try {
      await tauriApi.sacdCancelExtract();
    } catch {
      // ignore
    }
  },

  handleSacdExportProgress: (ev) => {
    set({ sacdExportProgress: ev.running ? ev : null });
  },

  enqueueCatalogBatch: async (albumIds, syncToDap = false) => {
    const uniqueIds = Array.from(
      new Set(albumIds.map((id) => (id || '').trim()).filter((id) => id.length > 0)),
    );
    if (uniqueIds.length === 0) return null;
    if (get().catalogBatchProgress?.running) return null;

    const { baiduAuth } = get();
    const baiduReady =
      baiduAuth.configured && baiduAuth.oauthConnected && baiduAuth.webSessionReady;
    if (!baiduReady) {
      get().pushToast({
        tone: 'warning',
        title: '请先连接百度网盘',
        description: '授权后即可批量下载专辑',
      });
      set({ baiduWizardModalOpen: true });
      return null;
    }

    set({
      catalogBatchProgress: {
        running: true,
        done: 0,
        total: uniqueIds.length,
        enqueued: 0,
        currentTitle: '',
        message: '正在解析专辑网盘链接...',
      },
    });

    try {
      const result = await tauriApi.catalogEnqueueBatch(uniqueIds, null, syncToDap);
      set({ catalogBatchProgress: null });
      await get().refreshTasks();

      const parts: string[] = [];
      parts.push(`入队 ${result.enqueuedCount} 张`);
      if (result.skippedCount > 0) parts.push(`略过 ${result.skippedCount} 张`);
      if (result.failedAlbums.length > 0) parts.push(`失败 ${result.failedAlbums.length} 张`);

      get().pushToast({
        tone: result.enqueuedCount > 0 ? 'success' : 'warning',
        title:
          result.enqueuedCount > 0 ? '已批量加入下载队列' : '未新增下载任务',
        description: parts.join(' · '),
      });
      return result;
    } catch (err) {
      set({ catalogBatchProgress: null });
      const parsed = parseIpcError(err);
      if (parsed.isSiteAuthRequired) {
        set({ catalogNeedsLogin: true, loginModalOpen: true });
      } else if (parsed.isBaiduLoginRequired) {
        set({ baiduWizardModalOpen: true });
      }
      get().pushToast({
        tone: 'error',
        title: '批量下载失败',
        description: parsed.message,
      });
      return null;
    }
  },

  handleCatalogBatchProgress: (ev) => {
    set({ catalogBatchProgress: ev.running ? ev : null });
  },

  setMiniMode: async (mini) => {
    if (!isTauriRuntime()) {
      set({ miniMode: mini });
      return;
    }
    try {
      const applied = await tauriApi.windowSetMiniMode(mini);
      set({
        miniMode: applied,
        ...(applied
          ? {
              queueDrawerOpen: false,
              nowPlayingOpen: false,
              commandPaletteOpen: false,
            }
          : {}),
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '切换迷你模式失败',
        description: parseIpcError(err).message,
      });
    }
  },

  refreshSettings: async () => {
    try {
      const settings = await tauriApi.settingsGet();
      set({ settings: { ...DEFAULT_SETTINGS, ...settings }, settingsLoaded: true });
    } catch {
      set({ settingsLoaded: true });
    }
  },

  saveSettings: async (next, opts) => {
    try {
      const saved = await tauriApi.settingsSave(next);
      set({ settings: { ...DEFAULT_SETTINGS, ...saved } });
      if (!opts?.silent) {
        get().pushToast({
          tone: 'success',
          title: '设置已保存',
        });
      }
      return true;
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '保存设置失败',
        description: parseIpcError(err).message,
      });
      return false;
    }
  },

  updateSettings: async (patch, opts) => {
    const merged: AppSettings = { ...get().settings, ...patch };
    return await get().saveSettings(merged, opts);
  },

  setMediaKeysEnabled: async (enabled) => {
    try {
      const applied = await tauriApi.systemSetMediaKeys(enabled);
      set((s) => ({
        settings: { ...s.settings, mediaKeysEnabled: applied },
      }));
      get().pushToast({
        tone: 'success',
        title: applied ? '已开启全局媒体键' : '已关闭全局媒体键',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '更新媒体键设置失败',
        description: parseIpcError(err).message,
      });
    }
  },

  exportBackupBundle: async () => {
    try {
      const destPath = await pickSaveBackupPath();
      if (!destPath) return;
      const bytesWritten = await tauriApi.backupExportBundle(destPath);
      get().pushToast({
        tone: 'success',
        title: '配置与歌单备份已导出',
        description: `已保存 ${formatBytes(bytesWritten)} · ${destPath}`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导出备份失败',
        description: parseIpcError(err).message,
      });
    }
  },

  importBackupBundle: async () => {
    try {
      const srcPath = await pickOpenBackupFile();
      if (!srcPath) return;
      const summary = await tauriApi.backupImportBundle(srcPath);
      const reloadOps: Promise<unknown>[] = [
        get().refreshSettings(),
        get().refreshLibrary(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
      ];
      if (get().allLocalTracks.length > 0) {
        reloadOps.push(get().refreshAllLocalTracks());
      }
      await Promise.allSettled(reloadOps);

      const parts: string[] = [];
      if (summary.settingsRestored) parts.push('偏好设置已恢复');
      if (summary.restoredFavorites > 0) parts.push(`恢复 ${summary.restoredFavorites} 项收藏`);
      if (summary.restoredPlaylists > 0) parts.push(`恢复 ${summary.restoredPlaylists} 个歌单`);
      if (summary.restoredTracksLinked > 0) {
        parts.push(`关联 ${summary.restoredTracksLinked} 首曲目`);
      }

      get().pushToast({
        tone: 'success',
        title: '备份已恢复',
        description: parts.join(' · ') || '备份配置已应用',
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导入备份失败',
        description: parseIpcError(err).message,
      });
    }
  },

  exportJournalSnapshot: async () => {
    if (!isTauriRuntime()) return;
    try {
      const selected = await saveDialog({
        title: '导出典藏日志快照',
        defaultPath: 'hiresdesk-journal.hiressnap.json',
        filters: [{ name: 'HiResDesk 典藏快照', extensions: ['json'] }],
      });
      if (typeof selected !== 'string' || !selected.trim()) return;
      const res = await tauriApi.journalExportSnapshot(selected);
      const totalFavs = (res.favoriteAlbums || 0) + (res.favoriteTracks || 0);
      const parts = [
        `收藏 ${totalFavs}`,
        `歌单 ${res.playlists || 0}`,
        `播放记录 ${res.playStatEntries || 0}`,
      ];
      if ((res.lyricOffsets || 0) > 0) {
        parts.push(`歌词偏移 ${res.lyricOffsets}`);
      }
      get().pushToast({
        tone: 'success',
        title: '典藏快照已导出',
        description: `${parts.join(' · ')} · ${formatBytes(res.bytesWritten)}`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导出典藏快照失败',
        description: parseIpcError(err).message,
      });
    }
  },

  importJournalSnapshot: async () => {
    if (!isTauriRuntime()) return;
    try {
      const selected = await openDialog({
        directory: false,
        multiple: false,
        title: '导入典藏日志快照',
        filters: [{ name: 'HiResDesk 典藏快照', extensions: ['json'] }],
      });
      if (typeof selected !== 'string' || !selected.trim()) return;
      const s = await tauriApi.journalImportSnapshot(selected);
      const reloadOps: Promise<unknown>[] = [
        get().refreshLibrary(),
        get().refreshPlayHistory(),
        get().refreshFavoriteTracks(),
        get().refreshPlaylists(),
      ];
      if (get().allLocalTracks.length > 0) {
        reloadOps.push(get().refreshAllLocalTracks());
      }
      await Promise.allSettled(reloadOps);

      const addedFavs = (s.addedFavoriteAlbums || 0) + (s.addedFavoriteTracks || 0);
      const mergedPlaylists = s.mergedPlaylists || 0;
      const mergedPlaylistTracks = s.mergedPlaylistTracks || 0;
      const updatedPlays =
        (s.updatedAlbumPlayStats || 0) + (s.updatedTrackPlayStats || 0);
      const updatedOffsets = s.updatedLyricOffsets || 0;
      const playlistSegment =
        mergedPlaylists > 0
          ? `歌单 +${mergedPlaylists}`
          : mergedPlaylistTracks > 0
            ? `歌单曲目 +${mergedPlaylistTracks}`
            : '歌单 +0';
      const titleParts = [
        `收藏 +${addedFavs}`,
        playlistSegment,
        `播放记录 +${updatedPlays}`,
      ];
      if (updatedOffsets > 0) {
        titleParts.push(`歌词偏移 +${updatedOffsets}`);
      }

      get().pushToast({
        tone: 'success',
        title: `典藏快照已合并：${titleParts.join(' · ')}`,
      });
    } catch (err) {
      get().pushToast({
        tone: 'error',
        title: '导入典藏快照失败',
        description: parseIpcError(err).message,
      });
    }
  },
}));
