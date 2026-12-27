import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  Check,
  CheckCircle2,
  CheckSquare,
  Disc3,
  GitCompare,
  HardDrive,
  Loader2,
  Pause,
  Play,
  RefreshCw,
  Search,
  Trash2,
  X,
} from 'lucide-react';
import type {
  DapDedupAlbumGroup,
  DapDedupAlbumMember,
  DapDedupCleanupRequest,
  DapDedupCleanupResult,
  DapDedupTrackGroup,
  DapDedupTrackMember,
  DapFullDedupReport,
} from '../../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  parseIpcError,
  resolveCoverSrc,
  tauriApi,
} from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';
import { extractAlbumEditionTag } from '../../utils/audioFormat';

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

export interface DapDedupModalProps {
  open: boolean;
  deviceId: string | null;
  deviceName: string;
  onClose: () => void;
  onLocateAlbum?: (albumId: string) => void;
}

type DapDedupModeTab = 'tracks' | 'albums';
type DapDedupMatchFilter = 'all' | 'exact' | 'upgrade' | 'similar';

const PAGE_SIZE = 60;

function formatSimilarityPct(similarity: number): number {
  if (!Number.isFinite(similarity) || similarity <= 0) return 0;
  if (similarity <= 1) {
    return Math.min(100, Math.max(0, Math.round(similarity * 100)));
  }
  return Math.min(100, Math.max(0, Math.round(similarity)));
}

function resolveMatchBadge(
  matchKind: 'exact' | 'upgrade' | 'similar' | string,
  similarity: number,
): { label: string; pillClass: string } {
  if (matchKind === 'exact') {
    return {
      label: '精确重复',
      pillClass: 'bg-emerald-500/12 border-emerald-500/30 text-emerald-300',
    };
  }
  if (matchKind === 'upgrade') {
    return {
      label: '同曲多规格',
      pillClass: 'bg-[#D4A853]/14 border-[#D4A853]/35 text-[#D4A853]',
    };
  }
  return {
    label: `相似匹配 ${formatSimilarityPct(similarity)}%`,
    pillClass: 'bg-sky-500/12 border-sky-500/30 text-sky-300',
  };
}

function computeDefaultDapDedupSelections(data: DapFullDedupReport): {
  trackKeepByGroup: Record<string, string>;
  selectedTrackIds: string[];
  albumKeepByGroup: Record<string, string>;
  selectedAlbumIds: string[];
} {
  const trackKeepByGroup: Record<string, string> = {};
  for (const group of data.trackGroups) {
    const rec = group.members.find((m) => m.recommendedKeep) ?? group.members[0];
    if (rec) {
      trackKeepByGroup[group.groupKey] = rec.track.id;
    }
  }
  const allKeptTrackIds = new Set(Object.values(trackKeepByGroup));
  const trackDeleteSet = new Set<string>();
  for (const group of data.trackGroups) {
    const keptId = trackKeepByGroup[group.groupKey];
    for (const member of group.members) {
      if (
        member.track.id !== keptId &&
        member.track.canDelete !== false &&
        !allKeptTrackIds.has(member.track.id)
      ) {
        trackDeleteSet.add(member.track.id);
      }
    }
  }

  const albumKeepByGroup: Record<string, string> = {};
  for (const group of data.albumGroups) {
    const rec = group.editions.find((ed) => ed.recommendedKeep) ?? group.editions[0];
    if (rec) {
      albumKeepByGroup[group.groupKey] = rec.album.id;
    }
  }
  const allKeptAlbumIds = new Set(Object.values(albumKeepByGroup));
  const albumDeleteSet = new Set<string>();
  for (const group of data.albumGroups) {
    const keptId = albumKeepByGroup[group.groupKey];
    for (const edition of group.editions) {
      if (edition.album.id !== keptId && !allKeptAlbumIds.has(edition.album.id)) {
        albumDeleteSet.add(edition.album.id);
      }
    }
  }

  return {
    trackKeepByGroup,
    selectedTrackIds: Array.from(trackDeleteSet),
    albumKeepByGroup,
    selectedAlbumIds: Array.from(albumDeleteSet),
  };
}

