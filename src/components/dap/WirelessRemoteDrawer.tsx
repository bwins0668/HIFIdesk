import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  AlertTriangle,
  AlignLeft,
  BookOpen,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  FileText,
  Image as ImageIcon,
  ListMusic,
  Loader2,
  LocateFixed,
  Lock,
  Pause,
  Play,
  Radio,
  RefreshCw,
  Repeat,
  Repeat1,
  Shuffle,
  SkipBack,
  SkipForward,
  X,
} from 'lucide-react';
import type {
  DapAlbum,
  HandoffTrackDescriptor,
  LanNowPlayingSnapshot,
  LanTransportCommand,
  LyricLine,
  RemoteBookletCatalog,
  RemoteBookletFileItem,
  RemoteLyricsResponse,
  RipLogItem,
} from '../../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  openExternalUrl,
  parseIpcError,
  resolveCoverSrc,
  tauriApi,
} from '../../api/tauri';
import { VinylCoverPlaceholder } from '../AlbumCard';
import { useAppStore } from '../../store/useAppStore';

export interface WirelessRemoteDrawerProps {
  open: boolean;
  deviceId: string | null;
  deviceName: string;
  onClose: () => void;
}

type RemoteLoopMode = 'list' | 'track' | 'shuffle' | 'off';
type RemoteTab = 'controls' | 'lyrics' | 'booklet';

interface LyricCluster {
  timeSecs: number;
  primary: string;
  secondary?: string[];
}

const LOOP_MODE_ORDER: readonly RemoteLoopMode[] = ['list', 'track', 'shuffle', 'off'];
const LAN_ALBUM_OBJECT_PREFIX = 'lan_album::';

function normalizeRemoteLoopMode(raw?: string | null): RemoteLoopMode {
  const value = (raw || '').trim().toLowerCase();
  if (value === 'track' || value === 'one' || value === 'single') return 'track';
  if (value === 'shuffle' || value === 'random') return 'shuffle';
  if (value === 'off' || value === 'none' || value === 'sequential') return 'off';
  if (value === 'list' || value === 'all' || value === 'repeat') return 'list';
  return 'list';
}

function getNextLoopMode(current: RemoteLoopMode): RemoteLoopMode {
  const idx = LOOP_MODE_ORDER.indexOf(current);
  return LOOP_MODE_ORDER[(idx + 1) % LOOP_MODE_ORDER.length];
}

function getLoopModeMeta(mode: RemoteLoopMode): {
  label: string;
  shortLabel: string;
  active: boolean;
} {
  switch (mode) {
    case 'list':
      return { label: '列表循环', shortLabel: '列表循环', active: true };
    case 'track':
      return { label: '单曲循环', shortLabel: '单曲循环', active: true };
    case 'shuffle':
      return { label: '随机播放', shortLabel: '随机播放', active: true };
    case 'off':
      return { label: '顺序播放', shortLabel: '循环关闭', active: false };
  }
}

