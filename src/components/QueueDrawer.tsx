import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  CheckSquare,
  ChevronDown,
  ChevronUp,
  Disc3,
  Eraser,
  Filter,
  Layers,
  ListPlus,
  ListStart,
  Loader2,
  LocateFixed,
  Play,
  Plus,
  Radio,
  Timer,
  Trash2,
  X,
} from 'lucide-react';
import type { CloudStreamQueueItem, LocalTrack } from '../types/ipc';
import {
  formatAudioSpec,
  formatBitrate,
  formatBytes,
  formatDuration,
  parseIpcError,
  resolveCoverSrc,
  tauriApi,
} from '../api/tauri';
import {
  TOP_MODAL_SELECTOR,
  formatGracefulStopLabel,
  resolveEffectiveTrackDuration,
} from '../utils/audioFormat';
import { useBatchSelection } from '../utils/useBatchSelection';
import { useAppStore } from '../store/useAppStore';
import { VirtualList } from './VirtualList';

const QUEUE_ROW_HEIGHT = 58;

type GracefulStopOptionMode = 'off' | 'afterTrack' | 'afterAlbum' | 'timer30' | 'timer60';

const GRACEFUL_STOP_OPTIONS: readonly { mode: GracefulStopOptionMode; label: string }[] = [
  { mode: 'off', label: '关闭' },
  { mode: 'afterTrack', label: '本曲后' },
  { mode: 'afterAlbum', label: '本专后' },
  { mode: 'timer30', label: '30分' },
  { mode: 'timer60', label: '60分' },
];

interface IndexedQueueEntry {
  idx: number;
  track: LocalTrack;
}

export interface ClockDomainStats {
  upcomingSwitches: number;
  switchesAfterGrouping: number;
  canImproveOrGroup: boolean;
}

export function classifyClockDomain(track: LocalTrack): [number, number] {
  const sr =
    typeof track.sampleRate === 'number' &&
    Number.isFinite(track.sampleRate) &&
    track.sampleRate > 0
      ? Math.trunc(track.sampleRate)
      : 0;
  const fmtUpper = (track.format || '').trim().toUpperCase();
  const isDsd =
    track.bitDepth === 1 ||
    sr >= 2_800_000 ||
    fmtUpper.includes('DSD') ||
    fmtUpper.includes('SACD') ||
    fmtUpper.includes('DSF') ||
    fmtUpper.includes('DFF');

  if (isDsd) {
    return [2, Math.max(sr, 2_822_400)];
  }
  if (sr > 0 && sr % 44_100 === 0) {
    return [0, sr];
  }
  if (sr > 0 && sr % 48_000 === 0) {
    return [1, sr];
  }
  return [3, sr];
}

export function countUpcomingClockSwitches(
  queue: LocalTrack[],
  activeIndex: number,
): number {
  if (queue.length <= 1) return 0;
  const clampedActive = Math.max(0, Math.min(activeIndex, queue.length - 1));
  let switches = 0;
  let prevIsDsd: boolean | null = null;
  let prevRate = 0;

  for (let i = clampedActive; i < queue.length; i += 1) {
    const [domain, rate] = classifyClockDomain(queue[i]);
    if (domain === 3 && rate === 0) continue;
    const isDsd = domain === 2;
    if (prevIsDsd !== null && (isDsd !== prevIsDsd || rate !== prevRate)) {
      switches += 1;
    }
    prevIsDsd = isDsd;
    prevRate = rate;
  }
  return switches;
}

export function computeClockDomainStats(
  queue: LocalTrack[],
  activeIndex: number,
): ClockDomainStats {
  if (queue.length <= 1) {
    return {
      upcomingSwitches: 0,
      switchesAfterGrouping: 0,
      canImproveOrGroup: false,
    };
  }
  const clampedActive = Math.max(0, Math.min(activeIndex, queue.length - 1));
  const upcomingSwitches = countUpcomingClockSwitches(queue, clampedActive);
  if (clampedActive + 1 >= queue.length) {
    return {
      upcomingSwitches,
      switchesAfterGrouping: upcomingSwitches,
      canImproveOrGroup: false,
    };
  }

  const tail = queue.slice(clampedActive + 1);
  const sortedTail = [...tail].sort((a, b) => {
    const [domainA, rateA] = classifyClockDomain(a);
    const [domainB, rateB] = classifyClockDomain(b);
    if (domainA !== domainB) return domainA - domainB;
    return rateA - rateB;
  });

  let movedSlots = 0;
  for (let i = 0; i < tail.length; i += 1) {
    if (sortedTail[i].id !== tail[i].id) {
      movedSlots += 1;
    }
  }

  const groupedQueue = [...queue.slice(0, clampedActive + 1), ...sortedTail];
  const switchesAfterGrouping = countUpcomingClockSwitches(
    groupedQueue,
    clampedActive,
  );
  const canImproveOrGroup =
    switchesAfterGrouping < upcomingSwitches || movedSlots > 0;

  return {
    upcomingSwitches,
    switchesAfterGrouping,
    canImproveOrGroup,
  };
}

interface QueueCoverThumbProps {
  src: string | null;
}

const QueueCoverThumb = React.memo<QueueCoverThumbProps>(({ src }) => {
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setFailed(false);
  }, [src]);

  return (
    <div className="w-8 h-8 rounded bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0 flex items-center justify-center">
      {src && !failed ? (
        <img
          src={src}
          alt=""
          loading="lazy"
          decoding="async"
          onError={() => setFailed(true)}
          className="w-full h-full object-cover"
        />
      ) : (
        <Disc3 className="w-4 h-4 text-[#636978]" />
      )}
    </div>
  );
});
QueueCoverThumb.displayName = 'QueueCoverThumb';