export const DapDedupModal: React.FC<DapDedupModalProps> = ({
  open,
  deviceId,
  deviceName,
  onClose,
  onLocateAlbum,
}) => {
  // Atomic store selectors ONLY — strictly zero subscribing to whole `s.playback`
  const currentPlayingTrackId = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.id ?? null),
  );
  const currentTrackIsPlaying = useAppStore((s) =>
    s.playback.isAudition ? false : s.playback.isPlaying,
  );
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const fallbackDeviceId = useAppStore((s) => s.dapSnapshot.device?.deviceId ?? null);
  const playDapTrack = useAppStore((s) => s.playDapTrack);
  const playDapAlbum = useAppStore((s) => s.playDapAlbum);
  const playDapQueue = useAppStore((s) => s.playDapQueue);
  const togglePlay = useAppStore((s) => s.togglePlay);
  const setAbCompareSlot = useAppStore((s) => s.setAbCompareSlot);
  const setFocusDapAlbumId = useAppStore((s) => s.setFocusDapAlbumId);
  const scanDapLibrary = useAppStore((s) => s.scanDapLibrary);
  const pushToast = useAppStore((s) => s.pushToast);

  const [activeTab, setActiveTab] = useState<DapDedupModeTab>('tracks');
  const [includeSimilar, setIncludeSimilar] = useState(true);
  const [matchFilter, setMatchFilter] = useState<DapDedupMatchFilter>('all');
  const [searchQuery, setSearchQuery] = useState('');

  const [report, setReport] = useState<DapFullDedupReport | null>(null);
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [trackKeepByGroup, setTrackKeepByGroup] = useState<Record<string, string>>({});
  const [selectedTrackIds, setSelectedTrackIds] = useState<string[]>([]);
  const [albumKeepByGroup, setAlbumKeepByGroup] = useState<Record<string, string>>({});
  const [selectedAlbumIds, setSelectedAlbumIds] = useState<string[]>([]);

  const [confirmOpen, setConfirmOpen] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [abLoadingGroupKey, setAbLoadingGroupKey] = useState<string | null>(null);

  const [visibleLimit, setVisibleLimit] = useState(PAGE_SIZE);

  const mountedRef = useRef(true);
  const modalRef = useRef<HTMLDivElement | null>(null);
  const scanReqSeqRef = useRef(0);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const loadMoreSentinelRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const effectiveDeviceId = report?.deviceId || deviceId || fallbackDeviceId || null;
  const effectiveDeviceName =
    (report?.deviceName || deviceName || '').trim() || '播放器';

  const albumCoverById = useMemo(() => {
    const map = new Map<string, { coverPath?: string | null; coverUpdatedAt?: number }>();
    for (const alb of dapAlbums) {
      map.set(alb.id, {
        coverPath: alb.coverPath,
        coverUpdatedAt: alb.coverUpdatedAt,
      });
    }
    return map;
  }, [dapAlbums]);

  const runFullScan = useCallback(
    async (nextIncludeSimilar: boolean, targetDevId?: string | null) => {
      const reqSeq = ++scanReqSeqRef.current;
      const devId = targetDevId !== undefined ? targetDevId : (deviceId ?? fallbackDeviceId);
      setScanning(true);
      setError(null);
      setConfirmOpen(false);

      try {
        const data = await tauriApi.dapScanFullDedup(devId ?? null, nextIncludeSimilar);
        if (!mountedRef.current || reqSeq !== scanReqSeqRef.current) return;

        const defaults = computeDefaultDapDedupSelections(data);
        setReport(data);
        setTrackKeepByGroup(defaults.trackKeepByGroup);
        setSelectedTrackIds(defaults.selectedTrackIds);
        setAlbumKeepByGroup(defaults.albumKeepByGroup);
        setSelectedAlbumIds(defaults.selectedAlbumIds);
        setVisibleLimit(PAGE_SIZE);
      } catch (err) {
        if (!mountedRef.current || reqSeq !== scanReqSeqRef.current) return;
        const parsed = parseIpcError(err);
        setError(parsed.message);
      } finally {
        if (reqSeq === scanReqSeqRef.current && mountedRef.current) {
          setScanning(false);
        }
      }
    },
    [deviceId, fallbackDeviceId],
  );

  useEffect(() => {
    if (!open) {
      scanReqSeqRef.current += 1;
      return;
    }
    setActiveTab('tracks');
    setIncludeSimilar(true);
    setMatchFilter('all');
    setSearchQuery('');
    setReport(null);
    setError(null);
    setConfirmOpen(false);
    setVisibleLimit(PAGE_SIZE);
    void runFullScan(true, deviceId ?? fallbackDeviceId);
  }, [open, deviceId, fallbackDeviceId, runFullScan]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!cleaning) {
          if (confirmOpen) {
            setConfirmOpen(false);
          } else {
            onClose();
          }
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, cleaning, confirmOpen, onClose]);

  useEffect(() => {
    setVisibleLimit(PAGE_SIZE);
    setConfirmOpen(false);
    if (scrollContainerRef.current) {
      scrollContainerRef.current.scrollTop = 0;
    }
  }, [activeTab, matchFilter, searchQuery]);

  const trackGroups = useMemo(() => report?.trackGroups ?? [], [report]);
  const albumGroups = useMemo(() => report?.albumGroups ?? [], [report]);

  const resolveTrackGroupKeepId = useCallback(
    (group: DapDedupTrackGroup): string => {
      const explicit = trackKeepByGroup[group.groupKey];
      if (explicit && group.members.some((m) => m.track.id === explicit)) {
        return explicit;
      }
      return (
        group.members.find((m) => m.recommendedKeep)?.track.id ??
        group.members[0]?.track.id ??
        ''
      );
    },
    [trackKeepByGroup],
  );

  const resolveAlbumGroupKeepId = useCallback(
    (group: DapDedupAlbumGroup): string => {
      const explicit = albumKeepByGroup[group.groupKey];
      if (explicit && group.editions.some((ed) => ed.album.id === explicit)) {
        return explicit;
      }
      return (
        group.editions.find((ed) => ed.recommendedKeep)?.album.id ??
        group.editions[0]?.album.id ??
        ''
      );
    },
    [albumKeepByGroup],
  );

  const allKeptTrackSet = useMemo(() => {
    const set = new Set<string>();
    for (const g of trackGroups) {
      const id = resolveTrackGroupKeepId(g);
      if (id) set.add(id);
    }
    return set;
  }, [trackGroups, resolveTrackGroupKeepId]);

  const allKeptAlbumSet = useMemo(() => {
    const set = new Set<string>();
    for (const g of albumGroups) {
      const id = resolveAlbumGroupKeepId(g);
      if (id) set.add(id);
    }
    return set;
  }, [albumGroups, resolveAlbumGroupKeepId]);

  const selectedTrackSet = useMemo(() => new Set(selectedTrackIds), [selectedTrackIds]);
  const selectedAlbumSet = useMemo(() => new Set(selectedAlbumIds), [selectedAlbumIds]);

  const trackMemberById = useMemo(() => {
    const map = new Map<string, DapDedupTrackMember>();
    for (const g of trackGroups) {
      for (const m of g.members) {
        map.set(m.track.id, m);
      }
    }
    return map;
  }, [trackGroups]);

  const albumMemberById = useMemo(() => {
    const map = new Map<string, DapDedupAlbumMember>();
    for (const g of albumGroups) {
      for (const ed of g.editions) {
        map.set(ed.album.id, ed);
      }
    }
    return map;
  }, [albumGroups]);

  const allLowerTrackCandidates = useMemo(() => {
    const ids = new Set<string>();
    let recoverableBytes = 0;
    for (const g of trackGroups) {
      const keptId = resolveTrackGroupKeepId(g);
      for (const m of g.members) {
        if (
          m.track.id !== keptId &&
          m.track.canDelete !== false &&
          !allKeptTrackSet.has(m.track.id) &&
          !ids.has(m.track.id)
        ) {
          ids.add(m.track.id);
          recoverableBytes += m.sizeBytes || m.track.sizeBytes || 0;
        }
      }
    }
    return { ids: Array.from(ids), recoverableBytes };
  }, [trackGroups, resolveTrackGroupKeepId, allKeptTrackSet]);

  const allLowerAlbumCandidates = useMemo(() => {
    const ids = new Set<string>();
    let recoverableBytes = 0;
    for (const g of albumGroups) {
      const keptId = resolveAlbumGroupKeepId(g);
      for (const ed of g.editions) {
        if (
          ed.album.id !== keptId &&
          !allKeptAlbumSet.has(ed.album.id) &&
          !ids.has(ed.album.id)
        ) {
          ids.add(ed.album.id);
          recoverableBytes += ed.totalBytes || ed.album.totalBytes || 0;
        }
      }
    }
    return { ids: Array.from(ids), recoverableBytes };
  }, [albumGroups, resolveAlbumGroupKeepId, allKeptAlbumSet]);

  const matchKindCounts = useMemo(() => {
    const counts = { all: 0, exact: 0, upgrade: 0, similar: 0 };
    if (activeTab === 'tracks') {
      counts.all = trackGroups.length;
      for (const g of trackGroups) {
        if (g.matchKind === 'exact') counts.exact += 1;
        else if (g.matchKind === 'upgrade') counts.upgrade += 1;
        else counts.similar += 1;
      }
    } else {
      counts.all = albumGroups.length;
      for (const g of albumGroups) {
        if (g.matchKind === 'exact') counts.exact += 1;
        else if (g.matchKind === 'upgrade') counts.upgrade += 1;
        else counts.similar += 1;
      }
    }
    return counts;
  }, [activeTab, trackGroups, albumGroups]);

  const filteredTrackGroups = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return trackGroups.filter((group) => {
      if (matchFilter !== 'all' && group.matchKind !== matchFilter) {
        return false;
      }
      if (!q) return true;
      if (
        group.displayTitle.toLowerCase().includes(q) ||
        group.displayArtist.toLowerCase().includes(q)
      ) {
        return true;
      }
      return group.members.some((m) =>
        `${m.track.title} ${m.track.artist} ${m.albumTitle} ${m.track.format} ${m.storageName} ${m.relativePath} ${m.track.fileName}`
          .toLowerCase()
          .includes(q),
      );
    });
  }, [trackGroups, matchFilter, searchQuery]);

  const filteredAlbumGroups = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return albumGroups.filter((group) => {
      if (matchFilter !== 'all' && group.matchKind !== matchFilter) {
        return false;
      }
      if (!q) return true;
      if (
        group.artist.toLowerCase().includes(q) ||
        group.displayTitle.toLowerCase().includes(q) ||
        group.normalizedTitle.toLowerCase().includes(q)
      ) {
        return true;
      }
      return group.editions.some((ed) =>
        `${ed.album.title} ${ed.album.artist} ${ed.album.formatBadge} ${ed.album.storageName} ${ed.album.relativePath} ${ed.album.folderName}`
          .toLowerCase()
          .includes(q),
      );
    });
  }, [albumGroups, matchFilter, searchQuery]);

  const activeFilteredCount =
    activeTab === 'tracks' ? filteredTrackGroups.length : filteredAlbumGroups.length;

  const visibleTrackGroups = useMemo(
    () => filteredTrackGroups.slice(0, visibleLimit),
    [filteredTrackGroups, visibleLimit],
  );

  const visibleAlbumGroups = useMemo(
    () => filteredAlbumGroups.slice(0, visibleLimit),
    [filteredAlbumGroups, visibleLimit],
  );

  const hasMoreGroups = visibleLimit < activeFilteredCount;

  useEffect(() => {
    if (!open || !hasMoreGroups) return;
    const sentinel = loadMoreSentinelRef.current;
    const root = scrollContainerRef.current;
    if (!sentinel || !root || typeof IntersectionObserver === 'undefined') return;

    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisibleLimit((prev) => Math.min(activeFilteredCount, prev + PAGE_SIZE));
        }
      },
      {
        root,
        rootMargin: '320px',
      },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [open, hasMoreGroups, activeFilteredCount]);

  const selectionSummary = useMemo(() => {
    if (activeTab === 'tracks') {
      let count = 0;
      let totalBytes = 0;
      for (const id of selectedTrackIds) {
        if (allKeptTrackSet.has(id)) continue;
        const m = trackMemberById.get(id);
        if (!m || m.track.canDelete === false) continue;
        count += 1;
        totalBytes += m.sizeBytes || m.track.sizeBytes || 0;
      }
      return {
        count,
        totalTracks: count,
        totalBytes,
      };
    }

    let count = 0;
    let totalTracks = 0;
    let totalBytes = 0;
    for (const id of selectedAlbumIds) {
      if (allKeptAlbumSet.has(id)) continue;
      const ed = albumMemberById.get(id);
      if (!ed) continue;
      count += 1;
      totalTracks += ed.album.trackCount || 0;
      totalBytes += ed.totalBytes || ed.album.totalBytes || 0;
    }
    return {
      count,
      totalTracks,
      totalBytes,
    };
  }, [
    activeTab,
    selectedTrackIds,
    selectedAlbumIds,
    allKeptTrackSet,
    allKeptAlbumSet,
    trackMemberById,
    albumMemberById,
  ]);

  const handleToggleIncludeSimilar = () => {
    if (scanning || cleaning) return;
    const next = !includeSimilar;
    setIncludeSimilar(next);
    void runFullScan(next);
  };

  const toggleTrackDeletion = (trackId: string, disabledRow: boolean) => {
    if (cleaning || scanning || disabledRow || allKeptTrackSet.has(trackId)) return;
    setConfirmOpen(false);
    setSelectedTrackIds((prev) =>
      prev.includes(trackId) ? prev.filter((id) => id !== trackId) : [...prev, trackId],
    );
  };

  const toggleAlbumDeletion = (albumId: string, disabledRow: boolean) => {
    if (cleaning || scanning || disabledRow || allKeptAlbumSet.has(albumId)) return;
    setConfirmOpen(false);
    setSelectedAlbumIds((prev) =>
      prev.includes(albumId) ? prev.filter((id) => id !== albumId) : [...prev, albumId],
    );
  };

  const handlePromoteTrackKeep = (group: DapDedupTrackGroup, nextKeepId: string) => {
    if (cleaning || scanning) return;
    const prevKeepId = resolveTrackGroupKeepId(group);
    if (prevKeepId === nextKeepId) return;
    const prevMember = group.members.find((m) => m.track.id === prevKeepId);
    setConfirmOpen(false);
    setTrackKeepByGroup((prev) => ({
      ...prev,
      [group.groupKey]: nextKeepId,
    }));
    setSelectedTrackIds((prev) => {
      const next = new Set(prev);
      next.delete(nextKeepId);
      if (prevKeepId && prevKeepId !== nextKeepId && prevMember?.track.canDelete !== false) {
        next.add(prevKeepId);
      }
      return Array.from(next);
    });
  };

  const handlePromoteAlbumKeep = (group: DapDedupAlbumGroup, nextKeepId: string) => {
    if (cleaning || scanning) return;
    const prevKeepId = resolveAlbumGroupKeepId(group);
    if (prevKeepId === nextKeepId) return;
    setConfirmOpen(false);
    setAlbumKeepByGroup((prev) => ({
      ...prev,
      [group.groupKey]: nextKeepId,
    }));
    setSelectedAlbumIds((prev) => {
      const next = new Set(prev);
      next.delete(nextKeepId);
      if (prevKeepId && prevKeepId !== nextKeepId) {
        next.add(prevKeepId);
      }
      return Array.from(next);
    });
  };

  const handleSelectAllLowerForActiveTab = () => {
    if (cleaning || scanning) return;
    setConfirmOpen(false);
    if (activeTab === 'tracks') {
      setSelectedTrackIds(allLowerTrackCandidates.ids);
    } else {
      setSelectedAlbumIds(allLowerAlbumCandidates.ids);
    }
  };

  const handleResetDefaultKeepAndSelection = () => {
    if (cleaning || scanning || !report) return;
    setConfirmOpen(false);
    const defaults = computeDefaultDapDedupSelections(report);
    if (activeTab === 'tracks') {
      setTrackKeepByGroup(defaults.trackKeepByGroup);
      setSelectedTrackIds(defaults.selectedTrackIds);
    } else {
      setAlbumKeepByGroup(defaults.albumKeepByGroup);
      setSelectedAlbumIds(defaults.selectedAlbumIds);
    }
  };

  const handleClearActiveSelection = () => {
    if (cleaning || scanning) return;
    setConfirmOpen(false);
    if (activeTab === 'tracks') {
      setSelectedTrackIds([]);
    } else {
      setSelectedAlbumIds([]);
    }
  };

  const isDapTrackActive = useCallback(
    (trackId: string): boolean => {
      if (!currentPlayingTrackId) return false;
      return (
        currentPlayingTrackId === trackId ||
        currentPlayingTrackId === `dap::${trackId}`
      );
    },
    [currentPlayingTrackId],
  );

  const handleAuditionTrack = (trackId: string) => {
    if (!effectiveDeviceId) return;
    if (isDapTrackActive(trackId)) {
      void togglePlay();
    } else {
      void playDapTrack(effectiveDeviceId, trackId);
    }
  };

  const handleAuditionAlbum = (albumId: string) => {
    if (!effectiveDeviceId) return;
    void playDapAlbum(effectiveDeviceId, albumId);
  };

  const handleSendTrackGroupToAbCompare = async (
    group: DapDedupTrackGroup,
    preferredBTrackId?: string,
  ) => {
    if (!effectiveDeviceId || group.members.length < 2 || abLoadingGroupKey || cleaning) {
      return;
    }
    const keptId = resolveTrackGroupKeepId(group);
    const memberA = group.members.find((m) => m.track.id === keptId) ?? group.members[0];
    const memberB =
      (preferredBTrackId
        ? group.members.find(
            (m) => m.track.id === preferredBTrackId && m.track.id !== memberA.track.id,
          )
        : undefined) ??
      group.members.find((m) => m.track.id !== memberA.track.id) ??
      group.members[1];

    if (!memberA || !memberB) return;

    setAbLoadingGroupKey(group.groupKey);
    try {
      await playDapQueue(
        effectiveDeviceId,
        [memberA.track.id, memberB.track.id],
        memberA.track.id,
      );
      const slotAId = memberA.track.id.startsWith('dap::')
        ? memberA.track.id
        : `dap::${memberA.track.id}`;
      const slotBId = memberB.track.id.startsWith('dap::')
        ? memberB.track.id
        : `dap::${memberB.track.id}`;
      const slotARes = await setAbCompareSlot('A', slotAId);
      const slotBRes = await setAbCompareSlot('B', slotBId);
      if (!mountedRef.current || !slotARes || !slotBRes) return;

      const specA = formatAudioSpec(
        memberA.track.sampleRate,
        memberA.track.bitDepth,
        memberA.track.format,
        memberA.track.bitrateKbps,
      );
      const specB = formatAudioSpec(
        memberB.track.sampleRate,
        memberB.track.bitDepth,
        memberB.track.format,
        memberB.track.bitrateKbps,
      );
      pushToast({
        tone: 'success',
        title: '已载入 A/B 对比',
        description: `A（保留）: ${specA} · B（对比）: ${specB}`,
      });
      onClose();
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      pushToast({
        tone: 'error',
        title: '载入播放器 A/B 对比失败',
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setAbLoadingGroupKey(null);
      }
    }
  };

  const handleSendAlbumGroupToAbCompare = async (
    group: DapDedupAlbumGroup,
    preferredBAlbumId?: string,
  ) => {
    if (!effectiveDeviceId || group.editions.length < 2 || abLoadingGroupKey || cleaning) {
      return;
    }
    const keptId = resolveAlbumGroupKeepId(group);
    const editionA = group.editions.find((e) => e.album.id === keptId) ?? group.editions[0];
    const editionB =
      (preferredBAlbumId
        ? group.editions.find(
            (e) => e.album.id === preferredBAlbumId && e.album.id !== editionA.album.id,
          )
        : undefined) ??
      group.editions.find((e) => e.album.id !== editionA.album.id) ??
      group.editions[1];

    if (!editionA || !editionB) return;

    setAbLoadingGroupKey(group.groupKey);
    try {
      const allDapTracks = useAppStore.getState().dapSnapshot.tracks;
      const sortTracks = (albumId: string) =>
        allDapTracks
          .filter((t) => t.albumId === albumId)
          .sort(
            (a, b) =>
              a.discNo - b.discNo ||
              a.trackNo - b.trackNo ||
              a.fileName.localeCompare(b.fileName),
          );

      const tracksA = sortTracks(editionA.album.id);
      const tracksB = sortTracks(editionB.album.id);
      const trackA = tracksA[0];
      const trackB =
        (trackA
          ? tracksB.find(
              (t) => t.discNo === trackA.discNo && t.trackNo === trackA.trackNo,
            )
          : undefined) ?? tracksB[0];

      if (!trackA || !trackB) {
        pushToast({
          tone: 'warning',
          title: '无法载入 A/B 对比',
          description: '所选播放器专辑版本缺少首曲音轨记录',
        });
        return;
      }

      await playDapQueue(effectiveDeviceId, [trackA.id, trackB.id], trackA.id);
      const slotAId = trackA.id.startsWith('dap::') ? trackA.id : `dap::${trackA.id}`;
      const slotBId = trackB.id.startsWith('dap::') ? trackB.id : `dap::${trackB.id}`;
      const slotARes = await setAbCompareSlot('A', slotAId);
      const slotBRes = await setAbCompareSlot('B', slotBId);
      if (!mountedRef.current || !slotARes || !slotBRes) return;

      const specA = formatAudioSpec(
        editionA.album.sampleRate,
        editionA.album.bitDepth,
        editionA.album.formatBadge,
        editionA.album.bitrateKbps,
      );
      const specB = formatAudioSpec(
        editionB.album.sampleRate,
        editionB.album.bitDepth,
        editionB.album.formatBadge,
        editionB.album.bitrateKbps,
      );
      pushToast({
        tone: 'success',
        title: '已载入 A/B 对比',
        description: `A（保留）: ${specA} · B（对比）: ${specB}`,
      });
      onClose();
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      pushToast({
        tone: 'error',
        title: '载入播放器 A/B 对比失败',
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setAbLoadingGroupKey(null);
      }
    }
  };

  const handleLocateAlbum = (albumId: string) => {
    if (!albumId) return;
    if (onLocateAlbum) {
      onLocateAlbum(albumId);
    } else {
      setFocusDapAlbumId(albumId);
    }
    if (!cleaning) {
      onClose();
    }
  };

  const handleExecuteCleanup = async () => {
    if (cleaning || scanning || !effectiveDeviceId || selectionSummary.count === 0) {
      return;
    }

    const deleteIdSet = new Set<string>();
    const keepIdSet = new Set<string>();

    if (activeTab === 'tracks') {
      for (const group of trackGroups) {
        const keepId = resolveTrackGroupKeepId(group);
        if (keepId) {
          keepIdSet.add(keepId);
        }
      }
      for (const group of trackGroups) {
        const keepId = resolveTrackGroupKeepId(group);
        for (const member of group.members) {
          const id = member.track.id;
          if (
            selectedTrackSet.has(id) &&
            id !== keepId &&
            member.track.canDelete !== false &&
            !keepIdSet.has(id)
          ) {
            deleteIdSet.add(id);
          }
        }
      }
    } else {
      for (const group of albumGroups) {
        const keepId = resolveAlbumGroupKeepId(group);
        if (keepId) {
          keepIdSet.add(keepId);
        }
      }
      for (const group of albumGroups) {
        const keepId = resolveAlbumGroupKeepId(group);
        for (const edition of group.editions) {
          const id = edition.album.id;
          if (selectedAlbumSet.has(id) && id !== keepId && !keepIdSet.has(id)) {
            deleteIdSet.add(id);
          }
        }
      }
    }

    const deleteIds = Array.from(deleteIdSet);
    const keepIds = Array.from(keepIdSet);
    if (deleteIds.length === 0) return;

    const req: DapDedupCleanupRequest = {
      deviceId: effectiveDeviceId,
      targetKind: activeTab,
      deleteIds,
      keepIds,
    };

    setCleaning(true);
    try {
      const res: DapDedupCleanupResult = await tauriApi.dapExecuteDedupCleanup(req);

      if (res.snapshot) {
        useAppStore.setState({
          dapSnapshot: res.snapshot,
          dapScanning: res.snapshot.scanning,
        });
      } else {
        void scanDapLibrary(effectiveDeviceId);
      }

      const summaryParts: string[] = [];
      if (activeTab === 'tracks') {
        summaryParts.push(`已从 ${effectiveDeviceName} 删除 ${res.deletedTracks} 首重复单曲`);
      } else {
        summaryParts.push(
          `已从 ${effectiveDeviceName} 删除 ${res.deletedAlbums} 张重复专辑${
            res.deletedTracks > 0 ? `（${res.deletedTracks} 首音轨）` : ''
          }`,
        );
      }
      if (res.freedBytes > 0) {
        summaryParts.push(`释放 ${formatBytes(res.freedBytes)}`);
      }
      if (res.message && !summaryParts.some((p) => p.includes(res.message))) {
        summaryParts.push(res.message);
      }

      pushToast({
        tone: 'success',
        title:
          res.freedBytes > 0
            ? `${effectiveDeviceName} 去重完成 · 释放 ${formatBytes(res.freedBytes)}`
            : `${effectiveDeviceName} 去重完成`,
        description: summaryParts.join(' · '),
      });

      if (!mountedRef.current) return;
      setConfirmOpen(false);
      await runFullScan(includeSimilar, effectiveDeviceId);
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      pushToast({
        tone: 'error',
        title: `${effectiveDeviceName} 去重失败`,
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setCleaning(false);
      }
    }
  };

  if (!open) return null;

  const activeCandidates =
    activeTab === 'tracks' ? allLowerTrackCandidates : allLowerAlbumCandidates;

  const trackRecoverableBytes =
    report?.trackRecoverableBytes ?? allLowerTrackCandidates.recoverableBytes;
  const albumRecoverableBytes =
    report?.albumRecoverableBytes ?? allLowerAlbumCandidates.recoverableBytes;

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="播放器去重"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !cleaning) {
          onClose();
        }
      }}
    >
      <div className="w-full max-w-[1080px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-2xl flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-4 bg-[#0C0D10] border-b border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2.5">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight">
                播放器去重
              </h3>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                {effectiveDeviceName}
                {report
                  ? ` · 已扫描 ${report.scannedTracks} 首音轨 · ${report.scannedAlbums} 张专辑`
                  : ''}
              </span>
            </div>
            <p className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              检测重复与同曲多版本，默认保留高规格音源
            </p>
          </div>

          <div className="flex items-center gap-2.5 shrink-0">
            <button
              type="button"
              role="switch"
              aria-checked={includeSimilar}
              disabled={scanning || cleaning}
              onClick={handleToggleIncludeSimilar}
              title="同时检测标题、艺人与时长接近的相似曲目和专辑"
              className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-2 transition-colors disabled:opacity-45 disabled:cursor-not-allowed ${
                includeSimilar
                  ? 'bg-[#D4A853]/14 border-[#D4A853]/35 text-[#ECEEF2]'
                  : 'bg-[#121419] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
              }`}
            >
              <span
                className={`w-7 h-4 rounded-full p-0.5 transition-colors flex items-center ${
                  includeSimilar ? 'bg-[#D4A853] justify-end' : 'bg-white/[0.14] justify-start'
                }`}
              >
                <span className="w-3 h-3 rounded-full bg-[#0C0D10] block" />
              </span>
              <span>包含相似匹配</span>
            </button>

            <button
              type="button"
              disabled={scanning || cleaning}
              onClick={() => void runFullScan(includeSimilar)}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 text-[#D4A853] ${scanning ? 'animate-spin' : ''}`}
              />
              <span>重新扫描</span>
            </button>

            <button
              type="button"
              onClick={onClose}
              disabled={cleaning}
              aria-label="关闭播放器去重"
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* Mode Tabs + Match Filters + Search */}
        <div className="px-5 py-3 bg-[#121419] border-b border-white/[0.08] space-y-2.5 shrink-0">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div
              role="tablist"
              aria-label="播放器去重维度切换"
              className="inline-flex items-center p-1 rounded-lg bg-[#0C0D10] border border-white/[0.08] gap-1"
            >
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === 'tracks'}
                disabled={cleaning}
                onClick={() => setActiveTab('tracks')}
                className={`px-3 py-1.5 rounded-md text-[12px] font-medium inline-flex items-center gap-2 transition-colors ${
                  activeTab === 'tracks'
                    ? 'bg-[#161920] border border-[#D4A853]/35 text-[#ECEEF2]'
                    : 'border border-transparent text-[#9BA1AE] hover:text-[#ECEEF2]'
                }`}
              >
                <span>单曲去重</span>
                <span
                  className={`text-[11px] font-mono tabular-nums ${
                    activeTab === 'tracks' ? 'text-[#D4A853]' : 'text-[#636978]'
                  }`}
                >
                  {trackGroups.length} 组 · {formatBytes(trackRecoverableBytes)}
                </span>
              </button>

              <button
                type="button"
                role="tab"
                aria-selected={activeTab === 'albums'}
                disabled={cleaning}
                onClick={() => setActiveTab('albums')}
                className={`px-3 py-1.5 rounded-md text-[12px] font-medium inline-flex items-center gap-2 transition-colors ${
                  activeTab === 'albums'
                    ? 'bg-[#161920] border border-[#D4A853]/35 text-[#ECEEF2]'
                    : 'border border-transparent text-[#9BA1AE] hover:text-[#ECEEF2]'
                }`}
              >
                <span>同专辑多版本</span>
                <span
                  className={`text-[11px] font-mono tabular-nums ${
                    activeTab === 'albums' ? 'text-[#D4A853]' : 'text-[#636978]'
                  }`}
                >
                  {albumGroups.length} 组 · {formatBytes(albumRecoverableBytes)}
                </span>
              </button>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                disabled={scanning || cleaning || activeCandidates.ids.length === 0}
                onClick={handleSelectAllLowerForActiveTab}
                className="px-2.5 py-1.5 rounded-lg bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border border-[#D4A853]/35 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                <CheckSquare className="w-3.5 h-3.5" />
                <span className="font-mono tabular-nums">
                  全选低规格项（{activeCandidates.ids.length}{' '}
                  {activeTab === 'tracks' ? '首' : '张'} ·{' '}
                  {formatBytes(activeCandidates.recoverableBytes)}）
                </span>
              </button>

              <button
                type="button"
                disabled={scanning || cleaning || !report}
                onClick={handleResetDefaultKeepAndSelection}
                className="px-2.5 py-1.5 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors disabled:opacity-40"
              >
                恢复默认选择
              </button>

              {selectionSummary.count > 0 && (
                <button
                  type="button"
                  disabled={scanning || cleaning}
                  onClick={handleClearActiveSelection}
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors disabled:opacity-40"
                >
                  清空勾选
                </button>
              )}
            </div>
          </div>

          {/* Filter Tabs + Search */}
          <div className="flex flex-wrap items-center justify-between gap-2.5">
            <div className="flex flex-wrap items-center gap-1.5">
              {(
                [
                  { key: 'all', label: '全部', count: matchKindCounts.all },
                  { key: 'exact', label: '精确重复', count: matchKindCounts.exact },
                  { key: 'upgrade', label: '同曲多规格', count: matchKindCounts.upgrade },
                  { key: 'similar', label: '相似匹配', count: matchKindCounts.similar },
                ] as const
              ).map((pill) => {
                const active = matchFilter === pill.key;
                return (
                  <button
                    key={pill.key}
                    type="button"
                    onClick={() => setMatchFilter(pill.key)}
                    className={`px-2.5 py-1 rounded-md border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                      active
                        ? 'bg-[#D4A853]/14 border-[#D4A853]/35 text-[#D4A853]'
                        : 'bg-[#0C0D10] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                    }`}
                  >
                    <span>{pill.label}</span>
                    <span className="font-mono tabular-nums text-[11px] opacity-80">
                      {pill.count}
                    </span>
                  </button>
                );
              })}
            </div>

            <div className="relative w-full sm:w-[270px]">
              <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
              <input
                type="text"
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder={
                  activeTab === 'tracks'
                    ? '筛选曲名、艺人、存储或路径...'
                    : '筛选专辑、艺人、规格或目录...'
                }
                className="w-full rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 pl-8 pr-7 py-1.5 text-[12px] text-[#ECEEF2] placeholder-[#636978] focus:outline-none transition-colors"
              />
              {searchQuery && (
                <button
                  type="button"
                  onClick={() => setSearchQuery('')}
                  aria-label="清空搜索"
                  className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              )}
            </div>
          </div>
        </div>

        {/* Body */}
        <div
          ref={scrollContainerRef}
          className="flex-1 min-h-0 overflow-y-auto p-5 space-y-3 bg-[#0C0D10]/50"
        >
          {error && report && (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3 flex items-start justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-2.5 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <p className="text-[12px] leading-relaxed break-words">{error}</p>
              </div>
              <button
                type="button"
                disabled={scanning || cleaning}
                onClick={() => void runFullScan(includeSimilar)}
                className="px-2.5 py-1 rounded-md bg-white/[0.06] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] text-[#ECEEF2] shrink-0 transition-colors"
              >
                重试
              </button>
            </div>
          )}

          {scanning && !report ? (
            <div className="py-16 flex flex-col items-center justify-center gap-2.5 text-center">
              <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
              <p className="text-[13px] font-medium text-[#ECEEF2]">
                正在扫描 {effectiveDeviceName} 曲库重复项...
              </p>
            </div>
          ) : error && !report ? (
            <div className="py-16 px-6 flex flex-col items-center justify-center gap-3 text-center">
              <AlertCircle className="w-6 h-6 text-rose-400" />
              <div className="space-y-1 max-w-[460px]">
                <p className="text-[15px] font-semibold text-[#ECEEF2]">扫描未能完成</p>
                <p className="text-[12px] text-[#9BA1AE] leading-relaxed break-words">
                  {error}
                </p>
              </div>
              <button
                type="button"
                disabled={scanning || cleaning}
                onClick={() => void runFullScan(includeSimilar)}
                className="mt-1 px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
              >
                <RefreshCw className="w-3.5 h-3.5" />
                <span>重新扫描</span>
              </button>
            </div>
          ) : !report ? (
            <div className="py-16 px-6 flex flex-col items-center justify-center gap-3 text-center">
              <HardDrive className="w-6 h-6 text-[#9BA1AE]" />
              <p className="text-[13px] font-medium text-[#ECEEF2]">
                准备扫描 {effectiveDeviceName} 音乐曲库
              </p>
              <button
                type="button"
                disabled={scanning || cleaning}
                onClick={() => void runFullScan(includeSimilar)}
                className="px-3.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
              >
                <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>开始扫描</span>
              </button>
            </div>
          ) : activeTab === 'tracks' ? (
            trackGroups.length === 0 ? (
              <div className="py-16 px-6 flex flex-col items-center justify-center gap-2.5 text-center">
                <CheckCircle2 className="w-6 h-6 text-emerald-400" />
                <p className="text-[15px] font-medium text-[#ECEEF2]">
                  未检测到重复或相似单曲
                </p>
                {albumGroups.length > 0 && (
                  <button
                    type="button"
                    onClick={() => setActiveTab('albums')}
                    className="mt-1 px-3 py-1.5 rounded-lg bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border border-[#D4A853]/35 text-[12px] font-medium tabular-nums text-[#D4A853] transition-colors"
                  >
                    查看同专辑多版本（{albumGroups.length} 组）
                  </button>
                )}
              </div>
            ) : filteredTrackGroups.length === 0 ? (
              <div className="py-12 text-center text-[12px] text-[#636978]">
                当前筛选条件下无匹配结果
              </div>
            ) : (
              <>
                {visibleTrackGroups.map((group) => {
                  const keptId = resolveTrackGroupKeepId(group);
                  const badge = resolveMatchBadge(group.matchKind, group.similarity);
                  const isAbLoading = abLoadingGroupKey === group.groupKey;
                  const displayArtist =
                    group.displayArtist || group.members[0]?.track.artist || '未知艺人';
                  const displayTitle =
                    group.displayTitle ||
                    group.members[0]?.track.title ||
                    group.members[0]?.track.fileName ||
                    '未命名曲目';

                  return (
                    <div
                      key={group.groupKey}
                      className="rounded-xl bg-[#161920] border border-white/[0.08] overflow-hidden"
                    >
                      {/* Group Header */}
                      <div className="px-4 py-2.5 bg-[#0C0D10]/80 border-b border-white/[0.06] flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-2 min-w-0">
                          <span
                            title={`${displayArtist} — ${displayTitle}`}
                            className="text-[13px] font-semibold text-[#ECEEF2] truncate max-w-[440px]"
                          >
                            {displayArtist} — {displayTitle}
                          </span>

                          <span
                            className={`px-2 py-0.5 rounded border text-[11px] font-mono tabular-nums font-medium shrink-0 ${badge.pillClass}`}
                          >
                            {badge.label}
                          </span>

                          <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                            {group.members.length} 个文件 · 可释放 {formatBytes(group.recoverableBytes)}
                          </span>
                        </div>

                        {group.members.length >= 2 && (
                          <button
                            type="button"
                            disabled={
                              Boolean(abLoadingGroupKey) || cleaning || !effectiveDeviceId
                            }
                            onClick={() => void handleSendTrackGroupToAbCompare(group)}
                            title="将保留音源与另一版本载入 A/B 对比"
                            className="px-2.5 py-1 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 shrink-0"
                          >
                            {isAbLoading ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                              <GitCompare className="w-3.5 h-3.5" />
                            )}
                            <span>A/B 对比</span>
                          </button>
                        )}
                      </div>

                      {/* Track Members List */}
                      <div className="divide-y divide-white/[0.06]">
                        {group.members.map((member) => {
                          const track = member.track;
                          const isKept = track.id === keptId;
                          const isKeptElsewhere = !isKept && allKeptTrackSet.has(track.id);
                          const isProtectedPartition = track.canDelete === false;
                          const isProtected =
                            isKept || isKeptElsewhere || isProtectedPartition;
                          const checked = !isProtected && selectedTrackSet.has(track.id);
                          const isPlayingThis =
                            isDapTrackActive(track.id) && currentTrackIsPlaying;
                          const albumCoverMeta = albumCoverById.get(track.albumId);
                          const coverSrc = resolveCoverSrc(
                            albumCoverMeta?.coverPath,
                            albumCoverMeta?.coverUpdatedAt,
                          );
                          const specText = formatAudioSpec(
                            track.sampleRate,
                            track.bitDepth,
                            track.format,
                          );
                          const storageBadge =
                            member.storageName || track.storageName || '存储';
                          const displayPath =
                            member.relativePath || track.relativePath || track.fileName;

                          return (
                            <div
                              key={track.id}
                              onClick={() => toggleTrackDeletion(track.id, isProtected)}
                              className={`px-4 py-3 flex items-center gap-3 transition-colors ${
                                isKept || isKeptElsewhere
                                  ? 'bg-emerald-500/[0.03] cursor-default'
                                  : isProtectedPartition
                                    ? 'opacity-80 cursor-default'
                                    : checked
                                      ? 'bg-rose-500/[0.05] hover:bg-rose-500/[0.08] cursor-pointer'
                                      : 'hover:bg-white/[0.03] cursor-pointer'
                              }`}
                            >
                              <button
                                type="button"
                                role="checkbox"
                                aria-checked={checked}
                                aria-label={
                                  isKept
                                    ? '当前保留音源（不可勾选删除）'
                                    : isProtectedPartition
                                      ? '存储分区受保护（不可删除）'
                                      : `勾选从播放器删除 ${track.title || track.fileName}`
                                }
                                disabled={cleaning || scanning || isProtected}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  toggleTrackDeletion(track.id, isProtected);
                                }}
                                className={`w-4 h-4 rounded border flex items-center justify-center transition-colors shrink-0 ${
                                  isKept || isKeptElsewhere
                                    ? 'bg-emerald-500/15 border-emerald-500/35 text-emerald-300 opacity-60 cursor-not-allowed'
                                    : isProtectedPartition
                                      ? 'bg-[#0C0D10] border-white/10 opacity-40 cursor-not-allowed'
                                      : checked
                                        ? 'bg-rose-500 border-rose-500 text-[#0C0D10]'
                                        : 'bg-[#0C0D10] border-white/20 hover:border-[#D4A853]/60'
                                }`}
                              >
                                {checked && <Check className="w-3 h-3 stroke-[3]" />}
                              </button>

                              <div className="w-10 h-10 rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-hidden flex items-center justify-center shrink-0">
                                {coverSrc ? (
                                  <img
                                    src={coverSrc}
                                    alt={track.title || track.fileName}
                                    loading="lazy"
                                    className="w-full h-full object-cover"
                                  />
                                ) : (
                                  <Disc3
                                    className={`w-4 h-4 ${
                                      isKept ? 'text-[#D4A853]' : 'text-[#636978]'
                                    }`}
                                  />
                                )}
                              </div>

                              {/* Track Info & Plain Mono Specs (Strict Pill Diet: <= 1 status badge per row) */}
                              <div className="flex-1 min-w-0 space-y-1">
                                <div className="flex flex-wrap items-center gap-2 min-w-0">
                                  <span
                                    title={`${track.artist} - ${track.title || track.fileName}`}
                                    className="text-[13px] font-medium text-[#ECEEF2] truncate max-w-[320px]"
                                  >
                                    {track.title || track.fileName}
                                  </span>

                                  {track.artist && (
                                    <span
                                      title={track.artist}
                                      className="text-[12px] text-[#9BA1AE] truncate max-w-[160px]"
                                    >
                                      · {track.artist}
                                    </span>
                                  )}

                                  {isKept ? (
                                    <span className="px-2 py-0.5 rounded bg-emerald-500/14 border border-emerald-500/35 text-[11px] font-medium text-emerald-300 shrink-0">
                                      保留
                                    </span>
                                  ) : isProtectedPartition ? (
                                    <span className="px-2 py-0.5 rounded bg-white/[0.05] border border-white/[0.1] text-[11px] text-[#9BA1AE] shrink-0">
                                      不可删除
                                    </span>
                                  ) : null}
                                </div>

                                <div className="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                                  <span className={isKept ? 'text-[#D4A853]' : 'text-[#9BA1AE]'}>
                                    {specText}
                                  </span>

                                  {track.bitrateKbps > 0 && (
                                    <>
                                      <span className="text-[#636978]">·</span>
                                      <span>{Math.round(track.bitrateKbps)} kbps</span>
                                    </>
                                  )}

                                  <span className="text-[#636978]">·</span>
                                  <span>{formatDuration(track.durationSecs)}</span>

                                  <span className="text-[#636978]">·</span>
                                  <span>{formatBytes(member.sizeBytes || track.sizeBytes)}</span>

                                  {member.albumTitle && (
                                    <>
                                      <span className="text-[#636978]">·</span>
                                      <span
                                        title={member.albumTitle}
                                        className="font-sans truncate max-w-[170px]"
                                      >
                                        {member.albumTitle}
                                      </span>
                                    </>
                                  )}

                                  <span className="text-[#636978]">·</span>
                                  <span
                                    title={storageBadge}
                                    className="truncate max-w-[120px]"
                                  >
                                    {storageBadge}
                                  </span>

                                  <span className="text-[#636978]">·</span>
                                  <span
                                    title={`${storageBadge}/${displayPath}`}
                                    className="text-[#636978] truncate max-w-[240px]"
                                  >
                                    {displayPath}
                                  </span>
                                </div>
                              </div>

                              {/* Row Quick Actions */}
                              <div
                                className="flex items-center gap-1.5 shrink-0"
                                onClick={(e) => e.stopPropagation()}
                              >
                                {!isKept && (
                                  <button
                                    type="button"
                                    disabled={cleaning || scanning}
                                    onClick={() => handlePromoteTrackKeep(group, track.id)}
                                    title="将该文件设为本组保留项"
                                    className="px-2 py-1 rounded-lg bg-white/[0.04] hover:bg-[#D4A853]/15 border border-white/[0.08] hover:border-[#D4A853]/35 text-[11px] text-[#9BA1AE] hover:text-[#D4A853] transition-colors disabled:opacity-40"
                                  >
                                    设为保留
                                  </button>
                                )}

                                <button
                                  type="button"
                                  disabled={!effectiveDeviceId}
                                  onClick={() => handleAuditionTrack(track.id)}
                                  title={isPlayingThis ? '暂停试听' : '试听该播放器音轨'}
                                  className={`px-2 py-1 rounded-lg border text-[11px] inline-flex items-center gap-1 transition-colors disabled:opacity-40 ${
                                    isPlayingThis
                                      ? 'bg-[#D4A853]/18 border-[#D4A853]/40 text-[#D4A853]'
                                      : 'bg-white/[0.04] hover:bg-white/[0.09] border border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                                  }`}
                                >
                                  {isPlayingThis ? (
                                    <Pause className="w-3 h-3" />
                                  ) : (
                                    <Play className="w-3 h-3" />
                                  )}
                                  <span>{isPlayingThis ? '暂停' : '试听'}</span>
                                </button>

                                {!isKept && group.members.length > 2 && (
                                  <button
                                    type="button"
                                    disabled={
                                      Boolean(abLoadingGroupKey) ||
                                      cleaning ||
                                      !effectiveDeviceId
                                    }
                                    onClick={() =>
                                      void handleSendTrackGroupToAbCompare(group, track.id)
                                    }
                                    title="与本组保留音源进行 A/B 对比"
                                    className="p-1.5 rounded-lg bg-white/[0.04] hover:bg-[#D4A853]/15 border border-white/[0.08] hover:border-[#D4A853]/35 text-[#9BA1AE] hover:text-[#D4A853] transition-colors disabled:opacity-40"
                                  >
                                    <GitCompare className="w-3.5 h-3.5" />
                                  </button>
                                )}

                                {track.albumId && (
                                  <button
                                    type="button"
                                    onClick={() => handleLocateAlbum(track.albumId)}
                                    title={`在 ${effectiveDeviceName} 专辑页中定位所属专辑`}
                                    className="px-2 py-1 rounded-lg bg-white/[0.04] hover:bg-white/[0.09] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                                  >
                                    定位专辑
                                  </button>
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  );
                })}
              </>
            )
          ) : albumGroups.length === 0 ? (
            <div className="py-16 px-6 flex flex-col items-center justify-center gap-2.5 text-center">
              <CheckCircle2 className="w-6 h-6 text-emerald-400" />
              <p className="text-[15px] font-medium text-[#ECEEF2]">
                未检测到同专辑多版本
              </p>
            </div>
          ) : filteredAlbumGroups.length === 0 ? (
            <div className="py-12 text-center text-[12px] text-[#636978]">
              当前筛选条件下无匹配结果
            </div>
          ) : (
            <>
              {visibleAlbumGroups.map((group) => {
                const keptId = resolveAlbumGroupKeepId(group);
                const badge = resolveMatchBadge(group.matchKind, group.similarity);
                const isAbLoading = abLoadingGroupKey === group.groupKey;
                const displayTitle =
                  group.displayTitle ||
                  group.editions[0]?.album.title ||
                  group.normalizedTitle ||
                  '未命名专辑';
                const displayArtist =
                  group.artist || group.editions[0]?.album.artist || '未知艺人';

                return (
                  <div
                    key={group.groupKey}
                    className="rounded-xl bg-[#161920] border border-white/[0.08] overflow-hidden"
                  >
                    {/* Album Group Header */}
                    <div className="px-4 py-2.5 bg-[#0C0D10]/80 border-b border-white/[0.06] flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2 min-w-0">
                        <span
                          title={`${displayArtist} — ${displayTitle}`}
                          className="text-[13px] font-semibold text-[#ECEEF2] truncate max-w-[440px]"
                        >
                          {displayArtist} — {displayTitle}
                        </span>

                        <span
                          className={`px-2 py-0.5 rounded border text-[11px] font-mono tabular-nums font-medium shrink-0 ${badge.pillClass}`}
                        >
                          {badge.label}
                        </span>

                        <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                          {group.editions.length} 个版本 · 可释放 {formatBytes(group.recoverableBytes)}
                        </span>
                      </div>

                      {group.editions.length >= 2 && (
                        <button
                          type="button"
                          disabled={
                            Boolean(abLoadingGroupKey) || cleaning || !effectiveDeviceId
                          }
                          onClick={() => void handleSendAlbumGroupToAbCompare(group)}
                          title="将保留版本与另一版本首曲载入 A/B 对比"
                          className="px-2.5 py-1 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 shrink-0"
                        >
                          {isAbLoading ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin" />
                          ) : (
                            <GitCompare className="w-3.5 h-3.5" />
                          )}
                          <span>A/B 对比</span>
                        </button>
                      )}
                    </div>

                    {/* Album Editions List */}
                    <div className="divide-y divide-white/[0.06]">
                      {group.editions.map((ed) => {
                        const album = ed.album;
                        const isKept = album.id === keptId;
                        const isKeptElsewhere = !isKept && allKeptAlbumSet.has(album.id);
                        const isProtected = isKept || isKeptElsewhere;
                        const checked = !isProtected && selectedAlbumSet.has(album.id);
                        const liveCoverMeta = albumCoverById.get(album.id);
                        const coverSrc = resolveCoverSrc(
                          liveCoverMeta?.coverPath ?? album.coverPath,
                          liveCoverMeta?.coverUpdatedAt ?? album.coverUpdatedAt,
                        );
                        const specText = formatAudioSpec(
                          album.sampleRate,
                          album.bitDepth,
                          album.formatBadge,
                        );
                        const editionTag = extractAlbumEditionTag(
                          album.title,
                          album.relativePath || album.folderName,
                          album.formatBadge,
                        );
                        const storageBadge = album.storageName || '存储';
                        const displayPath = album.relativePath || album.folderName;

                        return (
                          <div
                            key={album.id}
                            onClick={() => toggleAlbumDeletion(album.id, isProtected)}
                            className={`px-4 py-3 flex items-center gap-3 transition-colors ${
                              isProtected
                                ? 'bg-emerald-500/[0.03] cursor-default'
                                : checked
                                  ? 'bg-rose-500/[0.05] hover:bg-rose-500/[0.08] cursor-pointer'
                                  : 'hover:bg-white/[0.03] cursor-pointer'
                            }`}
                          >
                            <button
                              type="button"
                              role="checkbox"
                              aria-checked={checked}
                              aria-label={
                                isKept
                                  ? '当前保留版本（不可勾选删除）'
                                  : `勾选从播放器删除专辑版本 ${album.title}`
                              }
                              disabled={cleaning || scanning || isProtected}
                              onClick={(e) => {
                                e.stopPropagation();
                                toggleAlbumDeletion(album.id, isProtected);
                              }}
                              className={`w-4 h-4 rounded border flex items-center justify-center transition-colors shrink-0 ${
                                isProtected
                                  ? 'bg-emerald-500/15 border-emerald-500/35 text-emerald-300 opacity-60 cursor-not-allowed'
                                  : checked
                                    ? 'bg-rose-500 border-rose-500 text-[#0C0D10]'
                                    : 'bg-[#0C0D10] border-white/20 hover:border-[#D4A853]/60'
                              }`}
                            >
                              {checked && <Check className="w-3 h-3 stroke-[3]" />}
                            </button>

                            <div className="w-11 h-11 rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-hidden flex items-center justify-center shrink-0">
                              {coverSrc ? (
                                <img
                                  src={coverSrc}
                                  alt={album.title}
                                  loading="lazy"
                                  className="w-full h-full object-cover"
                                />
                              ) : (
                                <Disc3
                                  className={`w-5 h-5 ${
                                    isKept ? 'text-[#D4A853]' : 'text-[#636978]'
                                  }`}
                                />
                              )}
                            </div>

                            {/* Edition Details & Plain Mono Specs (<= 1 status badge per row) */}
                            <div className="flex-1 min-w-0 space-y-1">
                              <div className="flex flex-wrap items-center gap-2 min-w-0">
                                <span
                                  title={album.title}
                                  className="text-[13px] font-medium text-[#ECEEF2] truncate max-w-[340px]"
                                >
                                  {album.title}
                                </span>

                                {isKept && (
                                  <span className="px-2 py-0.5 rounded bg-emerald-500/14 border border-emerald-500/35 text-[11px] font-medium text-emerald-300 shrink-0">
                                    保留
                                  </span>
                                )}
                              </div>

                              <div className="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                                <span className={isKept ? 'text-[#D4A853]' : 'text-[#9BA1AE]'}>
                                  {specText}
                                </span>

                                {editionTag && (
                                  <>
                                    <span className="text-[#636978]">·</span>
                                    <span>{editionTag}</span>
                                  </>
                                )}

                                {album.bitrateKbps && album.bitrateKbps > 0 ? (
                                  <>
                                    <span className="text-[#636978]">·</span>
                                    <span>{Math.round(album.bitrateKbps)} kbps</span>
                                  </>
                                ) : null}

                                <span className="text-[#636978]">·</span>
                                <span>{album.trackCount} 首</span>

                                {album.totalDurationSecs > 0 && (
                                  <>
                                    <span className="text-[#636978]">·</span>
                                    <span>{formatDuration(album.totalDurationSecs)}</span>
                                  </>
                                )}

                                <span className="text-[#636978]">·</span>
                                <span>{formatBytes(ed.totalBytes || album.totalBytes)}</span>

                                <span className="text-[#636978]">·</span>
                                <span
                                  title={storageBadge}
                                  className="truncate max-w-[120px]"
                                >
                                  {storageBadge}
                                </span>

                                <span className="text-[#636978]">·</span>
                                <span
                                  title={`${storageBadge}/${displayPath}`}
                                  className="text-[#636978] truncate max-w-[280px]"
                                >
                                  {displayPath}
                                </span>
                              </div>
                            </div>

                            {/* Row Quick Actions */}
                            <div
                              className="flex items-center gap-1.5 shrink-0"
                              onClick={(e) => e.stopPropagation()}
                            >
                              {!isKept && (
                                <button
                                  type="button"
                                  disabled={cleaning || scanning}
                                  onClick={() => handlePromoteAlbumKeep(group, album.id)}
                                  title="将该版本设为本组保留项"
                                  className="px-2 py-1 rounded-lg bg-white/[0.04] hover:bg-[#D4A853]/15 border border-white/[0.08] hover:border-[#D4A853]/35 text-[11px] text-[#9BA1AE] hover:text-[#D4A853] transition-colors disabled:opacity-40"
                                >
                                  设为保留
                                </button>
                              )}

                              <button
                                type="button"
                                disabled={!effectiveDeviceId}
                                onClick={() => handleAuditionAlbum(album.id)}
                                title="试听该版本播放器专辑"
                                className="px-2 py-1 rounded-lg bg-white/[0.04] hover:bg-white/[0.09] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors disabled:opacity-40"
                              >
                                <Play className="w-3 h-3" />
                                <span>试听</span>
                              </button>

                              {!isKept && group.editions.length > 2 && (
                                <button
                                  type="button"
                                  disabled={
                                    Boolean(abLoadingGroupKey) ||
                                    cleaning ||
                                    !effectiveDeviceId
                                  }
                                  onClick={() =>
                                    void handleSendAlbumGroupToAbCompare(group, album.id)
                                  }
                                  title="与本组保留版本首曲进行 A/B 对比"
                                  className="p-1.5 rounded-lg bg-white/[0.04] hover:bg-[#D4A853]/15 border border-white/[0.08] hover:border-[#D4A853]/35 text-[#9BA1AE] hover:text-[#D4A853] transition-colors disabled:opacity-40"
                                >
                                  <GitCompare className="w-3.5 h-3.5" />
                                </button>
                              )}

                              <button
                                type="button"
                                onClick={() => handleLocateAlbum(album.id)}
                                title={`在 ${effectiveDeviceName} 专辑页中定位该专辑`}
                                className="px-2 py-1 rounded-lg bg-white/[0.04] hover:bg-white/[0.09] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                              >
                                定位专辑
                              </button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                );
              })}
            </>
          )}

          {/* Progressive Load-More Sentinel */}
          {hasMoreGroups && (
            <div ref={loadMoreSentinelRef} className="pt-2 pb-1 flex justify-center">
              <button
                type="button"
                onClick={() =>
                  setVisibleLimit((prev) =>
                    Math.min(activeFilteredCount, prev + PAGE_SIZE),
                  )
                }
                className="px-4 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.07] border border-white/[0.08] text-[12px] font-mono tabular-nums text-[#ECEEF2] transition-colors"
              >
                加载更多（{Math.min(visibleLimit, activeFilteredCount)} / {activeFilteredCount} 组）
              </button>
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-t border-white/[0.08] space-y-3 shrink-0">
          {confirmOpen && selectionSummary.count > 0 && (
            <div className="rounded-lg bg-rose-500/[0.09] border border-rose-500/30 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2 min-w-0">
                <AlertTriangle className="w-4 h-4 text-rose-300 shrink-0" />
                <p className="text-[13px] font-medium text-rose-100 font-mono tabular-nums">
                  {activeTab === 'tracks'
                    ? `确认从 ${effectiveDeviceName} 永久删除已选 ${selectionSummary.count} 首重复单曲（释放 ${formatBytes(selectionSummary.totalBytes)}）？`
                    : `确认从 ${effectiveDeviceName} 永久删除已选 ${selectionSummary.count} 张重复专辑（${selectionSummary.totalTracks} 首，释放 ${formatBytes(selectionSummary.totalBytes)}）？`}
                </p>
              </div>

              <div className="flex items-center gap-2 shrink-0">
                <button
                  type="button"
                  disabled={cleaning}
                  onClick={() => setConfirmOpen(false)}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.1] border border-white/[0.1] text-[12px] text-[#ECEEF2] transition-colors"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={cleaning}
                  onClick={() => void handleExecuteCleanup()}
                  className="px-3.5 py-1.5 rounded-lg bg-rose-500 hover:bg-rose-400 text-[#0C0D10] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  {cleaning ? (
                    <>
                      <Loader2 className="w-3.5 h-3.5 animate-spin" />
                      <span>正在删除...</span>
                    </>
                  ) : (
                    <>
                      <Trash2 className="w-3.5 h-3.5" />
                      <span>确认删除</span>
                    </>
                  )}
                </button>
              </div>
            </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="text-[12px] font-mono tabular-nums text-[#ECEEF2] flex flex-wrap items-center gap-x-2 gap-y-0.5 min-w-0">
              <span>
                待删除{' '}
                <span className="text-[#D4A853] font-semibold">
                  {selectionSummary.count}
                </span>{' '}
                {activeTab === 'tracks' ? '首' : '张'}
              </span>
              <span className="text-[#636978]">·</span>
              <span>
                预计释放{' '}
                <span className="text-[#D4A853] font-semibold">
                  {formatBytes(selectionSummary.totalBytes)}
                </span>
              </span>
            </div>

            <div className="flex items-center gap-2 shrink-0">
              <button
                type="button"
                disabled={cleaning}
                onClick={onClose}
                className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40"
              >
                关闭
              </button>

              <button
                type="button"
                disabled={
                  cleaning || scanning || !effectiveDeviceId || selectionSummary.count === 0
                }
                onClick={() => setConfirmOpen(true)}
                className="px-4 py-1.5 rounded-lg bg-rose-500/18 hover:bg-rose-500/28 border border-rose-500/40 text-rose-100 text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
              >
                <Trash2 className="w-3.5 h-3.5 text-rose-300" />
                <span className="tabular-nums">
                  删除所选重复项 ({selectionSummary.count})
                </span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};

export default DapDedupModal;