function isTopMostModal(selfEl: HTMLElement | null): boolean {
  if (!selfEl) return true;
  const selector = '[data-top-modal="true"], [role="dialog"][aria-modal="true"]';
  const modals = Array.from(document.querySelectorAll<HTMLElement>(selector));
  if (modals.length <= 1) return true;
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

function groupSyncedLyrics(lines: LyricLine[]): LyricCluster[] {
  if (lines.length === 0) return [];
  const clusters: LyricCluster[] = [];
  let prevTimeSecs = Number.NaN;

  for (const line of lines) {
    const trimmed = line.text.trim();
    const prev = clusters[clusters.length - 1];
    if (
      prev &&
      Number.isFinite(prevTimeSecs) &&
      Math.abs(line.timeSecs - prevTimeSecs) <= 0.02
    ) {
      if (trimmed) {
        if (!prev.primary) {
          prev.primary = trimmed;
        } else if (
          trimmed !== prev.primary &&
          !(prev.secondary && prev.secondary.includes(trimmed))
        ) {
          if (!prev.secondary) {
            prev.secondary = [];
          }
          prev.secondary.push(trimmed);
        }
      }
    } else {
      clusters.push({
        timeSecs: line.timeSecs,
        primary: trimmed,
      });
    }
    prevTimeSecs = line.timeSecs;
  }

  return clusters;
}

function findActiveClusterIndex(clusters: LyricCluster[], positionSecs: number): number {
  const len = clusters.length;
  if (len === 0) return -1;
  const effectivePos = positionSecs + 0.15;
  if (effectivePos < clusters[0].timeSecs) return -1;

  let lo = 0;
  let hi = len - 1;
  let ans = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    if (clusters[mid].timeSecs <= effectivePos) {
      ans = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return ans;
}

function resolveLyricSourceLabel(source?: string | null): string | null {
  if (!source) return null;
  if (source === 'lrcFile') return '外挂 .lrc';
  if (source === 'embedded') return '内嵌标签';
  if (source === 'onlineCache') return '在线匹配';
  const trimmed = source.trim();
  return trimmed || null;
}

function formatLyricOffsetLabel(offsetMs: number): string {
  const secs = offsetMs / 1000;
  if (Math.abs(secs) < 0.001) return '0.0s';
  return `${secs > 0 ? '+' : ''}${secs.toFixed(1)}s`;
}

function resolveRipLogBadgeClass(badge: string): string {
  if (badge.includes('异常')) {
    return 'bg-amber-500/10 border-amber-500/30 text-amber-300';
  }
  if (badge.includes('AccurateRip') || badge.includes('无读取错误')) {
    return 'bg-emerald-500/10 border-emerald-500/25 text-emerald-300';
  }
  return 'bg-white/[0.05] border-white/[0.1] text-[#9BA1AE]';
}

function extractQueryParam(rawUrl: string | null | undefined, paramName: string): string | null {
  if (!rawUrl || !rawUrl.trim()) return null;
  const trimmed = rawUrl.trim();
  try {
    const parsed = new URL(trimmed, 'http://localhost');
    const val = parsed.searchParams.get(paramName);
    if (val && val.trim()) return val.trim();
  } catch {
    // Fallback regex parsing for non-standard query strings
  }
  const escaped = paramName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = trimmed.match(new RegExp(`[?&]${escaped}=([^&#]+)`));
  if (!match?.[1]) return null;
  try {
    const decoded = decodeURIComponent(match[1]).trim();
    return decoded || null;
  } catch {
    return match[1].trim() || null;
  }
}

function unwrapLanAlbumId(album: DapAlbum): string {
  const folderObj = (album.folderObjectId || '').trim();
  if (folderObj.startsWith(LAN_ALBUM_OBJECT_PREFIX)) {
    const rest = folderObj.slice(LAN_ALBUM_OBJECT_PREFIX.length);
    const sepIdx = rest.indexOf('::');
    const rawId = (sepIdx >= 0 ? rest.slice(0, sepIdx) : rest).trim();
    if (rawId) return rawId;
  }
  return album.id;
}

function normalizeSlashPath(path: string): string {
  return path.replace(/\\/g, '/').replace(/^\/+|\/+$/g, '').toLowerCase();
}

function resolveRemoteAlbumId(
  snapshot: LanNowPlayingSnapshot | null,
  currentTrack: HandoffTrackDescriptor | null,
  dapAlbums: readonly DapAlbum[],
  deviceId: string | null,
): string | null {
  const fromCoverUrl = extractQueryParam(snapshot?.coverUrl, 'albumId');
  if (fromCoverUrl) return fromCoverUrl;

  const fromStreamUrl = extractQueryParam(currentTrack?.streamUrl, 'albumId');
  if (fromStreamUrl) return fromStreamUrl;

  if (!currentTrack || dapAlbums.length === 0) return null;

  const deviceAlbums = deviceId
    ? dapAlbums.filter((a) => a.deviceId === deviceId)
    : [];
  const candidates = deviceAlbums.length > 0 ? deviceAlbums : dapAlbums;

  const trackRel = normalizeSlashPath(currentTrack.relativePath || '');
  if (trackRel) {
    let bestMatch: DapAlbum | null = null;
    let bestLen = -1;
    for (const album of candidates) {
      const albumRel = normalizeSlashPath(album.relativePath || '');
      if (!albumRel) continue;
      if (trackRel === albumRel || trackRel.startsWith(`${albumRel}/`)) {
        if (albumRel.length > bestLen) {
          bestMatch = album;
          bestLen = albumRel.length;
        }
      }
    }
    if (bestMatch) {
      return unwrapLanAlbumId(bestMatch);
    }
  }

  const targetAlbum = (currentTrack.album || '').trim().toLowerCase();
  const targetArtist = (currentTrack.artist || '').trim().toLowerCase();
  if (!targetAlbum) return null;

  if (targetArtist) {
    const exactBoth = candidates.find(
      (a) =>
        a.title.trim().toLowerCase() === targetAlbum &&
        a.artist.trim().toLowerCase() === targetArtist,
    );
    if (exactBoth) return unwrapLanAlbumId(exactBoth);
  }

  const titleMatch = candidates.find((a) => a.title.trim().toLowerCase() === targetAlbum);
  if (titleMatch) return unwrapLanAlbumId(titleMatch);

  return null;
}

function isPdfBookletItem(file: RemoteBookletFileItem): boolean {
  const kind = (file.kind || '').toLowerCase();
  const mime = (file.mimeType || '').toLowerCase();
  const name = (file.fileName || '').toLowerCase();
  return kind === 'pdf' || mime.includes('pdf') || name.endsWith('.pdf');
}

function isImageBookletItem(file: RemoteBookletFileItem): boolean {
  const kind = (file.kind || '').toLowerCase();
  const mime = (file.mimeType || '').toLowerCase();
  return kind === 'image' || mime.startsWith('image/');
}

export const WirelessRemoteDrawer: React.FC<WirelessRemoteDrawerProps> = ({
  open,
  deviceId,
  deviceName,
  onClose,
}) => {
  const sendDapRemoteTransport = useAppStore((s) => s.sendDapRemoteTransport);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);

  const [remoteTab, setRemoteTab] = useState<RemoteTab>('controls');
  const [snapshot, setSnapshot] = useState<LanNowPlayingSnapshot | null>(null);
  const [initialLoading, setInitialLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [pollError, setPollError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [failedCoverSrc, setFailedCoverSrc] = useState<string | null>(null);

  // Local scrub preview state so 1.5s polling never fights user drag
  const [isDragging, setIsDragging] = useState(false);
  const [dragPositionSecs, setDragPositionSecs] = useState<number | null>(null);
  const [pendingSeekSecs, setPendingSeekSecs] = useState<number | null>(null);

  // HiRes Remote v2: Live Synced Lyrics state
  const [lyricsData, setLyricsData] = useState<RemoteLyricsResponse | null>(null);
  const [lyricsLoading, setLyricsLoading] = useState(false);
  const [lyricsError, setLyricsError] = useState<string | null>(null);
  const [lyricsReloadTick, setLyricsReloadTick] = useState(0);
  const [autoScrollPaused, setAutoScrollPaused] = useState(false);

  // HiRes Remote v2: Digital Booklet & Rip Logs state
  const [bookletData, setBookletData] = useState<RemoteBookletCatalog | null>(null);
  const [bookletLoading, setBookletLoading] = useState(false);
  const [bookletError, setBookletError] = useState<string | null>(null);
  const [bookletReloadTick, setBookletReloadTick] = useState(0);
  const [previewPdfIndex, setPreviewPdfIndex] = useState<number | null>(null);
  const [lightboxImageIndex, setLightboxImageIndex] = useState<number | null>(null);
  const [selectedRipLogIndex, setSelectedRipLogIndex] = useState(0);
  const [copiedRipLog, setCopiedRipLog] = useState(false);

  const drawerRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const deviceIdRef = useRef(deviceId);
  const inFlightPollRef = useRef(false);
  const activeCommandsRef = useRef(0);
  const snapshotSeqRef = useRef(0);
  const isDraggingRef = useRef(false);
  const dragPositionRef = useRef<number | null>(null);

  const lyricsSeqRef = useRef(0);
  const lyricsFetchedKeyRef = useRef<string | null>(null);
  const lyricsContainerRef = useRef<HTMLDivElement | null>(null);
  const lyricClusterRefs = useRef<Record<number, HTMLButtonElement | null>>({});
  const lyricsPauseTimerRef = useRef<number | null>(null);
  const initialScrolledTrackKeyRef = useRef<string | null>(null);

  const bookletSeqRef = useRef(0);
  const bookletFetchedKeyRef = useRef<string | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  openRef.current = open;
  deviceIdRef.current = deviceId;

  const clearLyricsPauseTimer = useCallback(() => {
    if (lyricsPauseTimerRef.current !== null) {
      window.clearTimeout(lyricsPauseTimerRef.current);
      lyricsPauseTimerRef.current = null;
    }
  }, []);

  const clearCopyTimer = useCallback(() => {
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearLyricsPauseTimer();
      clearCopyTimer();
    };
  }, [clearLyricsPauseTimer, clearCopyTimer]);

  // Reset transient state cleanly when closed or target device changes
  useEffect(() => {
    isDraggingRef.current = false;
    dragPositionRef.current = null;
    clearLyricsPauseTimer();
    clearCopyTimer();
    if (!open || !deviceId) {
      setRemoteTab('controls');
      setInitialLoading(false);
      setRefreshing(false);
      setPollError(null);
      setBusyAction(null);
      setIsDragging(false);
      setDragPositionSecs(null);
      setPendingSeekSecs(null);
      setLyricsData(null);
      setLyricsLoading(false);
      setLyricsError(null);
      setAutoScrollPaused(false);
      setBookletData(null);
      setBookletLoading(false);
      setBookletError(null);
      setPreviewPdfIndex(null);
      setLightboxImageIndex(null);
      setSelectedRipLogIndex(0);
      setCopiedRipLog(false);
      lyricsFetchedKeyRef.current = null;
      bookletFetchedKeyRef.current = null;
      initialScrolledTrackKeyRef.current = null;
      if (!deviceId) {
        setSnapshot(null);
      }
      return;
    }
    setSnapshot(null);
    setFailedCoverSrc(null);
    setPollError(null);
    setIsDragging(false);
    setDragPositionSecs(null);
    setPendingSeekSecs(null);
    setLyricsData(null);
    setLyricsError(null);
    setBookletData(null);
    setBookletError(null);
    setPreviewPdfIndex(null);
    setLightboxImageIndex(null);
    setSelectedRipLogIndex(0);
    setCopiedRipLog(false);
    lyricsFetchedKeyRef.current = null;
    bookletFetchedKeyRef.current = null;
    initialScrolledTrackKeyRef.current = null;
  }, [open, deviceId, clearLyricsPauseTimer, clearCopyTimer]);

  // STRICT ZERO-OVERHEAD POLLING DISCIPLINE:
  // Only polls while open && deviceId; clears interval immediately on close or unmount.
  useEffect(() => {
    if (!open || !deviceId) {
      inFlightPollRef.current = false;
      return;
    }

    let cancelled = false;
    inFlightPollRef.current = false;

    const pollOnce = async (isInitial: boolean) => {
      if (cancelled || !mountedRef.current || !openRef.current || deviceIdRef.current !== deviceId) {
        return;
      }
      if (inFlightPollRef.current || activeCommandsRef.current > 0) return;
      inFlightPollRef.current = true;
      const reqSeq = snapshotSeqRef.current;

      if (isInitial) {
        setInitialLoading(true);
      }

      try {
        const next = await tauriApi.handoffGetPlayerNowPlaying(deviceId);
        if (
          cancelled ||
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId
        ) {
          return;
        }
        // Ignore stale poll result if a transport command updated snapshot more recently
        if (snapshotSeqRef.current === reqSeq && activeCommandsRef.current === 0) {
          setSnapshot(next);
          setPollError(null);
          setPendingSeekSecs(null);
        }
      } catch (err) {
        if (
          cancelled ||
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId
        ) {
          return;
        }
        setPollError(parseIpcError(err).message);
      } finally {
        inFlightPollRef.current = false;
        if (mountedRef.current && !cancelled && isInitial) {
          setInitialLoading(false);
        }
      }
    };

    void pollOnce(true);
    const intervalId = window.setInterval(() => {
      void pollOnce(false);
    }, 1500);

    return () => {
      cancelled = true;
      inFlightPollRef.current = false;
      window.clearInterval(intervalId);
    };
  }, [open, deviceId]);

  const currentTrack = snapshot?.currentTrack ?? null;
  const currentTrackId = currentTrack?.id ?? null;
  const queue = snapshot?.queue ?? [];

  const resolvedRemoteAlbumId = useMemo(
    () => resolveRemoteAlbumId(snapshot, currentTrack, dapAlbums, deviceId),
    [snapshot, currentTrack, dapAlbums, deviceId],
  );

  // Fetch remote synced lyrics when on 'lyrics' tab and current track changes
  useEffect(() => {
    if (!open || !deviceId || remoteTab !== 'lyrics') return;
    if (!currentTrackId) {
      setLyricsData(null);
      setLyricsLoading(false);
      setLyricsError(null);
      lyricsFetchedKeyRef.current = null;
      return;
    }

    const fetchKey = `${deviceId}::${currentTrackId}::${lyricsReloadTick}`;
    if (lyricsFetchedKeyRef.current === fetchKey) return;

    const seq = ++lyricsSeqRef.current;
    setLyricsLoading(true);
    setLyricsError(null);
    setAutoScrollPaused(false);
    clearLyricsPauseTimer();
    initialScrolledTrackKeyRef.current = null;

    void tauriApi
      .dapRemoteGetLyrics(currentTrackId, deviceId)
      .then((res) => {
        if (
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId ||
          lyricsSeqRef.current !== seq
        ) {
          return;
        }
        lyricsFetchedKeyRef.current = fetchKey;
        setLyricsData(res);
        setLyricsLoading(false);
        setLyricsError(null);
      })
      .catch((err) => {
        if (
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId ||
          lyricsSeqRef.current !== seq
        ) {
          return;
        }
        setLyricsData(null);
        setLyricsLoading(false);
        setLyricsError(parseIpcError(err).message);
      });
  }, [open, deviceId, remoteTab, currentTrackId, lyricsReloadTick, clearLyricsPauseTimer]);

  // Fetch remote booklet & rip logs when on 'booklet' tab and resolved album changes
  useEffect(() => {
    if (!open || !deviceId || remoteTab !== 'booklet') return;
    if (!resolvedRemoteAlbumId) {
      setBookletData(null);
      setBookletLoading(false);
      setBookletError(null);
      setPreviewPdfIndex(null);
      setLightboxImageIndex(null);
      setSelectedRipLogIndex(0);
      bookletFetchedKeyRef.current = null;
      return;
    }

    const fetchKey = `${deviceId}::${resolvedRemoteAlbumId}::${bookletReloadTick}`;
    if (bookletFetchedKeyRef.current === fetchKey) return;

    const seq = ++bookletSeqRef.current;
    setBookletLoading(true);
    setBookletError(null);
    setPreviewPdfIndex(null);
    setLightboxImageIndex(null);
    setSelectedRipLogIndex(0);
    setCopiedRipLog(false);

    void tauriApi
      .dapRemoteGetBooklet(resolvedRemoteAlbumId, deviceId)
      .then((res) => {
        if (
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId ||
          bookletSeqRef.current !== seq
        ) {
          return;
        }
        bookletFetchedKeyRef.current = fetchKey;
        setBookletData(res);
        setBookletLoading(false);
        setBookletError(null);
      })
      .catch((err) => {
        if (
          !mountedRef.current ||
          !openRef.current ||
          deviceIdRef.current !== deviceId ||
          bookletSeqRef.current !== seq
        ) {
          return;
        }
        setBookletData(null);
        setBookletLoading(false);
        setBookletError(parseIpcError(err).message);
      });
  }, [open, deviceId, remoteTab, resolvedRemoteAlbumId, bookletReloadTick]);

  const pdfFiles = useMemo<RemoteBookletFileItem[]>(
    () => (bookletData?.files ?? []).filter(isPdfBookletItem),
    [bookletData?.files],
  );

  const imageFiles = useMemo<RemoteBookletFileItem[]>(
    () => (bookletData?.files ?? []).filter(isImageBookletItem),
    [bookletData?.files],
  );

  const ripLogs = useMemo<RipLogItem[]>(
    () => bookletData?.ripLogs ?? [],
    [bookletData?.ripLogs],
  );

  const safeRipLogIndex =
    ripLogs.length > 0 ? Math.min(selectedRipLogIndex, ripLogs.length - 1) : 0;
  const activeRipLog = ripLogs.length > 0 ? ripLogs[safeRipLogIndex] : null;
  const activeLightboxImage =
    lightboxImageIndex !== null &&
    lightboxImageIndex >= 0 &&
    lightboxImageIndex < imageFiles.length
      ? imageFiles[lightboxImageIndex]
      : null;

  // Top-most Escape dismiss matching existing modals/drawers (closes lightbox first if open)
  useEffect(() => {
    if (!open) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (lightboxImageIndex !== null) {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          setLightboxImageIndex(null);
          return;
        }
        if (e.key === 'ArrowLeft' && imageFiles.length > 1) {
          e.preventDefault();
          e.stopPropagation();
          setLightboxImageIndex((prev) =>
            prev === null ? null : (prev - 1 + imageFiles.length) % imageFiles.length,
          );
          return;
        }
        if (e.key === 'ArrowRight' && imageFiles.length > 1) {
          e.preventDefault();
          e.stopPropagation();
          setLightboxImageIndex((prev) =>
            prev === null ? null : (prev + 1) % imageFiles.length,
          );
          return;
        }
      }
      if (e.key !== 'Escape') return;
      if (!isTopMostModal(drawerRef.current)) return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [open, onClose, lightboxImageIndex, imageFiles.length]);

  const handleManualRefresh = useCallback(async () => {
    if (!open || !deviceId || refreshing || inFlightPollRef.current) return;
    inFlightPollRef.current = true;
    setRefreshing(true);
    const reqSeq = snapshotSeqRef.current;
    try {
      const next = await tauriApi.handoffGetPlayerNowPlaying(deviceId);
      if (!mountedRef.current || !openRef.current || deviceIdRef.current !== deviceId) return;
      if (snapshotSeqRef.current === reqSeq) {
        setSnapshot(next);
        setPollError(null);
        setPendingSeekSecs(null);
      }
    } catch (err) {
      if (mountedRef.current && openRef.current && deviceIdRef.current === deviceId) {
        setPollError(parseIpcError(err).message);
      }
    } finally {
      inFlightPollRef.current = false;
      if (mountedRef.current) {
        setRefreshing(false);
      }
    }
  }, [open, deviceId, refreshing]);

  const sendCommand = useCallback(
    async (command: LanTransportCommand, actionKey: string) => {
      if (!deviceId || !openRef.current) return;
      setBusyAction(actionKey);
      activeCommandsRef.current += 1;
      snapshotSeqRef.current += 1;
      const commandSeq = snapshotSeqRef.current;
      try {
        const updated = await sendDapRemoteTransport(command, deviceId);
        if (!mountedRef.current || !openRef.current || deviceIdRef.current !== deviceId) return;
        if (updated && snapshotSeqRef.current === commandSeq) {
          setSnapshot(updated);
          setPollError(null);
        }
      } finally {
        activeCommandsRef.current = Math.max(0, activeCommandsRef.current - 1);
        if (mountedRef.current) {
          setBusyAction((cur) => (cur === actionKey ? null : cur));
          if (actionKey === 'seek') {
            setPendingSeekSecs(null);
          }
        }
      }
    },
    [deviceId, sendDapRemoteTransport],
  );

  const totalDurationSecs = useMemo(() => {
    const snapDur = snapshot?.durationSecs;
    if (typeof snapDur === 'number' && Number.isFinite(snapDur) && snapDur > 0) {
      return snapDur;
    }
    const trackDur = currentTrack?.durationSecs;
    if (typeof trackDur === 'number' && Number.isFinite(trackDur) && trackDur > 0) {
      return trackDur;
    }
    return 0;
  }, [snapshot?.durationSecs, currentTrack?.durationSecs]);

  const displayedPositionSecs = useMemo(() => {
    const raw =
      isDragging && dragPositionSecs !== null
        ? dragPositionSecs
        : pendingSeekSecs !== null
          ? pendingSeekSecs
          : (snapshot?.positionSecs ?? 0);
    if (!Number.isFinite(raw) || raw < 0) return 0;
    if (totalDurationSecs > 0) return Math.min(totalDurationSecs, raw);
    return raw;
  }, [isDragging, dragPositionSecs, pendingSeekSecs, snapshot?.positionSecs, totalDurationSecs]);

  const progressPct = useMemo(() => {
    if (totalDurationSecs <= 0) return 0;
    return Math.min(100, Math.max(0, (displayedPositionSecs / totalDurationSecs) * 100));
  }, [displayedPositionSecs, totalDurationSecs]);

  const commitSeek = useCallback(
    (explicitTarget?: number) => {
      if (!isDraggingRef.current && explicitTarget === undefined) return;
      const target = explicitTarget ?? dragPositionRef.current;
      isDraggingRef.current = false;
      dragPositionRef.current = null;
      setIsDragging(false);
      setDragPositionSecs(null);
      if (target === null || target === undefined || !Number.isFinite(target) || !deviceId) {
        return;
      }
      const clamped = Math.max(
        0,
        totalDurationSecs > 0 ? Math.min(totalDurationSecs, target) : target,
      );
      setPendingSeekSecs(clamped);
      void sendCommand({ action: 'seek', positionSecs: clamped }, 'seek');
    },
    [deviceId, totalDurationSecs, sendCommand],
  );

  // Ensure releasing pointer outside the range track still commits seek cleanly
  useEffect(() => {
    if (!isDragging) return;
    const handleWindowPointerUp = () => commitSeek();
    const handleWindowPointerCancel = () => {
      isDraggingRef.current = false;
      dragPositionRef.current = null;
      setIsDragging(false);
      setDragPositionSecs(null);
    };
    window.addEventListener('pointerup', handleWindowPointerUp);
    window.addEventListener('pointercancel', handleWindowPointerCancel);
    return () => {
      window.removeEventListener('pointerup', handleWindowPointerUp);
      window.removeEventListener('pointercancel', handleWindowPointerCancel);
    };
  }, [isDragging, commitSeek]);

  // Bilingual lyric clusters & active cluster tracking
  const lyricClusters = useMemo(
    () => groupSyncedLyrics(lyricsData?.syncedLyrics ?? []),
    [lyricsData?.syncedLyrics],
  );

  const hasBilingualLyrics = useMemo(
    () => lyricClusters.some((c) => Boolean(c.secondary && c.secondary.length > 0)),
    [lyricClusters],
  );

  const lyricOffsetMs = lyricsData?.lyricOffsetMs ?? 0;
  const activeLyricIndex = useMemo(
    () => findActiveClusterIndex(lyricClusters, displayedPositionSecs - lyricOffsetMs / 1000),
    [lyricClusters, displayedPositionSecs, lyricOffsetMs],
  );

  const scrollToLyricCluster = useCallback((index: number, behavior: ScrollBehavior) => {
    const el = lyricClusterRefs.current[index];
    if (!el) return;
    el.scrollIntoView({ behavior, block: 'center' });
  }, []);

  useEffect(() => {
    if (
      !open ||
      remoteTab !== 'lyrics' ||
      lyricClusters.length === 0 ||
      activeLyricIndex < 0 ||
      autoScrollPaused
    ) {
      return;
    }
    const trackKey = `${deviceId ?? ''}::${currentTrackId ?? ''}`;
    const isInitial = initialScrolledTrackKeyRef.current !== trackKey;
    scrollToLyricCluster(activeLyricIndex, isInitial ? 'auto' : 'smooth');
    initialScrolledTrackKeyRef.current = trackKey;
  }, [
    open,
    remoteTab,
    lyricClusters.length,
    activeLyricIndex,
    autoScrollPaused,
    deviceId,
    currentTrackId,
    scrollToLyricCluster,
  ]);

  const handleLyricsUserScroll = useCallback(() => {
    if (lyricClusters.length === 0) return;
    setAutoScrollPaused(true);
    clearLyricsPauseTimer();
    lyricsPauseTimerRef.current = window.setTimeout(() => {
      setAutoScrollPaused(false);
      lyricsPauseTimerRef.current = null;
    }, 4500);
  }, [lyricClusters.length, clearLyricsPauseTimer]);

  const handleRecenterLyrics = useCallback(() => {
    clearLyricsPauseTimer();
    setAutoScrollPaused(false);
    if (activeLyricIndex >= 0) {
      scrollToLyricCluster(activeLyricIndex, 'smooth');
    }
  }, [activeLyricIndex, clearLyricsPauseTimer, scrollToLyricCluster]);

  const handleSeekLyricCluster = useCallback(
    (cluster: LyricCluster) => {
      if (!deviceId) return;
      clearLyricsPauseTimer();
      setAutoScrollPaused(false);
      const targetSecs = Math.max(0, cluster.timeSecs);
      setPendingSeekSecs(targetSecs);
      void sendCommand({ action: 'seek', positionSecs: targetSecs }, 'seek');
    },
    [deviceId, clearLyricsPauseTimer, sendCommand],
  );

  const handleCopyRipLog = useCallback(async () => {
    if (!activeRipLog?.content) return;
    try {
      await navigator.clipboard.writeText(activeRipLog.content);
      setCopiedRipLog(true);
      clearCopyTimer();
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedRipLog(false);
        copyTimerRef.current = null;
      }, 1800);
    } catch {
      // Clipboard may be unavailable in restricted contexts
    }
  }, [activeRipLog?.content, clearCopyTimer]);

  const signalChainLine = useMemo(() => {
    const parts: string[] = [];
    const outputDev = snapshot?.outputDevice?.trim();
    const signalSummary = snapshot?.signalSummary?.trim();
    if (outputDev) parts.push(outputDev);
    if (signalSummary) {
      parts.push(signalSummary);
    } else if (currentTrack) {
      const fallbackSpec = formatAudioSpec(
        currentTrack.sampleRate,
        currentTrack.bitDepth,
        currentTrack.format,
        currentTrack.bitrateKbps,
      );
      if (fallbackSpec) parts.push(fallbackSpec);
    }
    return parts.join(' · ');
  }, [snapshot?.outputDevice, snapshot?.signalSummary, currentTrack]);

  const coverSrc = useMemo(() => resolveCoverSrc(snapshot?.coverUrl ?? null), [snapshot?.coverUrl]);
  const showCoverImage = Boolean(coverSrc && failedCoverSrc !== coverSrc);

  const loopMode = normalizeRemoteLoopMode(snapshot?.loopMode);
  const loopMeta = getLoopModeMeta(loopMode);
  const displayDeviceName = snapshot?.deviceName?.trim() || deviceName || '无线播放器';
  const artistAlbumLine = useMemo(() => {
    if (!currentTrack) return '';
    return [currentTrack.artist?.trim(), currentTrack.album?.trim()].filter(Boolean).join(' · ');
  }, [currentTrack]);

  const canSeek = Boolean(deviceId && currentTrack && totalDurationSecs > 0);
  const isBitPerfectLocked = Boolean(snapshot?.volumeLockedBitPerfect);
  const lyricSourceLabel = resolveLyricSourceLabel(lyricsData?.lyricSource);
  const hasBookletContent = pdfFiles.length > 0 || imageFiles.length > 0 || ripLogs.length > 0;

  if (!open || typeof document === 'undefined') return null;

  return createPortal(
    <div
      ref={drawerRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label={`${displayDeviceName} 无线遥控`}
      className="fixed inset-0 z-50 flex justify-end bg-black/60 backdrop-blur-[2px]"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="w-full max-w-[440px] h-full bg-[#121419] border-l border-white/[0.07] flex flex-col shadow-2xl">
        {/* Header */}
        <div className="px-5 py-4 border-b border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <Radio
              className={`w-4 h-4 shrink-0 ${
                snapshot && !pollError ? 'text-[#D4A853]' : 'text-[#636978]'
              }`}
            />
            <div className="min-w-0">
              <h3
                title={displayDeviceName}
                className="text-[15px] font-semibold text-[#ECEEF2] leading-snug truncate"
              >
                {displayDeviceName}
              </h3>
              <p className="text-[12px] text-[#9BA1AE] leading-tight mt-0.5 flex items-center gap-1.5">
                <span>无线遥控</span>
                {initialLoading ? (
                  <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                ) : snapshot && !pollError ? (
                  <span className="inline-flex items-center gap-1 text-[11px] text-emerald-300/90">
                    <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
                    <span>实时同步</span>
                  </span>
                ) : null}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-1 shrink-0">
            <button
              type="button"
              onClick={() => void handleManualRefresh()}
              disabled={refreshing || !deviceId}
              title="立即刷新播放状态"
              aria-label="刷新播放状态"
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors disabled:opacity-40"
            >
              <RefreshCw
                className={`w-4 h-4 ${refreshing ? 'animate-spin text-[#D4A853]' : ''}`}
              />
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="关闭无线遥控"
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* 3-Way Segmented Navigation Bar: Controls | Lyrics | Booklet & Logs */}
        <div className="px-5 py-2.5 border-b border-white/[0.07] bg-[#0C0D10]/50 shrink-0">
          <div
            role="tablist"
            aria-label="无线遥控视图"
            className="grid grid-cols-3 gap-1 p-1 rounded-lg bg-[#0C0D10] border border-white/[0.07]"
          >
            {(
              [
                { id: 'controls', label: '播控与队列', Icon: ListMusic },
                { id: 'lyrics', label: '实时歌词', Icon: AlignLeft },
                { id: 'booklet', label: '画册与日志', Icon: BookOpen },
              ] as const
            ).map(({ id, label, Icon }) => {
              const active = remoteTab === id;
              return (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setRemoteTab(id)}
                  className={`px-2 py-1.5 rounded-md text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors ${
                    active
                      ? 'bg-[#D4A853]/15 text-[#D4A853]'
                      : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.04]'
                  }`}
                >
                  <Icon className="w-3.5 h-3.5 shrink-0" />
                  <span className="truncate">{label}</span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Calm Connection / Poll Error Banner */}
        {pollError && (
          <div className="px-5 py-2.5 bg-rose-500/[0.08] border-b border-rose-500/20 flex items-center justify-between gap-2 shrink-0">
            <div className="flex items-center gap-2 min-w-0 text-[12px] text-rose-300">
              <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
              <span className="truncate" title={pollError}>
                {pollError}
              </span>
            </div>
            <button
              type="button"
              onClick={() => void handleManualRefresh()}
              disabled={refreshing}
              className="px-2 py-0.5 rounded bg-white/[0.06] hover:bg-white/[0.1] text-[11px] text-[#ECEEF2] shrink-0 transition-colors"
            >
              重试
            </button>
          </div>
        )}

        {/* TAB 1: Controls & Queue */}
        {remoteTab === 'controls' && (
          <>
            {/* Now Playing Hero + Scrubbable Timeline + Transport Bar */}
            <div className="px-5 py-4 border-b border-white/[0.07] space-y-4 shrink-0 bg-[#0C0D10]/45">
              {/* Hero Row */}
              <div className="flex items-center gap-4 min-w-0">
                <div className="w-20 h-20 rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden shrink-0">
                  {showCoverImage && coverSrc ? (
                    <img
                      src={coverSrc}
                      alt={currentTrack?.title || displayDeviceName}
                      decoding="async"
                      onError={() => setFailedCoverSrc(coverSrc)}
                      className="w-full h-full object-cover"
                    />
                  ) : (
                    <VinylCoverPlaceholder iconSize="sm" spinning={Boolean(snapshot?.isPlaying)} />
                  )}
                </div>

                <div className="min-w-0 flex-1 space-y-1">
                  <p
                    title={currentTrack?.title || undefined}
                    className="text-[15px] font-semibold text-[#ECEEF2] truncate leading-snug"
                  >
                    {currentTrack?.title || (initialLoading ? '正在连接播放器...' : '当前未在播放')}
                  </p>

                  {artistAlbumLine ? (
                    <p
                      title={artistAlbumLine}
                      className="text-[12px] text-[#9BA1AE] truncate leading-snug"
                    >
                      {artistAlbumLine}
                    </p>
                  ) : (
                    <p className="text-[12px] text-[#636978] truncate leading-snug">
                      {initialLoading ? '正在读取当前曲目与队列' : '可在下方队列中选择曲目起播'}
                    </p>
                  )}

                  {signalChainLine && (
                    <p
                      title={signalChainLine}
                      className="text-[11px] font-mono tabular-nums text-[#9BA1AE] truncate pt-0.5"
                    >
                      {signalChainLine}
                    </p>
                  )}

                  {isBitPerfectLocked && (
                    <div className="inline-flex items-center gap-1.5 text-[11px] font-mono tabular-nums text-[#D4A853] pt-0.5">
                      <Lock className="w-3 h-3 shrink-0" />
                      <span>0.0 dB 直通锁定</span>
                    </div>
                  )}
                </div>
              </div>

              {/* Scrubbable tabular-nums Timeline */}
              <div className="space-y-1.5">
                <input
                  type="range"
                  min={0}
                  max={totalDurationSecs > 0 ? totalDurationSecs : 1}
                  step={1}
                  value={totalDurationSecs > 0 ? Math.min(totalDurationSecs, displayedPositionSecs) : 0}
                  disabled={!canSeek}
                  aria-label="播放进度"
                  onPointerDown={() => {
                    if (!canSeek) return;
                    isDraggingRef.current = true;
                    dragPositionRef.current = displayedPositionSecs;
                    setIsDragging(true);
                    setDragPositionSecs(displayedPositionSecs);
                  }}
                  onChange={(e) => {
                    if (!canSeek) return;
                    const nextVal = Number(e.target.value);
                    if (!Number.isFinite(nextVal)) return;
                    isDraggingRef.current = true;
                    dragPositionRef.current = nextVal;
                    setIsDragging(true);
                    setDragPositionSecs(nextVal);
                  }}
                  onPointerUp={() => commitSeek()}
                  onPointerCancel={() => {
                    isDraggingRef.current = false;
                    dragPositionRef.current = null;
                    setIsDragging(false);
                    setDragPositionSecs(null);
                  }}
                  onKeyUp={(e) => {
                    if (
                      e.key === 'ArrowLeft' ||
                      e.key === 'ArrowRight' ||
                      e.key === 'Home' ||
                      e.key === 'End' ||
                      e.key === 'PageUp' ||
                      e.key === 'PageDown'
                    ) {
                      const target = Number((e.currentTarget as HTMLInputElement).value);
                      commitSeek(Number.isFinite(target) ? target : undefined);
                    }
                  }}
                  onBlur={() => {
                    if (isDraggingRef.current) {
                      commitSeek();
                    }
                  }}
                  style={{
                    background: `linear-gradient(to right, #D4A853 0%, #D4A853 ${progressPct}%, rgba(255,255,255,0.12) ${progressPct}%, rgba(255,255,255,0.12) 100%)`,
                  }}
                  className="w-full h-1.5 rounded-full appearance-none cursor-pointer accent-[#D4A853] disabled:opacity-40 disabled:cursor-not-allowed"
                />

                <div className="flex items-center justify-between text-[11px] font-mono tabular-nums">
                  <span className={isDragging ? 'text-[#D4A853]' : 'text-[#9BA1AE]'}>
                    {formatDuration(displayedPositionSecs)}
                  </span>
                  <span className="text-[#636978]">
                    {totalDurationSecs > 0 ? formatDuration(totalDurationSecs) : '--:--'}
                  </span>
                </div>
              </div>

              {/* Transport Bar */}
              <div className="flex items-center justify-between gap-2 pt-0.5">
                <button
                  type="button"
                  disabled={!deviceId || busyAction === 'loop'}
                  onClick={() =>
                    void sendCommand(
                      { action: 'setLoopMode', loopMode: getNextLoopMode(loopMode) },
                      'loop',
                    )
                  }
                  title={`循环模式：${loopMeta.label}（点击切换）`}
                  aria-label={`切换循环模式，当前为${loopMeta.label}`}
                  className={`px-2.5 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 ${
                    loopMeta.active
                      ? 'bg-[#D4A853]/12 text-[#D4A853] hover:bg-[#D4A853]/20'
                      : 'bg-[#161920] text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06]'
                  }`}
                >
                  {busyAction === 'loop' ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                  ) : loopMode === 'track' ? (
                    <Repeat1 className="w-3.5 h-3.5 shrink-0" />
                  ) : loopMode === 'shuffle' ? (
                    <Shuffle className="w-3.5 h-3.5 shrink-0" />
                  ) : (
                    <Repeat className="w-3.5 h-3.5 shrink-0" />
                  )}
                  <span>{loopMeta.shortLabel}</span>
                </button>

                <div className="flex items-center gap-2.5">
                  <button
                    type="button"
                    disabled={!deviceId || busyAction === 'prev'}
                    onClick={() => void sendCommand({ action: 'prev' }, 'prev')}
                    title="上一曲"
                    aria-label="上一曲"
                    className="w-9 h-9 rounded-full bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] flex items-center justify-center transition-colors disabled:opacity-40"
                  >
                    {busyAction === 'prev' ? (
                      <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                    ) : (
                      <SkipBack className="w-4 h-4 fill-current" />
                    )}
                  </button>

                  <button
                    type="button"
                    disabled={!deviceId || busyAction === 'toggle'}
                    onClick={() => void sendCommand({ action: 'toggle' }, 'toggle')}
                    title={snapshot?.isPlaying ? '暂停' : '播放'}
                    aria-label={snapshot?.isPlaying ? '暂停' : '播放'}
                    className="w-11 h-11 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center transition-colors disabled:opacity-45"
                  >
                    {busyAction === 'toggle' ? (
                      <Loader2 className="w-5 h-5 animate-spin" />
                    ) : snapshot?.isPlaying ? (
                      <Pause className="w-5 h-5 fill-current" />
                    ) : (
                      <Play className="w-5 h-5 fill-current ml-0.5" />
                    )}
                  </button>

                  <button
                    type="button"
                    disabled={!deviceId || busyAction === 'next'}
                    onClick={() => void sendCommand({ action: 'next' }, 'next')}
                    title="下一曲"
                    aria-label="下一曲"
                    className="w-9 h-9 rounded-full bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] flex items-center justify-center transition-colors disabled:opacity-40"
                  >
                    {busyAction === 'next' ? (
                      <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                    ) : (
                      <SkipForward className="w-4 h-4 fill-current" />
                    )}
                  </button>
                </div>

                <span className="text-[11px] font-mono tabular-nums text-[#636978] min-w-[64px] text-right">
                  {snapshot?.isPlaying ? '播放中' : currentTrack ? '已暂停' : '待机'}
                </span>
              </div>
            </div>

            {/* Remote Queue Section Header */}
            <div className="px-5 py-2.5 border-b border-white/[0.07] flex items-center justify-between gap-2 shrink-0">
              <div className="flex items-center gap-2 text-[12px] font-medium text-[#9BA1AE]">
                <ListMusic className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>播放器队列</span>
              </div>
              <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                {queue.length} 首
              </span>
            </div>

            {/* Remote Queue List */}
            <div className="flex-1 min-h-0 overflow-y-auto">
              {initialLoading && !snapshot ? (
                <div className="py-16 flex flex-col items-center justify-center gap-2 text-[#9BA1AE]">
                  <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                  <span className="text-[12px]">正在读取播放器队列...</span>
                </div>
              ) : queue.length === 0 ? (
                <div className="py-16 px-6 text-center space-y-1.5 text-[#636978]">
                  <ListMusic className="w-7 h-7 mx-auto opacity-40" />
                  <p className="text-[13px] font-medium text-[#9BA1AE]">队列为空</p>
                  <p className="text-[12px]">无线播放器当前暂无待播曲目</p>
                </div>
              ) : (
                <div className="divide-y divide-white/[0.05]">
                  {queue.map((item, idx) => {
                    const isCurrent =
                      typeof snapshot?.queueIndex === 'number'
                        ? idx === snapshot.queueIndex
                        : Boolean(currentTrack?.id && item.id === currentTrack.id);
                    const rowKey = `queue:${idx}`;
                    const isSwitching = busyAction === rowKey;
                    return (
                      <button
                        key={`${item.id || item.relativePath || item.title}-${idx}`}
                        type="button"
                        disabled={!deviceId || isSwitching}
                        onClick={() =>
                          void sendCommand({ action: 'playQueueIndex', index: idx }, rowKey)
                        }
                        className={`w-full px-5 py-2.5 flex items-center gap-3 text-left transition-colors ${
                          isCurrent
                            ? 'bg-[#D4A853]/[0.11] text-[#D4A853]'
                            : 'hover:bg-white/[0.04] text-[#ECEEF2]'
                        }`}
                      >
                        <span className="w-7 text-right font-mono text-[11px] tabular-nums shrink-0 flex items-center justify-end">
                          {isSwitching ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : isCurrent && snapshot?.isPlaying ? (
                            <Play className="w-3 h-3 fill-current text-[#D4A853]" />
                          ) : (
                            <span className={isCurrent ? 'text-[#D4A853]' : 'text-[#636978]'}>
                              {String(idx + 1).padStart(2, '0')}
                            </span>
                          )}
                        </span>

                        <div className="min-w-0 flex-1">
                          <p
                            title={item.title}
                            className={`text-[13px] font-medium truncate leading-snug ${
                              isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                            }`}
                          >
                            {item.title || '未命名曲目'}
                          </p>
                          {(item.artist || item.album) && (
                            <p
                              title={[item.artist, item.album].filter(Boolean).join(' · ')}
                              className="text-[11px] text-[#9BA1AE] truncate mt-0.5 leading-snug"
                            >
                              {item.artist || item.album}
                            </p>
                          )}
                        </div>

                        <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                          {item.durationSecs > 0 ? formatDuration(item.durationSecs) : '--:--'}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </>
        )}

        {/* TAB 2: Live Synced Bilingual Lyrics */}
        {remoteTab === 'lyrics' && (
          <div className="relative flex-1 min-h-0 flex flex-col">
            {/* Lyrics Meta Strip */}
            <div className="px-5 py-2 border-b border-white/[0.07] bg-[#0C0D10]/40 flex items-center justify-between gap-2 shrink-0 text-[11px]">
              <div className="flex items-center gap-1.5 min-w-0 font-mono tabular-nums text-[#9BA1AE] truncate">
                {lyricSourceLabel && (
                  <>
                    <span>{lyricSourceLabel}</span>
                    <span className="text-[#636978]">·</span>
                  </>
                )}
                {lyricClusters.length > 0 ? (
                  <>
                    <span>{lyricClusters.length} 句</span>
                    {hasBilingualLyrics && (
                      <>
                        <span className="text-[#636978]">·</span>
                        <span>双语</span>
                      </>
                    )}
                    {lyricOffsetMs !== 0 && (
                      <>
                        <span className="text-[#636978]">·</span>
                        <span className="text-[#D4A853]">
                          偏移 {formatLyricOffsetLabel(lyricOffsetMs)}
                        </span>
                      </>
                    )}
                  </>
                ) : (
                  <span className="font-sans text-[#636978] truncate">
                    {currentTrack?.title || '等待远端播放曲目'}
                  </span>
                )}
              </div>

              {currentTrackId && (
                <button
                  type="button"
                  disabled={lyricsLoading}
                  onClick={() => {
                    lyricsFetchedKeyRef.current = null;
                    setLyricsReloadTick((t) => t + 1);
                  }}
                  title="重新获取歌词"
                  aria-label="重新获取歌词"
                  className="p-1 rounded text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors disabled:opacity-40 shrink-0"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 ${lyricsLoading ? 'animate-spin text-[#D4A853]' : ''}`}
                  />
                </button>
              )}
            </div>

            {/* Lyrics Body */}
            {lyricsLoading ? (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-2.5 px-6 text-center">
                <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                <p className="text-[12px] text-[#9BA1AE]">正在获取远端同步歌词...</p>
              </div>
            ) : lyricsError ? (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 px-6 text-center">
                <AlertTriangle className="w-6 h-6 text-rose-400/80" />
                <div className="space-y-1">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">读取远端歌词失败</p>
                  <p className="text-[12px] text-[#9BA1AE] break-words max-w-[320px]">
                    {lyricsError}
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    lyricsFetchedKeyRef.current = null;
                    setLyricsReloadTick((t) => t + 1);
                  }}
                  className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] text-[#ECEEF2] transition-colors"
                >
                  重试
                </button>
              </div>
            ) : lyricClusters.length > 0 ? (
              <>
                <div
                  ref={lyricsContainerRef}
                  onWheel={handleLyricsUserScroll}
                  onTouchMove={handleLyricsUserScroll}
                  className="flex-1 min-h-0 overflow-y-auto px-4 pt-10 pb-24 space-y-1"
                >
                  {lyricClusters.map((cluster, idx) => {
                    const isActive = idx === activeLyricIndex;
                    const isPast = activeLyricIndex >= 0 && idx < activeLyricIndex;
                    const primaryLine = cluster.primary || '· · ·';
                    const translations = cluster.secondary ?? [];
                    return (
                      <button
                        key={`${cluster.timeSecs}-${idx}`}
                        ref={(el) => {
                          lyricClusterRefs.current[idx] = el;
                        }}
                        type="button"
                        onClick={() => handleSeekLyricCluster(cluster)}
                        className={`w-full text-left px-3.5 py-2.5 rounded-lg border transition-colors flex items-baseline gap-3 ${
                          isActive
                            ? 'bg-[#161920] border-[#D4A853]/35 text-[#ECEEF2]'
                            : isPast
                              ? 'bg-transparent border-transparent text-[#636978] hover:text-[#9BA1AE] hover:bg-white/[0.03]'
                              : 'bg-transparent border-transparent text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.03]'
                        }`}
                      >
                        <span
                          className={`text-[11px] font-mono tabular-nums shrink-0 ${
                            isActive ? 'text-[#D4A853]' : 'text-[#636978]'
                          }`}
                        >
                          {formatDuration(cluster.timeSecs)}
                        </span>
                        <span className="min-w-0 flex-1 space-y-1">
                          <span
                            className={`block leading-relaxed break-words ${
                              isActive
                                ? 'text-[15px] font-medium text-[#ECEEF2]'
                                : 'text-[13px]'
                            }`}
                          >
                            {primaryLine}
                          </span>
                          {translations.map((sec, secIdx) => (
                            <span
                              key={secIdx}
                              className={`block text-[12px] leading-relaxed break-words ${
                                isActive ? 'text-[#D4A853]/90' : 'text-[#636978]'
                              }`}
                            >
                              {sec}
                            </span>
                          ))}
                        </span>
                      </button>
                    );
                  })}
                </div>

                {autoScrollPaused && activeLyricIndex >= 0 && (
                  <button
                    type="button"
                    onClick={handleRecenterLyrics}
                    className="absolute bottom-4 right-4 px-3 py-1.5 rounded-full bg-[#161920]/95 hover:bg-[#1C2029] border border-[#D4A853]/35 text-[11px] font-medium text-[#D4A853] inline-flex items-center gap-1.5 shadow-lg transition-colors"
                  >
                    <LocateFixed className="w-3.5 h-3.5" />
                    <span>回到当前句</span>
                  </button>
                )}
              </>
            ) : lyricsData?.plainLyrics && lyricsData.plainLyrics.trim() ? (
              <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4">
                <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] p-4">
                  <pre className="font-sans text-[13px] leading-relaxed text-[#D0D5DF] whitespace-pre-wrap break-words">
                    {lyricsData.plainLyrics.trim()}
                  </pre>
                </div>
              </div>
            ) : (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-2 px-6 text-center text-[#636978]">
                <AlignLeft className="w-7 h-7 opacity-40" />
                <p className="text-[13px] font-medium text-[#9BA1AE]">当前曲目暂无同步歌词</p>
                <p className="text-[12px]">
                  {currentTrack
                    ? '远端播放器曲库中未找到此曲目的 .lrc 或内嵌歌词'
                    : '无线播放器开始播放曲目后将自动加载歌词'}
                </p>
              </div>
            )}
          </div>
        )}

        {/* TAB 3: Digital Booklet (PDF / Scans) & Rip Logs */}
        {remoteTab === 'booklet' && (
          <div className="flex-1 min-h-0 flex flex-col">
            {/* Booklet Meta Strip */}
            <div className="px-5 py-2 border-b border-white/[0.07] bg-[#0C0D10]/40 flex items-center justify-between gap-2 shrink-0 text-[11px]">
              <span
                title={bookletData?.albumTitle || currentTrack?.album || undefined}
                className="text-[#9BA1AE] truncate min-w-0"
              >
                {bookletData?.albumTitle || currentTrack?.album || '当前专辑画册与日志'}
              </span>

              {resolvedRemoteAlbumId && (
                <button
                  type="button"
                  disabled={bookletLoading}
                  onClick={() => {
                    bookletFetchedKeyRef.current = null;
                    setBookletReloadTick((t) => t + 1);
                  }}
                  title="重新获取画册与日志"
                  aria-label="重新获取画册与日志"
                  className="p-1 rounded text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors disabled:opacity-40 shrink-0"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 ${bookletLoading ? 'animate-spin text-[#D4A853]' : ''}`}
                  />
                </button>
              )}
            </div>

            {bookletLoading ? (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-2.5 px-6 text-center">
                <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                <p className="text-[12px] text-[#9BA1AE]">正在读取远端数字画册与抓轨日志...</p>
              </div>
            ) : bookletError ? (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 px-6 text-center">
                <AlertTriangle className="w-6 h-6 text-rose-400/80" />
                <div className="space-y-1">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">读取画册与日志失败</p>
                  <p className="text-[12px] text-[#9BA1AE] break-words max-w-[320px]">
                    {bookletError}
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    bookletFetchedKeyRef.current = null;
                    setBookletReloadTick((t) => t + 1);
                  }}
                  className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] text-[#ECEEF2] transition-colors"
                >
                  重试
                </button>
              </div>
            ) : !hasBookletContent ? (
              <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-2 px-6 text-center text-[#636978]">
                <BookOpen className="w-7 h-7 opacity-40" />
                <p className="text-[13px] font-medium text-[#9BA1AE]">当前专辑暂无画册或抓轨日志</p>
                <p className="text-[12px]">
                  {resolvedRemoteAlbumId
                    ? '该专辑目录下未发现 PDF 画册、内页扫图或 EAC / XLD 日志'
                    : '无线播放器开始播放专辑曲目后将自动检索画册资源'}
                </p>
              </div>
            ) : (
              <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4 space-y-5">
                {/* Sub-section 1: Digital PDF Booklets */}
                {pdfFiles.length > 0 && (
                  <section className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <h4 className="text-[12px] font-semibold text-[#ECEEF2] inline-flex items-center gap-1.5">
                        <FileText className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>数字内页画册（PDF）</span>
                      </h4>
                      <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                        {pdfFiles.length} 份
                      </span>
                    </div>

                    <div className="space-y-2">
                      {pdfFiles.map((file, idx) => {
                        const isPreviewing = previewPdfIndex === idx;
                        return (
                          <div
                            key={`${file.index}-${file.fileName}`}
                            className="rounded-lg bg-[#161920] border border-white/[0.07] overflow-hidden"
                          >
                            <div className="px-3 py-2.5 flex items-center justify-between gap-2.5">
                              <button
                                type="button"
                                onClick={() => void openExternalUrl(file.url)}
                                title={`在浏览器/阅读器中打开 ${file.fileName}`}
                                className="min-w-0 flex-1 text-left group"
                              >
                                <p className="text-[12px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] truncate transition-colors">
                                  {file.fileName}
                                </p>
                                <p className="text-[11px] font-mono tabular-nums text-[#636978] mt-0.5">
                                  PDF · {formatBytes(file.sizeBytes)}
                                </p>
                              </button>

                              <div className="flex items-center gap-1.5 shrink-0">
                                <button
                                  type="button"
                                  onClick={() =>
                                    setPreviewPdfIndex((cur) => (cur === idx ? null : idx))
                                  }
                                  className={`px-2 py-1 rounded-md text-[11px] font-medium inline-flex items-center gap-1 transition-colors ${
                                    isPreviewing
                                      ? 'bg-[#D4A853]/15 text-[#D4A853]'
                                      : 'bg-white/[0.05] hover:bg-white/[0.1] text-[#9BA1AE] hover:text-[#ECEEF2]'
                                  }`}
                                >
                                  {isPreviewing ? (
                                    <EyeOff className="w-3 h-3" />
                                  ) : (
                                    <Eye className="w-3 h-3" />
                                  )}
                                  <span>{isPreviewing ? '收起' : '预览'}</span>
                                </button>
                                <button
                                  type="button"
                                  onClick={() => void openExternalUrl(file.url)}
                                  title="外部打开 PDF"
                                  aria-label={`外部打开 ${file.fileName}`}
                                  className="p-1.5 rounded-md bg-white/[0.05] hover:bg-white/[0.1] text-[#9BA1AE] hover:text-[#D4A853] transition-colors"
                                >
                                  <ExternalLink className="w-3.5 h-3.5" />
                                </button>
                              </div>
                            </div>

                            {isPreviewing && (
                              <div className="border-t border-white/[0.07] bg-[#0C0D10]">
                                <iframe
                                  src={file.url}
                                  title={file.fileName}
                                  className="w-full h-[360px] border-0 bg-[#0C0D10]"
                                />
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </section>
                )}

                {/* Sub-section 2: Booklet Scan Images */}
                {imageFiles.length > 0 && (
                  <section className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <h4 className="text-[12px] font-semibold text-[#ECEEF2] inline-flex items-center gap-1.5">
                        <ImageIcon className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>内页扫图</span>
                      </h4>
                      <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                        {imageFiles.length} 张
                      </span>
                    </div>

                    <div className="grid grid-cols-2 gap-2.5">
                      {imageFiles.map((img, idx) => (
                        <button
                          key={`${img.index}-${img.fileName}`}
                          type="button"
                          onClick={() => setLightboxImageIndex(idx)}
                          className="group rounded-lg bg-[#0C0D10] border border-white/[0.07] hover:border-[#D4A853]/45 overflow-hidden text-left transition-colors"
                        >
                          <div className="aspect-[4/3] bg-[#0C0D10] overflow-hidden">
                            <img
                              src={img.url}
                              alt={img.fileName}
                              loading="lazy"
                              decoding="async"
                              className="w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300"
                            />
                          </div>
                          <div className="px-2.5 py-1.5 bg-[#161920] border-t border-white/[0.05]">
                            <p
                              title={img.fileName}
                              className="text-[11px] text-[#ECEEF2] truncate"
                            >
                              {img.fileName}
                            </p>
                            <p className="text-[11px] font-mono tabular-nums text-[#636978]">
                              {formatBytes(img.sizeBytes)}
                            </p>
                          </div>
                        </button>
                      ))}
                    </div>
                  </section>
                )}

                {/* Sub-section 3: Rip Logs */}
                {ripLogs.length > 0 && activeRipLog && (
                  <section className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <h4 className="text-[12px] font-semibold text-[#ECEEF2] inline-flex items-center gap-1.5">
                        <FileText className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>抓轨日志</span>
                      </h4>
                      <button
                        type="button"
                        onClick={() => void handleCopyRipLog()}
                        className="px-2 py-0.5 rounded-md bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[11px] text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                      >
                        {copiedRipLog ? (
                          <Check className="w-3 h-3 text-emerald-400" />
                        ) : (
                          <Copy className="w-3 h-3 text-[#D4A853]" />
                        )}
                        <span>{copiedRipLog ? '已复制' : '复制日志'}</span>
                      </button>
                    </div>

                    {ripLogs.length > 1 && (
                      <div className="flex items-center gap-1.5 flex-wrap">
                        {ripLogs.map((log, idx) => {
                          const active = idx === safeRipLogIndex;
                          return (
                            <button
                              key={`${log.fileName}-${idx}`}
                              type="button"
                              onClick={() => {
                                setSelectedRipLogIndex(idx);
                                setCopiedRipLog(false);
                              }}
                              title={log.fileName}
                              className={`px-2 py-1 rounded-md border text-[11px] font-mono max-w-full truncate transition-colors ${
                                active
                                  ? 'bg-[#D4A853]/15 border-[#D4A853]/35 text-[#D4A853]'
                                  : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                              }`}
                            >
                              {log.fileName}
                            </button>
                          );
                        })}
                      </div>
                    )}

                    <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                      <span className="text-[#ECEEF2] font-medium">
                        {activeRipLog.toolHint || 'Rip Log'}
                      </span>
                      <span className="text-[#636978]">·</span>
                      <span>{activeRipLog.encoding || 'UTF-8'}</span>
                      <span className="text-[#636978]">·</span>
                      <span>{formatBytes(activeRipLog.sizeBytes)}</span>
                      {activeRipLog.summaryBadge && activeRipLog.summaryBadge.trim() && (
                        <span
                          className={`px-1.5 py-0.5 rounded border font-sans text-[11px] font-medium ${resolveRipLogBadgeClass(
                            activeRipLog.summaryBadge.trim(),
                          )}`}
                        >
                          {activeRipLog.summaryBadge.trim()}
                        </span>
                      )}
                    </div>

                    <pre className="font-mono text-[11px] leading-relaxed text-[#D0D5DF] bg-[#0C0D10] border border-white/[0.07] rounded-lg p-3 overflow-auto max-h-[340px] whitespace-pre-wrap break-words">
                      {activeRipLog.content}
                    </pre>
                  </section>
                )}
              </div>
            )}
          </div>
        )}

        {/* Slim Couch Reading Mini-Transport Strip when viewing Lyrics or Booklet */}
        {remoteTab !== 'controls' && currentTrack && (
          <div className="px-4 py-2.5 border-t border-white/[0.07] bg-[#0C0D10]/85 flex items-center justify-between gap-3 shrink-0">
            <div className="min-w-0 flex-1">
              <p
                title={currentTrack.title}
                className="text-[12px] font-medium text-[#ECEEF2] truncate"
              >
                {currentTrack.title}
              </p>
              <p className="text-[11px] font-mono tabular-nums text-[#636978]">
                {formatDuration(displayedPositionSecs)} /{' '}
                {totalDurationSecs > 0 ? formatDuration(totalDurationSecs) : '--:--'}
              </p>
            </div>

            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                disabled={!deviceId || busyAction === 'prev'}
                onClick={() => void sendCommand({ action: 'prev' }, 'prev')}
                aria-label="上一曲"
                className="w-7 h-7 rounded-full bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] flex items-center justify-center transition-colors disabled:opacity-40"
              >
                <SkipBack className="w-3.5 h-3.5 fill-current" />
              </button>
              <button
                type="button"
                disabled={!deviceId || busyAction === 'toggle'}
                onClick={() => void sendCommand({ action: 'toggle' }, 'toggle')}
                aria-label={snapshot?.isPlaying ? '暂停' : '播放'}
                className="w-8 h-8 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center transition-colors disabled:opacity-45"
              >
                {busyAction === 'toggle' ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : snapshot?.isPlaying ? (
                  <Pause className="w-3.5 h-3.5 fill-current" />
                ) : (
                  <Play className="w-3.5 h-3.5 fill-current ml-0.5" />
                )}
              </button>
              <button
                type="button"
                disabled={!deviceId || busyAction === 'next'}
                onClick={() => void sendCommand({ action: 'next' }, 'next')}
                aria-label="下一曲"
                className="w-7 h-7 rounded-full bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] flex items-center justify-center transition-colors disabled:opacity-40"
              >
                <SkipForward className="w-3.5 h-3.5 fill-current" />
              </button>
            </div>
          </div>
        )}
      </div>

      {/* Inline Full-Viewport Lightbox for Booklet Scan Images */}
      {activeLightboxImage && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label={activeLightboxImage.fileName}
          className="fixed inset-0 z-[60] bg-black/90 backdrop-blur-sm flex flex-col"
          onClick={(e) => {
            e.stopPropagation();
            if (e.target === e.currentTarget) {
              setLightboxImageIndex(null);
            }
          }}
        >
          <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#0C0D10]/90 flex items-center justify-between gap-3 shrink-0">
            <div className="flex items-center gap-2.5 min-w-0">
              <span className="text-[12px] font-mono tabular-nums text-[#D4A853] shrink-0">
                {(lightboxImageIndex ?? 0) + 1} / {imageFiles.length}
              </span>
              <span
                title={activeLightboxImage.fileName}
                className="text-[13px] font-medium text-[#ECEEF2] truncate"
              >
                {activeLightboxImage.fileName}
              </span>
              <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                {formatBytes(activeLightboxImage.sizeBytes)}
              </span>
            </div>

            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                onClick={() => void openExternalUrl(activeLightboxImage.url)}
                className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
              >
                <ExternalLink className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>原图打开</span>
              </button>
              <button
                type="button"
                onClick={() => setLightboxImageIndex(null)}
                aria-label="关闭大图预览"
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.08] transition-colors"
              >
                <X className="w-4 h-4" />
              </button>
            </div>
          </div>

          <div
            className="relative flex-1 min-h-0 flex items-center justify-center p-6"
            onClick={(e) => {
              if (e.target === e.currentTarget) {
                setLightboxImageIndex(null);
              }
            }}
          >
            {imageFiles.length > 1 && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setLightboxImageIndex((prev) =>
                    prev === null ? null : (prev - 1 + imageFiles.length) % imageFiles.length,
                  );
                }}
                aria-label="上一张扫图"
                className="absolute left-4 top-1/2 -translate-y-1/2 w-10 h-10 rounded-full bg-[#121419]/90 hover:bg-[#161920] border border-white/[0.09] text-[#ECEEF2] flex items-center justify-center transition-colors"
              >
                <ChevronLeft className="w-5 h-5" />
              </button>
            )}

            <img
              src={activeLightboxImage.url}
              alt={activeLightboxImage.fileName}
              className="max-w-full max-h-full object-contain rounded-lg border border-white/[0.07] shadow-2xl"
            />

            {imageFiles.length > 1 && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  setLightboxImageIndex((prev) =>
                    prev === null ? null : (prev + 1) % imageFiles.length,
                  );
                }}
                aria-label="下一张扫图"
                className="absolute right-4 top-1/2 -translate-y-1/2 w-10 h-10 rounded-full bg-[#121419]/90 hover:bg-[#161920] border border-white/[0.09] text-[#ECEEF2] flex items-center justify-center transition-colors"
              >
                <ChevronRight className="w-5 h-5" />
              </button>
            )}
          </div>
        </div>
      )}
    </div>,
    document.body,
  );
};