const QueueDrawerContent: React.FC = () => {
  // STRICT REDLINE #2: Strictly atomic store selectors only (never whole `s.playback` or `s.playbackProgress`)
  const setQueueDrawerOpen = useAppStore((s) => s.setQueueDrawerOpen);
  const queue = useAppStore((s) => s.playback.queue);
  const queueIndex = useAppStore((s) => s.playback.queueIndex);
  const currentTrack = useAppStore((s) => s.playback.currentTrack);
  const isPlaying = useAppStore((s) => s.playback.isPlaying);
  const isAudition = useAppStore((s) => s.playback.isAudition);
  const auditionTrack = useAppStore((s) => s.playback.auditionTrack);
  const gracefulStopMode = useAppStore((s) => s.playback.gracefulStopMode);
  const gracefulStopTargetAt = useAppStore((s) => s.playback.gracefulStopTargetAt);
  const gracefulStopWaitTrackEnd = useAppStore(
    (s) => s.playback.gracefulStopWaitTrackEnd,
  );
  const cloudStreamQueue = useAppStore((s) => s.cloudStreamQueue);
  const cloudStreamLoadingFsId = useAppStore((s) => s.cloudStreamLoadingFsId);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const playlists = useAppStore((s) => s.playlists);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const dapDeviceName = useAppStore((s) => s.dapSnapshot.device?.name);
  const playTrack = useAppStore((s) => s.playTrack);
  const playCloudTrack = useAppStore((s) => s.playCloudTrack);
  const moveQueueItem = useAppStore((s) => s.moveQueueItem);
  const removeQueueIndex = useAppStore((s) => s.removeQueueIndex);
  const removeQueueIndices = useAppStore((s) => s.removeQueueIndices);
  const promoteQueueIndices = useAppStore((s) => s.promoteQueueIndices);
  const deduplicateQueue = useAppStore((s) => s.deduplicateQueue);
  const clearPlayedQueue = useAppStore((s) => s.clearPlayedQueue);
  const groupQueueByClockDomain = useAppStore((s) => s.groupQueueByClockDomain);
  const clearPlaybackQueue = useAppStore((s) => s.clearPlaybackQueue);
  const saveQueueAsPlaylist = useAppStore((s) => s.saveQueueAsPlaylist);
  const batchAddTracksToPlaylist = useAppStore((s) => s.batchAddTracksToPlaylist);
  const refreshPlaylists = useAppStore((s) => s.refreshPlaylists);
  const setGracefulStopMode = useAppStore((s) => s.setGracefulStopMode);
  const pushToast = useAppStore((s) => s.pushToast);

  const [saveFormOpen, setSaveFormOpen] = useState(false);
  const [playlistName, setPlaylistName] = useState('');
  const [savingPlaylist, setSavingPlaylist] = useState(false);
  const [updatingStopMode, setUpdatingStopMode] = useState(false);
  const [timerTick, setTimerTick] = useState(0);

  // v4.0 Queue Hygiene & Multi-Select State
  const [batchMode, setBatchMode] = useState(false);
  const [hygieneBusy, setHygieneBusy] = useState(false);
  const [clockGroupingBusy, setClockGroupingBusy] = useState(false);
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchPlaylistOpen, setBatchPlaylistOpen] = useState(false);
  const [batchPlaylistMode, setBatchPlaylistMode] = useState<'existing' | 'new'>('existing');
  const [selectedPlaylistId, setSelectedPlaylistId] = useState('');
  const [newBatchPlaylistName, setNewBatchPlaylistName] = useState('');
  const [addingToPlaylist, setAddingToPlaylist] = useState(false);

  const listWrapperRef = useRef<HTMLDivElement | null>(null);
  const saveInputRef = useRef<HTMLInputElement | null>(null);
  const batchNewPlaylistInputRef = useRef<HTMLInputElement | null>(null);
  const scrollPositionRef = useRef<number>(0);
  const [restoreScrollToken, setRestoreScrollToken] = useState(0);
  const hasAutoScrolledRef = useRef(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const dapPlayerName = dapDeviceName || '播放器';
  const isCloudStream = Boolean(isAudition && auditionTrack?.isCloudStream);
  const hasCloudQueue = Boolean(
    isCloudStream && cloudStreamQueue && cloudStreamQueue.items.length > 0,
  );
  const displayQueueCount = hasCloudQueue
    ? (cloudStreamQueue?.items.length ?? 0)
    : queue.length;

  // Unambiguous slot-indexed selection entries so duplicate track IDs remain 100% distinct
  const indexedQueueEntries = useMemo<IndexedQueueEntry[]>(
    () => (hasCloudQueue ? [] : queue.map((track, idx) => ({ idx, track }))),
    [hasCloudQueue, queue],
  );

  const getQueueSlotKey = useCallback((entry: IndexedQueueEntry) => String(entry.idx), []);

  const {
    selectedIds,
    selectedSet,
    selectedCount,
    allVisibleSelected,
    toggleItem,
    selectAllVisible,
    clearSelection,
  } = useBatchSelection({
    items: indexedQueueEntries,
    getId: getQueueSlotKey,
    enabled: !hasCloudQueue,
  });

  // Reset selection cleanly whenever queue.length changes after an action
  const prevQueueLengthRef = useRef<number>(queue.length);
  useEffect(() => {
    if (prevQueueLengthRef.current !== queue.length) {
      prevQueueLengthRef.current = queue.length;
      clearSelection();
      setBatchPlaylistOpen(false);
    }
  }, [queue.length, clearSelection]);

  // Exit batch mode & reset inline forms if switching to cloud queue or queue empties
  useEffect(() => {
    if (hasCloudQueue || queue.length === 0) {
      setBatchMode(false);
      setBatchPlaylistOpen(false);
      clearSelection();
    }
  }, [hasCloudQueue, queue.length, clearSelection]);

  useEffect(() => {
    if (selectedCount === 0 && batchPlaylistOpen) {
      setBatchPlaylistOpen(false);
    }
  }, [selectedCount, batchPlaylistOpen]);

  // Detect duplicate tracks in local/DAP queue in O(N)
  const { hasDuplicateTracks, duplicateTrackCount } = useMemo(() => {
    if (hasCloudQueue || queue.length <= 1) {
      return { hasDuplicateTracks: false, duplicateTrackCount: 0 };
    }
    const seen = new Set<string>();
    let duplicates = 0;
    for (const track of queue) {
      if (seen.has(track.id)) {
        duplicates += 1;
      } else {
        seen.add(track.id);
      }
    }
    return {
      hasDuplicateTracks: duplicates > 0,
      duplicateTrackCount: duplicates,
    };
  }, [hasCloudQueue, queue]);

  // Sorted numeric queue indices for selected slots
  const selectedNumericIndices = useMemo(() => {
    if (selectedIds.length === 0 || hasCloudQueue) return [];
    const nums: number[] = [];
    for (const raw of selectedIds) {
      const parsed = Number(raw);
      if (Number.isInteger(parsed) && parsed >= 0 && parsed < queue.length) {
        nums.push(parsed);
      }
    }
    nums.sort((a, b) => a - b);
    return nums;
  }, [selectedIds, hasCloudQueue, queue.length]);

  // Extract deduplicated non-DAP local track IDs in ascending queue slot order for batch playlist addition
  const { selectedLocalTrackIds, selectedDapCount } = useMemo(() => {
    if (selectedNumericIndices.length === 0) {
      return { selectedLocalTrackIds: [] as string[], selectedDapCount: 0 };
    }
    const localIds: string[] = [];
    const seen = new Set<string>();
    let dapCount = 0;
    for (const slotIdx of selectedNumericIndices) {
      const track = queue[slotIdx];
      if (!track?.id) continue;
      if (track.id.startsWith('dap::')) {
        dapCount += 1;
        continue;
      }
      if (!seen.has(track.id)) {
        seen.add(track.id);
        localIds.push(track.id);
      }
    }
    return { selectedLocalTrackIds: localIds, selectedDapCount: dapCount };
  }, [selectedNumericIndices, queue]);

  // Keep selectedPlaylistId synchronized with available playlists
  useEffect(() => {
    if (playlists.length === 0) {
      if (selectedPlaylistId !== '') {
        setSelectedPlaylistId('');
      }
      if (batchPlaylistOpen && batchPlaylistMode === 'existing') {
        setBatchPlaylistMode('new');
      }
      return;
    }
    if (!selectedPlaylistId || !playlists.some((pl) => pl.id === selectedPlaylistId)) {
      setSelectedPlaylistId(playlists[0].id);
    }
  }, [playlists, selectedPlaylistId, batchPlaylistOpen, batchPlaylistMode]);

  useEffect(() => {
    if (!batchPlaylistOpen || batchPlaylistMode !== 'new') return;
    const rafId = window.requestAnimationFrame(() => {
      batchNewPlaylistInputRef.current?.focus();
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [batchPlaylistOpen, batchPlaylistMode]);

  const activeStopMode = gracefulStopMode || 'off';
  const isTimedStopActive =
    activeStopMode === 'timer15' ||
    activeStopMode === 'timer30' ||
    activeStopMode === 'timer60' ||
    activeStopMode === 'timer90';

  // Keep countdown badge fresh every second while a timed graceful-stop mode is active and drawer is open
  useEffect(() => {
    if (!isTimedStopActive || !gracefulStopTargetAt) return;
    const id = window.setInterval(() => {
      setTimerTick((n) => (n + 1) % 1_000_000);
    }, 1000);
    return () => window.clearInterval(id);
  }, [isTimedStopActive, gracefulStopTargetAt]);

  const gracefulStopLabel = useMemo(() => {
    void timerTick;
    return formatGracefulStopLabel(
      gracefulStopMode,
      gracefulStopTargetAt,
      gracefulStopWaitTrackEnd,
    );
  }, [gracefulStopMode, gracefulStopTargetAt, gracefulStopWaitTrackEnd, timerTick]);

  // Close inline save-playlist form if switching to cloud stream or queue empties
  useEffect(() => {
    if (hasCloudQueue || isCloudStream || queue.length === 0) {
      setSaveFormOpen(false);
    }
  }, [hasCloudQueue, isCloudStream, queue.length]);

  // Focus playlist input whenever inline form opens
  useEffect(() => {
    if (!saveFormOpen) return;
    const rafId = window.requestAnimationFrame(() => {
      saveInputRef.current?.focus();
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [saveFormOpen]);

  // Layered Escape handling: yield to higher-z modals, then inline pickers -> selection -> batch mode -> close drawer
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      const s = useAppStore.getState();
      const hasHigherModal = Boolean(
        s.opticalRipModalOpen ||
          s.cueSplitModalOpen ||
          s.purityModalOpen ||
          s.editionDiffModalOpen ||
          s.repackageModalOpen ||
          s.tagFilenameModalOpen ||
          s.batchPurityModalOpen ||
          s.duplicateEditionsModalOpen ||
          s.coverRematchModalOpen ||
          s.commandPaletteOpen ||
          s.passwordPromptTask ||
          s.loginModalOpen ||
          s.baiduWizardModalOpen ||
          s.detailOpen ||
          document.querySelector(TOP_MODAL_SELECTOR),
      );
      if (hasHigherModal) return;
      e.preventDefault();
      e.stopPropagation();
      if (batchPlaylistOpen) {
        setBatchPlaylistOpen(false);
        return;
      }
      if (saveFormOpen) {
        setSaveFormOpen(false);
        return;
      }
      if (selectedCount > 0) {
        clearSelection();
        return;
      }
      if (batchMode) {
        setBatchMode(false);
        return;
      }
      setQueueDrawerOpen(false);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    batchPlaylistOpen,
    saveFormOpen,
    selectedCount,
    batchMode,
    clearSelection,
    setQueueDrawerOpen,
  ]);

  // Unified album cover lookup map for both local and portable player (`dap::*`) tracks
  const albumCoverLookup = useMemo(() => {
    const map = new Map<
      string,
      { coverPath: string | null; coverThumbPath: string | null; coverUpdatedAt?: number }
    >();
    for (const album of localAlbums) {
      map.set(album.id, {
        coverPath: album.coverPath,
        coverThumbPath: album.coverThumbPath ?? null,
        coverUpdatedAt: album.coverUpdatedAt,
      });
    }
    for (const dapAlbum of dapAlbums) {
      const entry = {
        coverPath: dapAlbum.coverPath ?? null,
        coverThumbPath: dapAlbum.coverThumbPath ?? null,
        coverUpdatedAt: dapAlbum.coverUpdatedAt,
      };
      map.set(dapAlbum.id, entry);
      if (!dapAlbum.id.startsWith('dap::')) {
        map.set(`dap::${dapAlbum.id}`, entry);
      }
    }
    return map;
  }, [localAlbums, dapAlbums]);

  const cloudCoverSrc = useMemo(
    () => (hasCloudQueue ? resolveCoverSrc(cloudStreamQueue?.coverUrl) : null),
    [hasCloudQueue, cloudStreamQueue?.coverUrl],
  );

  // Resolve active index in O(1) fast path for 6,888+ track queues
  const activeCloudIndex = useMemo(() => {
    if (!hasCloudQueue || !cloudStreamQueue) return -1;
    if (auditionTrack?.fsId != null) {
      const idx = cloudStreamQueue.items.findIndex(
        (item) => item.fsId === auditionTrack.fsId,
      );
      if (idx >= 0) return idx;
    }
    if (
      cloudStreamQueue.currentIndex >= 0 &&
      cloudStreamQueue.currentIndex < cloudStreamQueue.items.length
    ) {
      return cloudStreamQueue.currentIndex;
    }
    return -1;
  }, [hasCloudQueue, cloudStreamQueue, auditionTrack?.fsId]);

  const activeLocalIndex = useMemo(() => {
    if (isCloudStream || isAudition || queue.length === 0) return -1;
    if (queueIndex >= 0 && queueIndex < queue.length) {
      if (!currentTrack || queue[queueIndex]?.id === currentTrack.id) {
        return queueIndex;
      }
    }
    if (currentTrack) {
      const matched = queue.findIndex((t) => t.id === currentTrack.id);
      if (matched >= 0) return matched;
    }
    return queueIndex >= 0 && queueIndex < queue.length ? queueIndex : -1;
  }, [isCloudStream, isAudition, queue, queueIndex, currentTrack]);

  const activeIndex = hasCloudQueue ? activeCloudIndex : activeLocalIndex;
  const effectiveLocalQueueIndex =
    activeLocalIndex >= 0
      ? activeLocalIndex
      : queueIndex >= 0 && queueIndex < queue.length
        ? queueIndex
        : -1;

  const playedBeforeCount = Math.max(0, effectiveLocalQueueIndex);

  const showClockDomainStrip = !hasCloudQueue && queue.length > 1;

  const clockDomainStats = useMemo<ClockDomainStats>(() => {
    if (!showClockDomainStrip) {
      return {
        upcomingSwitches: 0,
        switchesAfterGrouping: 0,
        canImproveOrGroup: false,
      };
    }
    const clampedIdx = effectiveLocalQueueIndex >= 0 ? effectiveLocalQueueIndex : 0;
    return computeClockDomainStats(queue, clampedIdx);
  }, [showClockDomainStrip, queue, effectiveLocalQueueIndex]);

  const canPromoteSelected = useMemo(() => {
    if (selectedNumericIndices.length === 0 || queue.length <= 1) return false;
    const clampedActive = effectiveLocalQueueIndex >= 0 ? effectiveLocalQueueIndex : 0;
    return selectedNumericIndices.some((idx) => idx !== clampedActive);
  }, [selectedNumericIndices, queue.length, effectiveLocalQueueIndex]);

  const scrollToIndex = useCallback((targetIndex: number, totalCount: number) => {
    if (targetIndex < 0 || totalCount <= 0) return;
    const measuredHeight = listWrapperRef.current?.clientHeight || 400;
    const totalHeight = totalCount * QUEUE_ROW_HEIGHT;
    const maxScroll = Math.max(0, totalHeight - measuredHeight);
    const centeredTop =
      targetIndex * QUEUE_ROW_HEIGHT -
      Math.max(0, (measuredHeight - QUEUE_ROW_HEIGHT) / 2);
    const clampedTop = Math.max(0, Math.min(maxScroll, Math.round(centeredTop)));
    scrollPositionRef.current = clampedTop;
    setRestoreScrollToken((prev) => prev + 1);
  }, []);

  // Auto-scroll cleanly to the currently active track once when drawer opens
  useEffect(() => {
    if (hasAutoScrolledRef.current) return;
    if (activeIndex < 0 || displayQueueCount <= 0) return;
    hasAutoScrolledRef.current = true;
    const rafId = window.requestAnimationFrame(() => {
      scrollToIndex(activeIndex, displayQueueCount);
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [activeIndex, displayQueueCount, scrollToIndex]);

  const handleLocateCurrent = useCallback(() => {
    if (activeIndex < 0 || displayQueueCount <= 0) return;
    scrollToIndex(activeIndex, displayQueueCount);
  }, [activeIndex, displayQueueCount, scrollToIndex]);

  const handleToggleBatchMode = useCallback(() => {
    setBatchMode((prev) => {
      const next = !prev;
      if (!next) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
      return next;
    });
  }, [clearSelection]);

  const handleClearPlayed = useCallback(async () => {
    if (effectiveLocalQueueIndex <= 0 || hygieneBusy) return;
    setHygieneBusy(true);
    try {
      await clearPlayedQueue();
      if (mountedRef.current) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setHygieneBusy(false);
      }
    }
  }, [effectiveLocalQueueIndex, hygieneBusy, clearPlayedQueue, clearSelection]);

  const handleDeduplicate = useCallback(async () => {
    if (!hasDuplicateTracks || hygieneBusy) return;
    setHygieneBusy(true);
    try {
      await deduplicateQueue();
      if (mountedRef.current) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setHygieneBusy(false);
      }
    }
  }, [hasDuplicateTracks, hygieneBusy, deduplicateQueue, clearSelection]);

  const handleGroupClockDomain = useCallback(async () => {
    if (
      hygieneBusy ||
      clockDomainStats.upcomingSwitches <= 0 ||
      !clockDomainStats.canImproveOrGroup
    ) {
      return;
    }
    setHygieneBusy(true);
    setClockGroupingBusy(true);
    try {
      await groupQueueByClockDomain();
      if (mountedRef.current) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setHygieneBusy(false);
        setClockGroupingBusy(false);
      }
    }
  }, [
    hygieneBusy,
    clockDomainStats.upcomingSwitches,
    clockDomainStats.canImproveOrGroup,
    groupQueueByClockDomain,
    clearSelection,
  ]);

  const handleBatchPromoteNext = useCallback(async () => {
    if (batchBusy || !canPromoteSelected || selectedNumericIndices.length === 0) return;
    setBatchBusy(true);
    try {
      await promoteQueueIndices(selectedNumericIndices);
      if (mountedRef.current) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setBatchBusy(false);
      }
    }
  }, [
    batchBusy,
    canPromoteSelected,
    selectedNumericIndices,
    promoteQueueIndices,
    clearSelection,
  ]);

  const handleBatchRemove = useCallback(async () => {
    if (batchBusy || selectedNumericIndices.length === 0) return;
    setBatchBusy(true);
    try {
      await removeQueueIndices(selectedNumericIndices);
      if (mountedRef.current) {
        clearSelection();
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setBatchBusy(false);
      }
    }
  }, [batchBusy, selectedNumericIndices, removeQueueIndices, clearSelection]);

  const handleToggleBatchPlaylistPicker = useCallback(() => {
    if (selectedLocalTrackIds.length === 0) return;
    setBatchPlaylistOpen((prev) => {
      const next = !prev;
      if (next) {
        void refreshPlaylists();
        setBatchPlaylistMode(playlists.length > 0 ? 'existing' : 'new');
        if (playlists.length > 0 && !playlists.some((p) => p.id === selectedPlaylistId)) {
          setSelectedPlaylistId(playlists[0].id);
        }
      }
      return next;
    });
  }, [selectedLocalTrackIds.length, refreshPlaylists, playlists, selectedPlaylistId]);

  const handleBatchAddToExistingPlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedPlaylistId || selectedLocalTrackIds.length === 0 || addingToPlaylist) {
      return;
    }
    setAddingToPlaylist(true);
    try {
      await batchAddTracksToPlaylist(selectedPlaylistId, selectedLocalTrackIds);
      if (mountedRef.current) {
        setBatchPlaylistOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setAddingToPlaylist(false);
      }
    }
  };

  const handleBatchCreateAndAddPlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = newBatchPlaylistName.trim();
    if (!trimmed || selectedLocalTrackIds.length === 0 || addingToPlaylist) {
      return;
    }
    setAddingToPlaylist(true);
    try {
      const created = await tauriApi.libraryCreatePlaylist(trimmed);
      await batchAddTracksToPlaylist(created.id, selectedLocalTrackIds);
      await refreshPlaylists();
      if (mountedRef.current) {
        setNewBatchPlaylistName('');
        setSelectedPlaylistId(created.id);
        setBatchPlaylistMode('existing');
        setBatchPlaylistOpen(false);
      }
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '新建歌单失败',
        description: parseIpcError(err).message,
      });
    } finally {
      if (mountedRef.current) {
        setAddingToPlaylist(false);
      }
    }
  };

  const handleSaveAsPlaylist = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = playlistName.trim();
    if (!trimmed || savingPlaylist) return;
    setSavingPlaylist(true);
    try {
      await saveQueueAsPlaylist(trimmed);
      if (mountedRef.current) {
        setPlaylistName('');
        setSaveFormOpen(false);
      }
    } finally {
      if (mountedRef.current) {
        setSavingPlaylist(false);
      }
    }
  };

  const handleSelectStopMode = async (mode: GracefulStopOptionMode) => {
    if (updatingStopMode) return;
    setUpdatingStopMode(true);
    try {
      await setGracefulStopMode(mode);
    } finally {
      if (mountedRef.current) {
        setUpdatingStopMode(false);
      }
    }
  };

  const handlePlayLocalTrack = useCallback(
    (track: LocalTrack) => {
      // DAP tracks jump in-place inside active queue in O(N); local tracks preserve custom queue order
      if (track.id.startsWith('dap::')) {
        void playTrack(track.id);
      } else {
        void playTrack(
          track.id,
          queue.map((q) => q.id),
        );
      }
    },
    [playTrack, queue],
  );

  const indexColWidthClass =
    displayQueueCount >= 1000 ? 'w-8' : displayQueueCount >= 100 ? 'w-6' : 'w-5';

  const showHygieneHeaderStrip = !hasCloudQueue && queue.length > 0;
  const showBatchFooterBar = !hasCloudQueue && selectedCount > 0;

  // Complete literal Tailwind max-height classes so VirtualList always measures cleanly and footers never clip
  const listMaxHeightClass = !showHygieneHeaderStrip
    ? 'flex-initial min-h-[120px] overflow-y-auto overscroll-contain max-h-[calc(72vh-144px)]'
    : showClockDomainStrip
      ? showBatchFooterBar && batchPlaylistOpen && saveFormOpen
        ? 'flex-initial min-h-[112px] overflow-y-auto overscroll-contain max-h-[calc(72vh-418px)]'
        : showBatchFooterBar && (batchPlaylistOpen || saveFormOpen)
          ? 'flex-initial min-h-[112px] overflow-y-auto overscroll-contain max-h-[calc(72vh-374px)]'
          : showBatchFooterBar
            ? 'flex-initial min-h-[116px] overflow-y-auto overscroll-contain max-h-[calc(72vh-296px)]'
            : saveFormOpen
              ? 'flex-initial min-h-[116px] overflow-y-auto overscroll-contain max-h-[calc(72vh-260px)]'
              : 'flex-initial min-h-[116px] overflow-y-auto overscroll-contain max-h-[calc(72vh-216px)]'
      : showBatchFooterBar && batchPlaylistOpen && saveFormOpen
        ? 'flex-initial min-h-[116px] overflow-y-auto overscroll-contain max-h-[calc(72vh-384px)]'
        : showBatchFooterBar && (batchPlaylistOpen || saveFormOpen)
          ? 'flex-initial min-h-[116px] overflow-y-auto overscroll-contain max-h-[calc(72vh-340px)]'
          : showBatchFooterBar
            ? 'flex-initial min-h-[120px] overflow-y-auto overscroll-contain max-h-[calc(72vh-262px)]'
            : saveFormOpen
              ? 'flex-initial min-h-[120px] overflow-y-auto overscroll-contain max-h-[calc(72vh-226px)]'
              : 'flex-initial min-h-[120px] overflow-y-auto overscroll-contain max-h-[calc(72vh-182px)]';

  const getLocalTrackKey = useCallback(
    (track: LocalTrack, idx: number) => `${track.id}-${idx}`,
    [],
  );

  const getCloudItemKey = useCallback(
    (item: CloudStreamQueueItem, idx: number) => `${item.fsId}-${idx}`,
    [],
  );

  const renderCloudRow = useCallback(
    (item: CloudStreamQueueItem, idx: number) => {
      if (!cloudStreamQueue) return null;
      const isCurrent =
        auditionTrack?.fsId === item.fsId || idx === activeCloudIndex;
      const isItemLoading = cloudStreamLoadingFsId === item.fsId;
      const cloudArtistLabel =
        item.artist || cloudStreamQueue.artist || cloudStreamQueue.albumTitle;

      return (
        <button
          type="button"
          title={`${item.title}${cloudArtistLabel ? ` — ${cloudArtistLabel}` : ''}`}
          onClick={() =>
            void playCloudTrack({
              shareUrl: cloudStreamQueue.shareUrl,
              sharePwd: cloudStreamQueue.sharePwd ?? null,
              fsId: item.fsId,
              title: item.title,
              artist: item.artist || cloudStreamQueue.artist,
              albumTitle: cloudStreamQueue.albumTitle,
              coverUrl: cloudStreamQueue.coverUrl ?? null,
              queue: cloudStreamQueue.items,
            })
          }
          className={`w-full h-[58px] px-3.5 flex items-center gap-2.5 text-left border-b border-white/[0.04] transition-colors ${
            isCurrent
              ? 'bg-[#D4A853]/12 text-[#D4A853]'
              : 'hover:bg-white/[0.04] text-[#ECEEF2]'
          }`}
        >
          <span
            className={`${indexColWidthClass} text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0 flex items-center justify-end`}
          >
            {isItemLoading ? (
              <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
            ) : isCurrent && isPlaying ? (
              <Play className="w-3 h-3 fill-current text-[#D4A853]" />
            ) : (
              String(idx + 1).padStart(2, '0')
            )}
          </span>
          <QueueCoverThumb src={cloudCoverSrc} />
          <div className="min-w-0 flex-1">
            <p
              title={item.title}
              className={`text-[13px] font-medium truncate ${
                isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
              }`}
            >
              {item.title}
            </p>
            <p
              title={cloudArtistLabel}
              className="text-[11px] text-[#9BA1AE] truncate mt-0.5"
            >
              {cloudArtistLabel}
            </p>
          </div>
          {item.size > 0 && (
            <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
              {formatBytes(item.size)}
            </span>
          )}
        </button>
      );
    },
    [
      cloudStreamQueue,
      auditionTrack?.fsId,
      activeCloudIndex,
      cloudStreamLoadingFsId,
      playCloudTrack,
      indexColWidthClass,
      isPlaying,
      cloudCoverSrc,
    ],
  );

  const renderLocalRow = useCallback(
    (track: LocalTrack, idx: number) => {
      const slotKey = String(idx);
      const rowSelected = batchMode && selectedSet.has(slotKey);
      const isCurrent =
        !isAudition &&
        (idx === activeLocalIndex ||
          (activeLocalIndex < 0 && currentTrack?.id === track.id));
      const coverMeta = albumCoverLookup.get(track.albumId);
      const trackCover = resolveCoverSrc(
        track.coverThumbPath ||
          coverMeta?.coverThumbPath ||
          track.coverPath ||
          coverMeta?.coverPath ||
          null,
        coverMeta?.coverUpdatedAt,
      );
      const isDapTrack = track.id.startsWith('dap::');
      const trackSpec = formatAudioSpec(
        track.sampleRate,
        track.bitDepth,
        track.format,
      );
      const trackBitrate = formatBitrate(track.bitrateKbps);
      const showTrackBitrate =
        Boolean(trackBitrate) && !/(kbps|mbps)/i.test(trackSpec);
      const fullSpecLine = `${trackSpec}${showTrackBitrate ? ` · ${trackBitrate}` : ''}`;
      const effectiveDuration = resolveEffectiveTrackDuration(
        track,
        track.durationSecs,
        false,
      );

      const canMoveToNext =
        effectiveLocalQueueIndex >= 0 &&
        idx !== effectiveLocalQueueIndex &&
        idx !== effectiveLocalQueueIndex + 1;
      const moveNextTargetIdx =
        idx < effectiveLocalQueueIndex
          ? effectiveLocalQueueIndex
          : effectiveLocalQueueIndex + 1;
      const showMoveNextBtn =
        canMoveToNext &&
        moveNextTargetIdx >= 0 &&
        moveNextTargetIdx < queue.length &&
        moveNextTargetIdx !== idx;

      return (
        <div
          className={`group h-[58px] px-3 flex items-center gap-2 border-b border-white/[0.04] transition-colors ${
            batchMode ? 'select-none' : ''
          } ${
            isCurrent
              ? rowSelected
                ? 'bg-[#D4A853]/18 text-[#D4A853]'
                : 'bg-[#D4A853]/12 text-[#D4A853]'
              : rowSelected
                ? 'bg-[#D4A853]/[0.08] text-[#ECEEF2]'
                : 'hover:bg-white/[0.04] text-[#ECEEF2]'
          }`}
        >
          {batchMode && (
            <button
              type="button"
              role="checkbox"
              aria-checked={rowSelected}
              aria-label={`勾选第 ${idx + 1} 首 ${track.title}`}
              onClick={(e) => {
                e.stopPropagation();
                toggleItem(slotKey, idx, e.shiftKey);
              }}
              className={`w-4 h-4 rounded-[4px] border shrink-0 flex items-center justify-center transition-colors focus:outline-none ${
                rowSelected
                  ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                  : 'bg-[#0C0D10] border-white/[0.22] hover:border-[#D4A853]/65 text-transparent'
              }`}
            >
              <Check className="w-3 h-3 stroke-[2.75]" />
            </button>
          )}

          <button
            type="button"
            onClick={(e) => {
              if (batchMode) {
                toggleItem(slotKey, idx, e.shiftKey);
                return;
              }
              if (e.shiftKey || e.ctrlKey || e.metaKey) {
                setBatchMode(true);
                toggleItem(slotKey, idx, e.shiftKey);
                return;
              }
              handlePlayLocalTrack(track);
            }}
            onDoubleClick={
              batchMode ? () => handlePlayLocalTrack(track) : undefined
            }
            className="flex-1 min-w-0 h-full flex items-center gap-2.5 text-left focus:outline-none"
          >
            <span
              className={`${indexColWidthClass} text-right font-mono text-[11px] tabular-nums text-[#636978] shrink-0 flex items-center justify-end`}
            >
              {isCurrent && isPlaying ? (
                <Play className="w-3 h-3 fill-current text-[#D4A853]" />
              ) : (
                String(idx + 1).padStart(2, '0')
              )}
            </span>
            <QueueCoverThumb src={trackCover} />
            <div className="min-w-0 flex-1">
              <p
                title={track.title}
                className={`text-[13px] font-medium truncate ${
                  isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                }`}
              >
                {track.title}
              </p>
              <div className="flex items-center gap-1 mt-0.5 text-[11px] text-[#9BA1AE] min-w-0">
                <span title={track.artist} className="truncate min-w-0">
                  {track.artist}
                </span>
                {isDapTrack && (
                  <>
                    <span className="text-[#636978] shrink-0">·</span>
                    <span title={dapPlayerName} className="text-emerald-300 shrink-0">
                      播放器
                    </span>
                  </>
                )}
                {track.cuePath && (
                  <>
                    <span className="text-[#636978] shrink-0">·</span>
                    <span className="font-mono text-[#9BA1AE] shrink-0">
                      {track.cuePath.startsWith('sacd-iso://') ? 'SACD' : 'CUE'}
                    </span>
                  </>
                )}
              </div>
            </div>
          </button>

          {/* Right slot: clean unbordered mono spec & duration at rest; non-destructive queue controls on row hover/focus */}
          <div className="shrink-0 flex items-center justify-end">
            <div
              className={`text-right ${
                batchMode ? '' : 'group-hover:hidden group-focus-within:hidden'
              }`}
            >
              <span
                title={fullSpecLine}
                className="block max-w-[156px] truncate text-[11px] font-mono tabular-nums text-[#9BA1AE]"
              >
                {fullSpecLine}
              </span>
              <span className="block text-[11px] font-mono tabular-nums text-[#636978] mt-0.5">
                {formatDuration(effectiveDuration)}
              </span>
            </div>

            {!batchMode && (
              <div className="hidden group-hover:flex group-focus-within:flex items-center gap-0.5">
                {showMoveNextBtn && (
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      void moveQueueItem(idx, moveNextTargetIdx);
                    }}
                    title="移至下一首"
                    aria-label="移至下一首"
                    className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#D4A853] hover:bg-[#D4A853]/12 transition-colors"
                  >
                    <ListStart className="w-3.5 h-3.5" />
                  </button>
                )}
                <button
                  type="button"
                  disabled={idx === 0}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (idx > 0) void moveQueueItem(idx, idx - 1);
                  }}
                  title="上移"
                  aria-label="上移"
                  className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.08] disabled:opacity-25 disabled:pointer-events-none transition-colors"
                >
                  <ChevronUp className="w-3.5 h-3.5" />
                </button>
                <button
                  type="button"
                  disabled={idx >= queue.length - 1}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (idx < queue.length - 1) void moveQueueItem(idx, idx + 1);
                  }}
                  title="下移"
                  aria-label="下移"
                  className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.08] disabled:opacity-25 disabled:pointer-events-none transition-colors"
                >
                  <ChevronDown className="w-3.5 h-3.5" />
                </button>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    void removeQueueIndex(idx);
                  }}
                  title="移除"
                  aria-label="移除"
                  className="p-1.5 rounded-md text-[#9BA1AE] hover:text-rose-300 hover:bg-rose-500/12 transition-colors"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              </div>
            )}
          </div>
        </div>
      );
    },
    [
      batchMode,
      selectedSet,
      isAudition,
      activeLocalIndex,
      currentTrack?.id,
      albumCoverLookup,
      effectiveLocalQueueIndex,
      queue.length,
      toggleItem,
      handlePlayLocalTrack,
      indexColWidthClass,
      isPlaying,
      dapPlayerName,
      moveQueueItem,
      removeQueueIndex,
    ],
  );

  const emptyStateNode = (
    <div className="py-12 px-6 text-center">
      <Disc3 className="w-7 h-7 text-[#4B5160] mx-auto mb-2" />
      <p className="text-[13px] text-[#9BA1AE]">播放队列为空</p>
      <p className="text-[12px] text-[#636978] mt-1">
        在本地曲库或{dapPlayerName}中选择曲目开始播放
      </p>
    </div>
  );

  return (
    <>
      <div
        className="fixed inset-0 z-30 bg-black/25"
        onClick={() => setQueueDrawerOpen(false)}
      />

      <div
        role="dialog"
        aria-label={hasCloudQueue ? '云端播放队列' : '播放队列'}
        className="fixed right-4 bottom-[92px] z-40 w-[464px] max-w-[calc(100vw-16px)] max-h-[min(72vh,calc(100vh-108px))] flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] shadow-popover overflow-hidden"
      >
        {/* Header */}
        <div className="shrink-0 px-3.5 py-2.5 border-b border-white/[0.07] space-y-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <h3 className="text-[15px] font-medium text-[#ECEEF2] whitespace-nowrap">
                {hasCloudQueue ? '云端播放队列' : '播放队列'}
              </h3>
              <span className="text-[#636978] text-[12px]">·</span>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0 whitespace-nowrap">
                {displayQueueCount.toLocaleString()} 首
              </span>
            </div>

            <div className="flex items-center gap-1 shrink-0">
              {displayQueueCount > 0 && (
                <button
                  type="button"
                  disabled={activeIndex < 0}
                  onClick={handleLocateCurrent}
                  title="定位到当前播放曲目"
                  aria-label="定位当前"
                  className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  <LocateFixed className="w-3.5 h-3.5" />
                  <span>定位当前</span>
                </button>
              )}

              {!hasCloudQueue && queue.length > 0 && (
                <>
                  <button
                    type="button"
                    onClick={() => setSaveFormOpen((prev) => !prev)}
                    title="将当前队列保存为本地歌单"
                    aria-label="存为歌单"
                    aria-expanded={saveFormOpen}
                    className={`inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium transition-colors whitespace-nowrap ${
                      saveFormOpen
                        ? 'bg-[#D4A853]/14 text-[#D4A853] border border-[#D4A853]/30'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] border border-transparent'
                    }`}
                  >
                    <ListPlus className="w-3.5 h-3.5" />
                    <span>存为歌单</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => void clearPlaybackQueue()}
                    title="清空当前播放队列"
                    aria-label="清空"
                    className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium text-[#9BA1AE] hover:text-rose-300 hover:bg-rose-500/10 transition-colors whitespace-nowrap"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                    <span>清空</span>
                  </button>
                </>
              )}

              <button
                type="button"
                onClick={() => setQueueDrawerOpen(false)}
                className="p-1 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                aria-label="关闭播放队列"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
          </div>

          {/* 1-Click Queue Hygiene & Batch Multi-Select Strip (Local / DAP Queue) */}
          {showHygieneHeaderStrip && (
            <div className="pt-1.5 border-t border-white/[0.07] flex items-center justify-between gap-1.5">
              <div className="flex items-center gap-1.5 min-w-0">
                <button
                  type="button"
                  disabled={effectiveLocalQueueIndex <= 0 || hygieneBusy}
                  onClick={() => void handleClearPlayed()}
                  title={`移除当前播放曲目之前的 ${playedBeforeCount} 首已播记录`}
                  aria-label="清理已播"
                  className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium bg-[#161920] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  <Eraser className="w-3 h-3 shrink-0" />
                  <span>清理已播</span>
                  {effectiveLocalQueueIndex > 0 && (
                    <span className="font-mono tabular-nums text-[11px] text-[#D4A853]">
                      · {effectiveLocalQueueIndex}
                    </span>
                  )}
                </button>

                <button
                  type="button"
                  disabled={!hasDuplicateTracks || hygieneBusy}
                  onClick={() => void handleDeduplicate()}
                  title={
                    hasDuplicateTracks
                      ? `合并队列中 ${duplicateTrackCount} 首重复曲目`
                      : '当前队列无重复曲目'
                  }
                  aria-label="去重"
                  className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium bg-[#161920] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  <Filter className="w-3 h-3 shrink-0" />
                  <span>去重</span>
                  {hasDuplicateTracks && (
                    <span className="font-mono tabular-nums text-[11px] text-[#D4A853]">
                      · {duplicateTrackCount}
                    </span>
                  )}
                </button>
              </div>

              <div className="flex items-center gap-1.5 shrink-0">
                {batchMode && selectedCount === 0 && (
                  <button
                    type="button"
                    onClick={selectAllVisible}
                    className="px-2 py-1 rounded-md text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors whitespace-nowrap"
                  >
                    全选
                  </button>
                )}

                <button
                  type="button"
                  aria-pressed={batchMode}
                  onClick={handleToggleBatchMode}
                  title={
                    batchMode
                      ? '退出多选并清空勾选'
                      : '开启多选模式（支持 Shift+点击 区间连选）'
                  }
                  className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-medium border transition-colors whitespace-nowrap ${
                    batchMode
                      ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                      : 'bg-[#161920] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] border-white/[0.07]'
                  }`}
                >
                  <CheckSquare className="w-3 h-3 shrink-0" />
                  <span>多选</span>
                </button>
              </div>
            </div>
          )}

          {/* DAC Crystal Clock-Domain Status & Grouping Strip */}
          {showClockDomainStrip && (
            <div className="pt-1.5 border-t border-white/[0.07] flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 min-w-0">
                <Radio
                  className={`w-3 h-3 shrink-0 ${
                    clockDomainStats.upcomingSwitches === 0
                      ? 'text-emerald-400'
                      : 'text-[#D4A853]'
                  }`}
                />
                {clockDomainStats.upcomingSwitches === 0 ? (
                  <span className="text-[11px] font-mono tabular-nums text-emerald-300 whitespace-nowrap truncate">
                    同采样率零切换
                  </span>
                ) : (
                  <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap truncate">
                    预计时钟切换{' '}
                    <span className="text-[#D4A853] font-medium">
                      {clockDomainStats.upcomingSwitches}
                    </span>{' '}
                    次
                  </span>
                )}
              </div>

              <button
                type="button"
                disabled={
                  clockDomainStats.upcomingSwitches <= 0 ||
                  !clockDomainStats.canImproveOrGroup ||
                  hygieneBusy
                }
                onClick={() => void handleGroupClockDomain()}
                title={
                  clockDomainStats.upcomingSwitches === 0
                    ? '待播队列采样率与时钟域一致，无需归并'
                    : !clockDomainStats.canImproveOrGroup
                      ? '待播队列已按 DAC 晶振域有序分组'
                      : clockDomainStats.switchesAfterGrouping <
                          clockDomainStats.upcomingSwitches
                        ? `按 44.1k / 48k / DSD 晶振域归并待播队列（预计时钟切换 ${clockDomainStats.upcomingSwitches} → ${clockDomainStats.switchesAfterGrouping} 次，不中断当前播放）`
                        : '按 44.1k / 48k / DSD 晶振域归并待播队列（不中断当前播放）'
                }
                aria-label="同钟域归并"
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-medium bg-[#161920] border border-white/[0.08] text-[#ECEEF2] hover:text-[#D4A853] hover:border-[#D4A853]/40 disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap shrink-0"
              >
                {clockGroupingBusy ? (
                  <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                ) : (
                  <Layers className="w-3 h-3 text-[#D4A853] shrink-0" />
                )}
                <span>同钟域归并</span>
              </button>
            </div>
          )}
        </div>

        {/* Slim Inline Save-as-Playlist Form */}
        {saveFormOpen && !hasCloudQueue && queue.length > 0 && (
          <form
            onSubmit={(e) => void handleSaveAsPlaylist(e)}
            className="shrink-0 px-3.5 py-2 border-b border-white/[0.07] bg-[#0C0D10]/80 flex items-center gap-2"
          >
            <input
              ref={saveInputRef}
              type="text"
              value={playlistName}
              onChange={(e) => setPlaylistName(e.target.value)}
              placeholder="输入歌单名..."
              maxLength={80}
              disabled={savingPlaylist}
              className="flex-1 min-w-0 h-7 px-2.5 rounded-md bg-[#161920] border border-white/[0.09] text-[12px] text-[#ECEEF2] placeholder:text-[#636978] focus:outline-none focus:border-[#D4A853]/55"
            />
            <button
              type="submit"
              disabled={!playlistName.trim() || savingPlaylist}
              className="h-7 px-3 rounded-md text-[12px] font-medium bg-[#D4A853] text-[#111215] hover:bg-[#DFB968] disabled:opacity-40 disabled:pointer-events-none transition-colors inline-flex items-center gap-1 shrink-0"
            >
              {savingPlaylist && <Loader2 className="w-3 h-3 animate-spin" />}
              <span>保存</span>
            </button>
            <button
              type="button"
              onClick={() => setSaveFormOpen(false)}
              aria-label="取消保存歌单"
              className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors shrink-0"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </form>
        )}

        {/* Virtualized 120 FPS Queue Body */}
        <div ref={listWrapperRef} className="flex-initial min-h-0 flex flex-col">
          {hasCloudQueue && cloudStreamQueue ? (
            <VirtualList
              items={cloudStreamQueue.items}
              itemHeight={QUEUE_ROW_HEIGHT}
              overscan={8}
              getKey={getCloudItemKey}
              renderItem={renderCloudRow}
              className={listMaxHeightClass}
              scrollPositionRef={scrollPositionRef}
              restoreScrollToken={restoreScrollToken}
              emptyState={emptyStateNode}
            />
          ) : (
            <VirtualList
              items={queue}
              itemHeight={QUEUE_ROW_HEIGHT}
              overscan={8}
              getKey={getLocalTrackKey}
              renderItem={renderLocalRow}
              className={listMaxHeightClass}
              scrollPositionRef={scrollPositionRef}
              restoreScrollToken={restoreScrollToken}
              emptyState={emptyStateNode}
            />
          )}
        </div>

        {/* Docked Dark-Graphite Batch Footer Bar */}
        {showBatchFooterBar && (
          <div className="shrink-0 border-t border-[#D4A853]/25 bg-[#161920] px-3.5 py-2 space-y-2">
            {batchPlaylistOpen && (
              <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] p-2 space-y-1.5">
                {batchPlaylistMode === 'existing' && playlists.length > 0 ? (
                  <form
                    onSubmit={(e) => void handleBatchAddToExistingPlaylist(e)}
                    className="flex items-center gap-1.5"
                  >
                    <select
                      value={selectedPlaylistId}
                      onChange={(e) => setSelectedPlaylistId(e.target.value)}
                      disabled={addingToPlaylist}
                      aria-label="选择目标歌单"
                      className="flex-1 min-w-0 h-7 px-2 rounded-md bg-[#161920] border border-white/[0.07] text-[12px] tabular-nums text-[#ECEEF2] focus:outline-none focus:border-[#D4A853]/55"
                    >
                      {playlists.map((pl) => (
                        <option key={pl.id} value={pl.id}>
                          {pl.name} ({pl.trackCount} 首)
                        </option>
                      ))}
                    </select>
                    <button
                      type="submit"
                      disabled={
                        !selectedPlaylistId ||
                        selectedLocalTrackIds.length === 0 ||
                        addingToPlaylist
                      }
                      className="h-7 px-2.5 rounded-md text-[11px] font-medium bg-[#D4A853] text-[#111215] hover:bg-[#DFB968] disabled:opacity-40 disabled:pointer-events-none transition-colors inline-flex items-center gap-1 shrink-0"
                    >
                      {addingToPlaylist && <Loader2 className="w-3 h-3 animate-spin" />}
                      <span>确定</span>
                    </button>
                    <button
                      type="button"
                      disabled={addingToPlaylist}
                      onClick={() => setBatchPlaylistMode('new')}
                      title="新建歌单并加入"
                      className="h-7 px-2 rounded-md text-[11px] font-medium bg-[#161920] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors inline-flex items-center gap-0.5 shrink-0"
                    >
                      <Plus className="w-3 h-3" />
                      <span>新建</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => setBatchPlaylistOpen(false)}
                      aria-label="关闭加入歌单"
                      className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors shrink-0"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  </form>
                ) : (
                  <form
                    onSubmit={(e) => void handleBatchCreateAndAddPlaylist(e)}
                    className="flex items-center gap-1.5"
                  >
                    <input
                      ref={batchNewPlaylistInputRef}
                      type="text"
                      value={newBatchPlaylistName}
                      onChange={(e) => setNewBatchPlaylistName(e.target.value)}
                      placeholder="输入新歌单名..."
                      maxLength={80}
                      disabled={addingToPlaylist}
                      className="flex-1 min-w-0 h-7 px-2.5 rounded-md bg-[#161920] border border-white/[0.07] text-[12px] text-[#ECEEF2] placeholder:text-[#636978] focus:outline-none focus:border-[#D4A853]/55"
                    />
                    <button
                      type="submit"
                      disabled={
                        !newBatchPlaylistName.trim() ||
                        selectedLocalTrackIds.length === 0 ||
                        addingToPlaylist
                      }
                      className="h-7 px-2.5 rounded-md text-[11px] font-medium bg-[#D4A853] text-[#111215] hover:bg-[#DFB968] disabled:opacity-40 disabled:pointer-events-none transition-colors inline-flex items-center gap-1 shrink-0"
                    >
                      {addingToPlaylist && <Loader2 className="w-3 h-3 animate-spin" />}
                      <span>新建并加入</span>
                    </button>
                    {playlists.length > 0 && (
                      <button
                        type="button"
                        disabled={addingToPlaylist}
                        onClick={() => setBatchPlaylistMode('existing')}
                        className="h-7 px-2 rounded-md text-[11px] font-medium bg-[#161920] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors shrink-0"
                      >
                        选已有
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={() => setBatchPlaylistOpen(false)}
                      aria-label="关闭加入歌单"
                      className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors shrink-0"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  </form>
                )}

                {selectedDapCount > 0 && (
                  <p className="text-[11px] font-mono tabular-nums text-[#636978]">
                    将加入 {selectedLocalTrackIds.length} 首本地曲目，略过 {selectedDapCount} 首播放器曲目
                  </p>
                )}
              </div>
            )}

            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 min-w-0">
                <span className="text-[12px] font-medium font-mono tabular-nums text-[#D4A853] whitespace-nowrap">
                  已选 {selectedCount} 首
                </span>
                <button
                  type="button"
                  disabled={allVisibleSelected || batchBusy}
                  onClick={selectAllVisible}
                  className="text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] disabled:opacity-40 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  全选
                </button>
                <button
                  type="button"
                  disabled={batchBusy}
                  onClick={() => {
                    clearSelection();
                    setBatchPlaylistOpen(false);
                  }}
                  className="text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] disabled:opacity-40 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  清空勾选
                </button>
              </div>
            </div>

            <div className="flex items-center justify-between gap-1.5">
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={!canPromoteSelected || batchBusy}
                  onClick={() => void handleBatchPromoteNext()}
                  title="将所选曲目按原顺序插队至下一首播放"
                  className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-medium bg-[#121419] border border-white/[0.07] text-[#ECEEF2] hover:border-[#D4A853]/45 hover:text-[#D4A853] disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap"
                >
                  <ListStart className="w-3.5 h-3.5 shrink-0" />
                  <span>移至下一首</span>
                </button>

                <button
                  type="button"
                  disabled={
                    selectedLocalTrackIds.length === 0 || batchBusy || addingToPlaylist
                  }
                  onClick={handleToggleBatchPlaylistPicker}
                  title={
                    selectedLocalTrackIds.length === 0 && selectedDapCount > 0
                      ? '所选曲目均为随身播放器曲目，仅本地曲库曲目可加入歌单'
                      : `将所选 ${selectedLocalTrackIds.length} 首本地曲目加入歌单`
                  }
                  className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-medium border transition-colors whitespace-nowrap disabled:opacity-35 disabled:pointer-events-none ${
                    batchPlaylistOpen
                      ? 'bg-[#D4A853]/15 border-[#D4A853]/35 text-[#D4A853]'
                      : 'bg-[#121419] border-white/[0.07] text-[#ECEEF2] hover:bg-white/[0.06]'
                  }`}
                >
                  <ListPlus className="w-3.5 h-3.5 shrink-0" />
                  <span>加入歌单</span>
                </button>
              </div>

              <button
                type="button"
                disabled={batchBusy || selectedNumericIndices.length === 0}
                onClick={() => void handleBatchRemove()}
                title={`从队列中移除所选 ${selectedNumericIndices.length} 首曲目`}
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] font-medium bg-rose-500/12 border border-rose-500/25 text-rose-300 hover:bg-rose-500/20 disabled:opacity-35 disabled:pointer-events-none transition-colors whitespace-nowrap"
              >
                {batchBusy ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                ) : (
                  <Trash2 className="w-3.5 h-3.5 shrink-0" />
                )}
                <span>批量移除</span>
              </button>
            </div>
          </div>
        )}

        {/* Footer: Graceful Natural Stop Bar */}
        <div className="shrink-0 border-t border-white/[0.07] bg-[#0C0D10]/85 px-3.5 py-2.5 space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 shrink-0">
              <Timer
                className={`w-3.5 h-3.5 shrink-0 ${
                  activeStopMode !== 'off' ? 'text-[#D4A853]' : 'text-[#636978]'
                }`}
              />
              <span className="text-[11px] font-medium text-[#9BA1AE] whitespace-nowrap">
                自然停播
              </span>
            </div>

            <div
              role="radiogroup"
              aria-label="自然停播模式"
              className="inline-flex items-center p-0.5 rounded-lg bg-[#121419] border border-white/[0.07] shrink-0"
            >
              {GRACEFUL_STOP_OPTIONS.map((opt) => {
                const selected = activeStopMode === opt.mode;
                return (
                  <button
                    key={opt.mode}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    disabled={updatingStopMode}
                    onClick={() => void handleSelectStopMode(opt.mode)}
                    className={`px-2 py-1 rounded-md text-[11px] font-medium tabular-nums whitespace-nowrap transition-colors border disabled:opacity-60 ${
                      selected
                        ? opt.mode === 'off'
                          ? 'bg-white/[0.08] text-[#ECEEF2] border-white/[0.12]'
                          : 'bg-[#D4A853]/16 text-[#D4A853] border-[#D4A853]/35'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
                    }`}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="flex items-center justify-between gap-2 text-[11px] leading-snug">
            <p className="text-[#636978] min-w-0">
              当前曲目播放完毕后停止并释放声卡占用
            </p>
            {gracefulStopLabel && (
              <span className="inline-flex items-center gap-1 text-[#D4A853] font-mono tabular-nums text-[11px] shrink-0 whitespace-nowrap">
                <span className="w-1.5 h-1.5 rounded-full bg-[#D4A853]" />
                {gracefulStopLabel}
              </span>
            )}
          </div>
        </div>
      </div>
    </>
  );
};

export const QueueDrawer: React.FC = () => {
  const queueDrawerOpen = useAppStore((s) => s.queueDrawerOpen);
  if (!queueDrawerOpen) return null;
  return <QueueDrawerContent />;
};
