import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  Check,
  CheckCircle2,
  Disc3,
  FileAudio,
  FolderOpen,
  HardDrive,
  Library,
  Loader2,
  RefreshCw,
  Smartphone,
  Square,
  X,
} from 'lucide-react';
import {
  formatBytes,
  formatDuration,
  parseIpcError,
  pickFolder,
  sanitizeWindowsName,
  tauriApi,
} from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';
import type {
  OpticalRipRequest,
  OpticalRipResult,
  OpticalTrack,
} from '../../types/ipc';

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

const CDDA_SECTOR_BYTES = 2352;
const CDDA_BYTES_PER_SEC = 176_400;
const WAV_HEADER_BYTES = 44;

function padTrackNo(n: number): string {
  return String(Math.max(0, Math.floor(n))).padStart(2, '0');
}

function buildOutputFolderPreview(
  artist: string | undefined,
  albumTitle: string | undefined,
  isAudioCd: boolean,
): string {
  const safeArtist = sanitizeWindowsName(artist || '') || 'Unknown Artist';
  const safeAlbum =
    sanitizeWindowsName(albumTitle || '') || (isAudioCd ? 'Audio CD' : 'Optical Disc');
  const suffix = isAudioCd ? '[CD-DA]' : '[Optical Import]';
  return `${safeArtist} - ${safeAlbum} ${suffix}`;
}

function joinWindowsPath(rootDir: string, childFolder: string): string {
  const trimmed = rootDir.trim().replace(/[\\/]+$/, '');
  if (!trimmed) return childFolder;
  const sep = trimmed.includes('/') && !trimmed.includes('\\') ? '/' : '\\';
  return `${trimmed}${sep}${childFolder}`;
}

function formatTrackSpecTag(track: OpticalTrack, isAudioCd: boolean): string {
  const rawFmt = (track.format || '').trim();
  if (rawFmt) return rawFmt.toUpperCase();
  return isAudioCd ? 'CD-DA' : 'LOSSLESS';
}

function formatSampleSpec(track: OpticalTrack): string | null {
  const sr = track.sampleRate || 0;
  const bd = track.bitDepth || 0;
  if (sr <= 0 && bd <= 0) return null;
  const khz =
    sr >= 1_000_000
      ? `${(sr / 1_000_000).toFixed(1)}MHz`
      : sr > 0
        ? sr % 1000 === 0
          ? `${sr / 1000}kHz`
          : `${(sr / 1000).toFixed(1)}kHz`
        : '';
  if (bd > 0 && khz) return `${bd}-bit / ${khz}`;
  if (khz) return khz;
  return `${bd}-bit`;
}

export const OpticalRipModal: React.FC = () => {
  const opticalRipModalOpen = useAppStore((s) => s.opticalRipModalOpen);
  const opticalRipPreselectedTracks = useAppStore((s) => s.opticalRipPreselectedTracks);
  const opticalSnapshot = useAppStore((s) => s.opticalSnapshot);
  const opticalRipProgress = useAppStore((s) => s.opticalRipProgress);
  const dapConnected = useAppStore((s) => Boolean(s.dapSnapshot.device?.connected));
  const dapDeviceName = useAppStore((s) => s.dapSnapshot.device?.name ?? '播放器');
  const defaultRipTargetDir = useAppStore(
    (s) => s.settings.opticalRipTargetDir || s.settings.defaultDownloadDir,
  );
  const closeOpticalRipModal = useAppStore((s) => s.closeOpticalRipModal);
  const startOpticalRip = useAppStore((s) => s.startOpticalRip);
  const cancelOpticalRip = useAppStore((s) => s.cancelOpticalRip);
  const refreshOpticalStatus = useAppStore((s) => s.refreshOpticalStatus);
  const opticalLoading = useAppStore((s) => s.opticalLoading);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const setFocusLibraryAlbumId = useAppStore((s) => s.setFocusLibraryAlbumId);

  const [selectedTrackNos, setSelectedTrackNos] = useState<number[]>([]);
  const [activeRipTrackNos, setActiveRipTrackNos] = useState<number[]>([]);
  const [customTargetDir, setCustomTargetDir] = useState<string | null>(null);
  const [secureDoubleRead, setSecureDoubleRead] = useState<boolean>(true);
  const [syncToDap, setSyncToDap] = useState<boolean>(false);
  const [pickingFolder, setPickingFolder] = useState<boolean>(false);
  const [submitting, setSubmitting] = useState<boolean>(false);
  const [cancelling, setCancelling] = useState<boolean>(false);
  const [ripResult, setRipResult] = useState<OpticalRipResult | null>(null);
  const [cancelledResult, setCancelledResult] = useState<OpticalRipResult | null>(null);
  const [ripError, setRipError] = useState<string | null>(null);
  const [lastRipContext, setLastRipContext] = useState<{
    isAudioCd: boolean;
    secureDoubleRead: boolean;
    syncToDap: boolean;
  }>({
    isAudioCd: true,
    secureDoubleRead: true,
    syncToDap: false,
  });

  const wasModalOpenRef = useRef<boolean>(false);
  const modalRef = useRef<HTMLDivElement | null>(null);

  const discState = opticalSnapshot?.state ?? 'noDrive';
  const isAudioCd = discState === 'audioCd';
  const isDataDisc = discState === 'dataDisc';
  const hasLoadedDisc = (isAudioCd || isDataDisc) && (opticalSnapshot?.tracks?.length ?? 0) > 0;
  const tracks = useMemo<OpticalTrack[]>(
    () => opticalSnapshot?.tracks ?? [],
    [opticalSnapshot?.tracks],
  );

  const isRipping =
    submitting ||
    Boolean(opticalRipProgress?.running) ||
    Boolean(opticalSnapshot?.ripping);

  // Clear local cancelling indicator once active ripping stops
  useEffect(() => {
    if (!isRipping) {
      setCancelling(false);
    }
  }, [isRipping]);

  // If DAP disconnects while option was checked, keep toggle state safe
  useEffect(() => {
    if (!dapConnected && syncToDap) {
      setSyncToDap(false);
    }
  }, [dapConnected, syncToDap]);

  // Initialize checklist & reset previous finished summary when opening modal for a fresh rip
  useEffect(() => {
    const justOpened = opticalRipModalOpen && !wasModalOpenRef.current;
    wasModalOpenRef.current = opticalRipModalOpen;

    if (!opticalRipModalOpen) return;
    if (!justOpened) return;

    // If a background rip is actively running, re-opening the modal shows live telemetry directly
    if (isRipping) return;

    setRipResult(null);
    setCancelledResult(null);
    setRipError(null);
    setCustomTargetDir(null);
    setSecureDoubleRead(true);

    const allNos = tracks.map((t) => t.trackNo);
    if (opticalRipPreselectedTracks && opticalRipPreselectedTracks.length > 0) {
      const preSet = new Set(opticalRipPreselectedTracks);
      const filtered = allNos.filter((no) => preSet.has(no));
      setSelectedTrackNos(filtered.length > 0 ? filtered : allNos);
    } else {
      setSelectedTrackNos(allNos);
    }
  }, [opticalRipModalOpen, isRipping, opticalRipPreselectedTracks, tracks]);

  // Keep track selection synchronized if disc tracks load right after modal opens (when idle)
  useEffect(() => {
    if (!opticalRipModalOpen || isRipping || ripResult) return;
    if (tracks.length === 0) {
      if (selectedTrackNos.length > 0) setSelectedTrackNos([]);
      return;
    }
    const validSet = new Set(tracks.map((t) => t.trackNo));
    const currentValid = selectedTrackNos.filter((no) => validSet.has(no));
    if (selectedTrackNos.length > 0 && currentValid.length === 0) {
      setSelectedTrackNos(tracks.map((t) => t.trackNo));
    }
  }, [opticalRipModalOpen, isRipping, ripResult, tracks, selectedTrackNos]);

  // Escape intercepts in capture phase; closes modal only when idle and top-most
  useEffect(() => {
    if (!opticalRipModalOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isRipping) {
          closeOpticalRipModal();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [opticalRipModalOpen, isRipping, closeOpticalRipModal]);

  const selectedSet = useMemo(() => new Set(selectedTrackNos), [selectedTrackNos]);

  const sortedSelectedNos = useMemo(() => {
    const orderMap = new Map<number, number>();
    tracks.forEach((t, idx) => orderMap.set(t.trackNo, idx));
    return [...selectedTrackNos]
      .filter((no) => orderMap.has(no))
      .sort((a, b) => (orderMap.get(a) ?? 0) - (orderMap.get(b) ?? 0));
  }, [selectedTrackNos, tracks]);

  const { selectedDurationSecs, estimatedBytes } = useMemo(() => {
    if (tracks.length === 0 || selectedSet.size === 0) {
      return { selectedDurationSecs: 0, estimatedBytes: 0 };
    }
    let dur = 0;
    let cddaBytes = 0;
    let totalDiscDur = 0;

    for (const track of tracks) {
      const d = Number.isFinite(track.durationSecs) && track.durationSecs > 0 ? track.durationSecs : 0;
      totalDiscDur += d;
      if (selectedSet.has(track.trackNo)) {
        dur += d;
        if (track.sectorCount > 0) {
          cddaBytes += track.sectorCount * CDDA_SECTOR_BYTES + WAV_HEADER_BYTES;
        } else {
          cddaBytes += Math.round(d * CDDA_BYTES_PER_SEC) + WAV_HEADER_BYTES;
        }
      }
    }

    if (isAudioCd) {
      return { selectedDurationSecs: dur, estimatedBytes: cddaBytes };
    }

    const discBytes = opticalSnapshot?.totalBytes ?? 0;
    if (discBytes > 0) {
      if (selectedSet.size === tracks.length) {
        return { selectedDurationSecs: dur, estimatedBytes: discBytes };
      }
      const ratio = totalDiscDur > 0 ? Math.min(1, dur / totalDiscDur) : selectedSet.size / tracks.length;
      return { selectedDurationSecs: dur, estimatedBytes: Math.round(discBytes * ratio) };
    }

    return { selectedDurationSecs: dur, estimatedBytes: cddaBytes };
  }, [tracks, selectedSet, isAudioCd, opticalSnapshot?.totalBytes]);

  const effectiveTargetRootDir = (customTargetDir ?? defaultRipTargetDir ?? '').trim();

  const previewFolderName = useMemo(
    () =>
      buildOutputFolderPreview(
        opticalSnapshot?.artist,
        opticalSnapshot?.albumTitle,
        isAudioCd || !isDataDisc,
      ),
    [opticalSnapshot?.artist, opticalSnapshot?.albumTitle, isAudioCd, isDataDisc],
  );

  const previewFullOutputDir = useMemo(
    () => joinWindowsPath(effectiveTargetRootDir, previewFolderName),
    [effectiveTargetRootDir, previewFolderName],
  );

  const activeDriveLabel = useMemo(() => {
    const activeLetter = opticalSnapshot?.activeDrive;
    const matched = opticalSnapshot?.drives?.find((d) => d.driveLetter === activeLetter);
    if (matched?.friendlyName) return matched.friendlyName;
    if (activeLetter) return `光驱 (${activeLetter})`;
    return '外置光驱';
  }, [opticalSnapshot?.activeDrive, opticalSnapshot?.drives]);

  const toggleTrackNo = useCallback((trackNo: number) => {
    setSelectedTrackNos((prev) =>
      prev.includes(trackNo) ? prev.filter((item) => item !== trackNo) : [...prev, trackNo],
    );
  }, []);

  const handleSelectAll = useCallback(() => {
    setSelectedTrackNos(tracks.map((t) => t.trackNo));
  }, [tracks]);

  const handleInvertSelection = useCallback(() => {
    setSelectedTrackNos((prev) => {
      const prevSet = new Set(prev);
      return tracks.filter((t) => !prevSet.has(t.trackNo)).map((t) => t.trackNo);
    });
  }, [tracks]);

  const handlePickTargetDir = useCallback(async () => {
    if (pickingFolder || isRipping) return;
    setPickingFolder(true);
    try {
      const picked = await pickFolder(
        '选择光盘无损抓轨保存目录',
        effectiveTargetRootDir || undefined,
      );
      if (picked && picked.trim()) {
        setCustomTargetDir(picked.trim());
      }
    } finally {
      setPickingFolder(false);
    }
  }, [pickingFolder, isRipping, effectiveTargetRootDir]);

  const handleStartRip = useCallback(async () => {
    if (isRipping || !hasLoadedDisc || sortedSelectedNos.length === 0) return;

    const useDoubleRead = isAudioCd ? secureDoubleRead : false;
    const useDapSync = Boolean(dapConnected && syncToDap);

    setRipError(null);
    setRipResult(null);
    setCancelledResult(null);
    setActiveRipTrackNos(sortedSelectedNos);
    setLastRipContext({
      isAudioCd,
      secureDoubleRead: useDoubleRead,
      syncToDap: useDapSync,
    });
    setSubmitting(true);

    const req: OpticalRipRequest = {
      driveLetter: opticalSnapshot?.activeDrive ?? null,
      trackNumbers: sortedSelectedNos,
      targetRootDir: effectiveTargetRootDir || null,
      secureDoubleRead: useDoubleRead,
      syncToDap: useDapSync,
    };

    try {
      const result = await startOpticalRip(req);
      if (result) {
        if (result.cancelled) {
          setCancelledResult(result);
        } else {
          setRipResult(result);
        }
      }
    } catch (err) {
      setRipError(parseIpcError(err).message);
    } finally {
      setSubmitting(false);
    }
  }, [
    isRipping,
    hasLoadedDisc,
    sortedSelectedNos,
    isAudioCd,
    secureDoubleRead,
    dapConnected,
    syncToDap,
    opticalSnapshot?.activeDrive,
    effectiveTargetRootDir,
    startOpticalRip,
  ]);

  const handleCancelRip = useCallback(async () => {
    if (cancelling || opticalRipProgress?.cancelled) return;
    setCancelling(true);
    try {
      await cancelOpticalRip();
    } catch {
      setCancelling(false);
    }
  }, [cancelling, opticalRipProgress?.cancelled, cancelOpticalRip]);

  const handleFinishAndOpenLibrary = useCallback(() => {
    if (ripResult?.importedAlbumId) {
      setFocusLibraryAlbumId(ripResult.importedAlbumId);
    }
    setWorkspace('library');
    closeOpticalRipModal();
  }, [ripResult?.importedAlbumId, setFocusLibraryAlbumId, setWorkspace, closeOpticalRipModal]);

  const handleOpenOutputFolder = useCallback((folderPath: string) => {
    if (!folderPath.trim()) return;
    void tauriApi.systemOpenFolder(folderPath);
  }, []);

  // Live telemetry calculations
  const liveProgressPct = useMemo(() => {
    const raw = opticalRipProgress?.progress;
    if (typeof raw !== 'number' || !Number.isFinite(raw)) return 0;
    return Math.min(100, Math.max(0, raw));
  }, [opticalRipProgress?.progress]);

  const ripQueueTracks = useMemo(() => {
    const targetNos = activeRipTrackNos.length > 0 ? activeRipTrackNos : sortedSelectedNos;
    if (targetNos.length === 0) return tracks;
    const set = new Set(targetNos);
    return tracks.filter((t) => set.has(t.trackNo));
  }, [activeRipTrackNos, sortedSelectedNos, tracks]);

  const tracksTotal =
    (opticalRipProgress?.tracksTotal && opticalRipProgress.tracksTotal > 0
      ? opticalRipProgress.tracksTotal
      : ripQueueTracks.length) || 0;
  const tracksDone = Math.max(
    0,
    Math.min(tracksTotal || Number.MAX_SAFE_INTEGER, opticalRipProgress?.tracksDone ?? 0),
  );
  const currentTrackNo = opticalRipProgress?.currentTrackNo ?? 0;

  const currentOrdinal = useMemo(() => {
    if (tracksTotal <= 0) return 0;
    if (tracksTotal === tracks.length && currentTrackNo > 0 && currentTrackNo <= tracksTotal) {
      return currentTrackNo;
    }
    const idxInQueue = ripQueueTracks.findIndex((t) => t.trackNo === currentTrackNo);
    if (idxInQueue >= 0) return idxInQueue + 1;
    return Math.min(tracksTotal, tracksDone + 1);
  }, [tracksTotal, tracks.length, currentTrackNo, ripQueueTracks, tracksDone]);

  const currentTrackTitle = useMemo(() => {
    const fromEvent = opticalRipProgress?.currentTrackTitle?.trim();
    if (fromEvent) return fromEvent;
    const matched = tracks.find((t) => t.trackNo === currentTrackNo);
    if (matched?.title?.trim()) return matched.title.trim();
    if (currentTrackNo > 0) return `Track ${padTrackNo(currentTrackNo)}`;
    return '正在初始化光驱扇区读取通道...';
  }, [opticalRipProgress?.currentTrackTitle, tracks, currentTrackNo]);

  const speedMultiplier = opticalRipProgress?.speedMultiplier ?? 0;
  const speedBadgeText =
    Number.isFinite(speedMultiplier) && speedMultiplier > 0
      ? `${speedMultiplier.toFixed(1)}x`
      : '1.0x';
  const verifiedSectors = Math.max(0, Math.floor(opticalRipProgress?.verifiedSectors ?? 0));
  const retriedSectors = Math.max(0, Math.floor(opticalRipProgress?.retriedSectors ?? 0));
  const isStopping = cancelling || Boolean(opticalRipProgress?.cancelled);

  const showCompletionView = !isRipping && ripResult !== null && !ripResult.cancelled;
  const canStartRip = !isRipping && hasLoadedDisc && sortedSelectedNos.length > 0;

  if (!opticalRipModalOpen) return null;

  const albumHeadline =
    opticalSnapshot?.albumTitle?.trim() || (isDataDisc ? 'Hi-Res 数据光盘' : 'Audio CD');
  const artistHeadline = opticalSnapshot?.artist?.trim() || '未知艺人';

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="光盘抓轨入库"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isRipping) {
          closeOpticalRipModal();
        }
      }}
    >
      <div className="w-full max-w-[760px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-popover flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-4 bg-[#121419] border-b border-white/[0.08] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight">
              {isDataDisc ? '光盘音频导入' : '光盘抓轨入库'}
            </h3>
            <p
              title={`${albumHeadline} · ${artistHeadline} · ${activeDriveLabel}`}
              className="text-[12px] text-[#9BA1AE] truncate mt-0.5"
            >
              {`${albumHeadline} · ${artistHeadline} · ${activeDriveLabel}`}
            </p>
          </div>

          <button
            type="button"
            onClick={closeOpticalRipModal}
            title={isRipping ? '隐藏窗口并转入后台运行' : '关闭窗口 (Esc)'}
            aria-label={isRipping ? '后台运行' : '关闭光盘抓轨窗口'}
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          {/* State 1: Completion Summary */}
          {showCompletionView && ripResult ? (
            <div className="space-y-4">
              <div className="rounded-lg bg-emerald-500/10 border border-emerald-500/25 px-4 py-3.5 flex items-start gap-3">
                <CheckCircle2 className="w-5 h-5 text-emerald-400 shrink-0 mt-0.5" />
                <div className="min-w-0 flex-1">
                  <p className="text-[15px] font-semibold text-[#ECEEF2]">
                    抓轨与曲库索引已完成
                  </p>
                  <p className="text-[12px] text-[#9BA1AE] mt-0.5 leading-relaxed">
                    {ripResult.message?.trim() ||
                      '所选音轨、元数据与封面已写入本地目录并导入曲库。'}
                  </p>
                </div>
              </div>

              {/* 3-Column Flat Result Metrics Strip */}
              <div className="grid grid-cols-1 sm:grid-cols-3 rounded-lg bg-[#161920]/70 border border-white/[0.06] divide-y sm:divide-y-0 sm:divide-x divide-white/[0.06] font-mono tabular-nums">
                <div className="px-3.5 py-3">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">完成曲目</p>
                  <p className="mt-1 text-[15px] font-semibold text-[#ECEEF2]">
                    {ripResult.tracksRipped} 首
                  </p>
                </div>

                <div className="px-3.5 py-3">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">写入体积</p>
                  <p className="mt-1 text-[15px] font-semibold text-[#D4A853]">
                    {formatBytes(ripResult.bytesWritten)}
                  </p>
                </div>

                <div className="px-3.5 py-3">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">扇区校验</p>
                  {lastRipContext.isAudioCd ? (
                    lastRipContext.secureDoubleRead ? (
                      ripResult.retriedSectors === 0 ? (
                        <p className="mt-1 text-[13px] font-sans font-semibold tabular-nums text-emerald-300">
                          0 重试 · 双读 CRC 一致
                        </p>
                      ) : (
                        <p className="mt-1 text-[13px] font-sans font-semibold tabular-nums text-amber-300">
                          {`${ripResult.retriedSectors.toLocaleString()} 扇区重读校准`}
                        </p>
                      )
                    ) : (
                      <p className="mt-1 text-[13px] font-sans font-semibold text-[#ECEEF2]">
                        单遍扇区读取完成
                      </p>
                    )
                  ) : (
                    <p className="mt-1 text-[13px] font-sans font-semibold tabular-nums text-emerald-300">
                      文件校验通过
                    </p>
                  )}
                </div>
              </div>

              {/* Output Directory Row */}
              <div className="space-y-2 pt-1">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[#9BA1AE]">
                    输出目录
                  </span>
                  <button
                    type="button"
                    onClick={() => handleOpenOutputFolder(ripResult.outputDir)}
                    className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
                  >
                    <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                    <span>打开输出目录</span>
                  </button>
                </div>

                <div
                  title={ripResult.outputDir}
                  className="rounded-lg bg-[#0C0D10] border border-white/[0.08] px-3 py-2 text-[12px] font-mono text-[#ECEEF2] break-all select-all"
                >
                  {ripResult.outputDir}
                </div>

                {lastRipContext.syncToDap && (
                  <div className="pt-1 flex items-center gap-2 text-[12px] text-emerald-300">
                    <Smartphone className="w-3.5 h-3.5 shrink-0" />
                    <span>{`已触发同步至随身播放器「${dapDeviceName}」`}</span>
                  </div>
                )}
              </div>
            </div>
          ) : isRipping ? (
            /* State 2: Live Telemetry During Ripping */
            <div className="space-y-4">
              <div className="rounded-xl bg-[#161920] border border-[#D4A853]/30 p-4 space-y-3.5">
                {/* Progress Header: Current Track + Percentage */}
                <div className="flex flex-wrap items-center justify-between gap-2.5">
                  <div className="flex items-center gap-2.5 min-w-0 flex-1">
                    <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                    <div className="min-w-0">
                      <p
                        title={
                          tracksTotal > 0
                            ? `${padTrackNo(currentOrdinal)}/${padTrackNo(tracksTotal)} · ${currentTrackTitle}`
                            : currentTrackTitle
                        }
                        className="text-[13px] font-semibold text-[#ECEEF2] truncate font-mono tabular-nums"
                      >
                        {tracksTotal > 0 ? (
                          <>
                            <span className="text-[#D4A853]">
                              {`${padTrackNo(currentOrdinal)}/${padTrackNo(tracksTotal)}`}
                            </span>
                            <span className="text-[#636978] mx-1.5">·</span>
                            <span className="font-sans">{currentTrackTitle}</span>
                          </>
                        ) : (
                          <span className="font-sans">{currentTrackTitle}</span>
                        )}
                      </p>
                    </div>
                  </div>

                  <span className="text-[15px] font-mono font-semibold tabular-nums text-[#D4A853] shrink-0">
                    {`${liveProgressPct.toFixed(1)}%`}
                  </span>
                </div>

                {/* Progress Bar */}
                <div className="h-2 w-full rounded-full bg-[#0C0D10] overflow-hidden">
                  <div
                    className="h-full rounded-full bg-[#D4A853] transition-all duration-200"
                    style={{ width: `${liveProgressPct.toFixed(1)}%` }}
                  />
                </div>

                {/* 3-Cell Flat Hardware Telemetry Strip */}
                <div className="grid grid-cols-1 sm:grid-cols-3 rounded-lg bg-[#121419] divide-y sm:divide-y-0 sm:divide-x divide-white/[0.06] font-mono tabular-nums">
                  <div className="px-3 py-2.5 flex items-center justify-between gap-2">
                    <span className="text-[11px] font-sans text-[#9BA1AE]">光驱倍速</span>
                    <span className="text-[13px] font-semibold text-[#D4A853]">
                      {speedBadgeText}
                    </span>
                  </div>

                  <div className="px-3 py-2.5 flex items-center justify-between gap-2">
                    <span className="text-[11px] font-sans text-[#9BA1AE]">已校验扇区</span>
                    <span className="text-[13px] font-semibold text-[#ECEEF2]">
                      {verifiedSectors.toLocaleString()}
                    </span>
                  </div>

                  <div className="px-3 py-2.5 flex items-center justify-between gap-2">
                    <span className="text-[11px] font-sans text-[#9BA1AE]">扇区重试</span>
                    {retriedSectors === 0 ? (
                      <span className="text-[12px] font-mono tabular-nums text-emerald-300">
                        0 重试
                      </span>
                    ) : (
                      <span className="text-[12px] font-mono tabular-nums text-amber-300">
                        {`${retriedSectors.toLocaleString()} 重试`}
                      </span>
                    )}
                  </div>
                </div>

                {/* Live Status Message + Safe Stop Button */}
                <div className="pt-0.5 flex flex-wrap items-center justify-between gap-3">
                  <p
                    title={opticalRipProgress?.message || undefined}
                    className="text-[12px] text-[#9BA1AE] truncate min-w-0 flex-1"
                  >
                    {opticalRipProgress?.message?.trim() ||
                      (isAudioCd && secureDoubleRead
                        ? '正在执行双读扇区 CRC-32 比对并写入 WAV...'
                        : '正在写入音频文件...')}
                  </p>

                  <button
                    type="button"
                    disabled={isStopping}
                    onClick={() => void handleCancelRip()}
                    className="px-3 py-1.5 rounded-lg bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed shrink-0"
                  >
                    <Square className="w-3 h-3 fill-current" />
                    <span>{isStopping ? '正在停止...' : '停止'}</span>
                  </button>
                </div>
              </div>

              {/* Compact Active Queue Progress List */}
              <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] overflow-hidden">
                <div className="px-3.5 py-2 bg-[#161920] border-b border-white/[0.06] flex items-center justify-between gap-2 text-[12px]">
                  <span className="font-medium text-[#ECEEF2]">抓轨队列进度</span>
                  <span className="font-mono tabular-nums text-[#9BA1AE]">
                    {`已完成 ${tracksDone} / ${tracksTotal} 首`}
                  </span>
                </div>
                <div className="max-h-[210px] overflow-y-auto divide-y divide-white/[0.05]">
                  {ripQueueTracks.map((track, idx) => {
                    const isCurrent =
                      currentTrackNo > 0
                        ? track.trackNo === currentTrackNo
                        : idx === tracksDone;
                    const isDone =
                      idx < tracksDone && !isCurrent;
                    const title = track.title?.trim() || `Track ${padTrackNo(track.trackNo)}`;

                    return (
                      <div
                        key={track.id || track.trackNo}
                        className={`px-3.5 py-2 flex items-center justify-between gap-3 text-[12px] ${
                          isCurrent
                            ? 'bg-[#D4A853]/[0.09]'
                            : isDone
                              ? 'bg-emerald-500/[0.04]'
                              : ''
                        }`}
                      >
                        <div className="flex items-center gap-2.5 min-w-0 flex-1">
                          <span className="w-5 flex items-center justify-center font-mono tabular-nums text-[12px] text-[#9BA1AE] shrink-0">
                            {isDone ? (
                              <Check className="w-3.5 h-3.5 text-emerald-400" />
                            ) : isCurrent ? (
                              <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                            ) : (
                              padTrackNo(track.trackNo)
                            )}
                          </span>
                          <span
                            title={title}
                            className={`truncate font-medium ${
                              isCurrent
                                ? 'text-[#D4A853]'
                                : isDone
                                  ? 'text-[#ECEEF2]'
                                  : 'text-[#9BA1AE]'
                            }`}
                          >
                            {title}
                          </span>
                        </div>

                        <div className="flex items-center gap-2.5 shrink-0 font-mono tabular-nums text-[11px] text-[#9BA1AE]">
                          <span>{formatTrackSpecTag(track, isAudioCd)}</span>
                          <span>·</span>
                          <span className="w-11 text-right">
                            {formatDuration(track.durationSecs)}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            </div>
          ) : (
            /* State 3: Checklist & Audiophile Rip Configuration */
            <div className="space-y-4">
              {/* Error Banner */}
              {ripError && (
                <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5 text-rose-200">
                  <div className="flex items-start gap-2.5 min-w-0 flex-1">
                    <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                    <div className="min-w-0 flex-1 text-[12px] leading-relaxed break-words">
                      {ripError}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    {canStartRip && (
                      <button
                        type="button"
                        onClick={() => void handleStartRip()}
                        className="px-2.5 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
                      >
                        <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                        <span>重试</span>
                      </button>
                    )}
                    <button
                      type="button"
                      disabled={opticalLoading}
                      onClick={() => void refreshOpticalStatus(true)}
                      className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors disabled:opacity-45"
                    >
                      <RefreshCw className={`w-3 h-3 ${opticalLoading ? 'animate-spin' : ''}`} />
                      <span>刷新光驱</span>
                    </button>
                  </div>
                </div>
              )}

              {/* Cancelled Notice Banner */}
              {cancelledResult && (
                <div className="rounded-lg bg-amber-500/10 border border-amber-500/30 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5 text-amber-200">
                  <div className="flex items-start gap-2.5 min-w-0 flex-1">
                    <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0 mt-0.5" />
                    <div className="min-w-0 flex-1 text-[12px] leading-relaxed">
                      <span>已停止抓轨，未完成的临时分片已清理。</span>
                      {cancelledResult.tracksRipped > 0 && (
                        <span className="ml-1 font-mono tabular-nums">
                          {`已保留前 ${cancelledResult.tracksRipped} 首音轨（${formatBytes(
                            cancelledResult.bytesWritten,
                          )}）。`}
                        </span>
                      )}
                    </div>
                  </div>
                  {cancelledResult.tracksRipped > 0 && cancelledResult.outputDir && (
                    <button
                      type="button"
                      onClick={() => handleOpenOutputFolder(cancelledResult.outputDir)}
                      className="px-2.5 py-1 rounded-md bg-white/[0.06] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1 transition-colors shrink-0"
                    >
                      <FolderOpen className="w-3 h-3 text-[#D4A853]" />
                      <span>打开目录</span>
                    </button>
                  )}
                </div>
              )}

              {!hasLoadedDisc ? (
                <div className="rounded-lg bg-[#161920] border border-white/[0.08] px-4 py-10 flex flex-col items-center justify-center text-center gap-2.5">
                  <HardDrive className="w-6 h-6 text-[#636978]" />
                  <p className="text-[13px] font-medium text-[#ECEEF2]">
                    未检测到光盘
                  </p>
                  <p className="text-[12px] text-[#9BA1AE]">
                    放入 CD 或数据光盘后将自动识别
                  </p>
                  <button
                    type="button"
                    disabled={opticalLoading}
                    onClick={() => void refreshOpticalStatus(true)}
                    className="mt-1 px-3.5 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.1] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                  >
                    <RefreshCw
                      className={`w-3.5 h-3.5 text-[#D4A853] ${opticalLoading ? 'animate-spin' : ''}`}
                    />
                    <span>重新检测</span>
                  </button>
                </div>
              ) : (
                <>
                  {/* 1. Track Selection Checklist */}
                  <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] overflow-hidden">
                    <div className="px-3.5 py-2.5 bg-[#161920] border-b border-white/[0.06] flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2 min-w-0">
                        <span className="text-[13px] font-medium text-[#ECEEF2]">
                          曲目清单
                        </span>
                        <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                          {`已选 ${sortedSelectedNos.length} / ${tracks.length} 首 · ${formatDuration(
                            selectedDurationSecs,
                          )}`}
                          {estimatedBytes > 0 ? ` · 约 ${formatBytes(estimatedBytes)}` : ''}
                        </span>
                      </div>

                      <div className="flex items-center gap-1.5 shrink-0">
                        <button
                          type="button"
                          onClick={handleSelectAll}
                          className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] transition-colors"
                        >
                          全选
                        </button>
                        <button
                          type="button"
                          onClick={handleInvertSelection}
                          className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] transition-colors"
                        >
                          反选
                        </button>
                      </div>
                    </div>

                    <div className="max-h-[216px] overflow-y-auto">
                      <table className="w-full border-collapse text-left">
                        <thead className="sticky top-0 z-10 bg-[#121419] border-b border-white/[0.06]">
                          <tr className="text-[11px] font-medium text-[#9BA1AE]">
                            <th className="py-1.5 pl-3 pr-1.5 w-9 text-center">选择</th>
                            <th className="py-1.5 px-2 w-10 text-center font-mono">#</th>
                            <th className="py-1.5 px-2">曲目标题</th>
                            {isAudioCd && (
                              <th className="py-1.5 px-2 whitespace-nowrap w-[124px]">扇区区间</th>
                            )}
                            <th className="py-1.5 px-2 whitespace-nowrap w-[144px]">格式规格</th>
                            <th className="py-1.5 pl-2 pr-3.5 whitespace-nowrap w-[64px] text-right">
                              时长
                            </th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-white/[0.05] text-[12px]">
                          {tracks.map((track) => {
                            const checked = selectedSet.has(track.trackNo);
                            const trackNoStr = padTrackNo(track.trackNo);
                            const displayTitle = track.title?.trim() || `Track ${trackNoStr}`;
                            const sampleSpec = formatSampleSpec(track);
                            const formatTag = formatTrackSpecTag(track, isAudioCd);
                            const specText = [formatTag, sampleSpec].filter(Boolean).join(' · ');
                            const lbaRangeText =
                              track.sectorCount > 0
                                ? `${track.startLba}–${track.startLba + track.sectorCount - 1}`
                                : '—';
                            const showTrackArtist =
                              Boolean(track.artist?.trim()) &&
                              track.artist.trim() !== opticalSnapshot?.artist?.trim();

                            return (
                              <tr
                                key={track.id || track.trackNo}
                                onClick={() => toggleTrackNo(track.trackNo)}
                                className={`cursor-pointer select-none transition-colors ${
                                  checked
                                    ? 'bg-[#D4A853]/[0.05] hover:bg-[#D4A853]/[0.09]'
                                    : 'hover:bg-white/[0.03] opacity-70'
                                }`}
                              >
                                <td
                                  className="py-2 pl-3 pr-1.5 text-center"
                                  onClick={(e) => e.stopPropagation()}
                                >
                                  <input
                                    type="checkbox"
                                    checked={checked}
                                    onChange={() => toggleTrackNo(track.trackNo)}
                                    aria-label={`选择音轨 ${trackNoStr} ${displayTitle}`}
                                    className="w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none cursor-pointer align-middle"
                                  />
                                </td>
                                <td className="py-2 px-2 text-center font-mono tabular-nums text-[12px] text-[#9BA1AE]">
                                  {trackNoStr}
                                </td>
                                <td className="py-2 px-2 max-w-[240px]">
                                  <div className="flex items-center gap-2 min-w-0">
                                    <span
                                      title={displayTitle}
                                      className="font-medium text-[#ECEEF2] truncate"
                                    >
                                      {displayTitle}
                                    </span>
                                    {showTrackArtist && (
                                      <span
                                        title={track.artist}
                                        className="text-[11px] text-[#636978] truncate shrink-0 max-w-[100px]"
                                      >
                                        {track.artist}
                                      </span>
                                    )}
                                  </div>
                                </td>
                                {isAudioCd && (
                                  <td className="py-2 px-2 whitespace-nowrap font-mono tabular-nums text-[11px] text-[#9BA1AE]">
                                    {lbaRangeText}
                                  </td>
                                )}
                                <td className="py-2 px-2 whitespace-nowrap font-mono tabular-nums text-[11px] text-[#9BA1AE]">
                                  {specText}
                                </td>
                                <td className="py-2 pl-2 pr-3.5 text-right font-mono tabular-nums text-[12px] text-[#ECEEF2] whitespace-nowrap">
                                  {formatDuration(track.durationSecs)}
                                </td>
                              </tr>
                            );
                          })}
                        </tbody>
                      </table>
                    </div>
                  </div>

                  {/* 2. Destination Root Selector & Folder Name Preview */}
                  <div className="space-y-2 pt-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[12px] font-medium text-[#9BA1AE]">
                        保存根目录
                      </span>
                      {customTargetDir && (
                        <button
                          type="button"
                          onClick={() => setCustomTargetDir(null)}
                          className="text-[11px] text-[#9BA1AE] hover:text-[#D4A853] transition-colors"
                        >
                          恢复默认目录
                        </button>
                      )}
                    </div>

                    <div className="flex items-center gap-2">
                      <div
                        title={effectiveTargetRootDir || '跟随本地曲库默认保存目录'}
                        className="flex-1 min-w-0 rounded-lg bg-[#0C0D10] border border-white/[0.08] px-3 py-1.5 text-[12px] font-mono text-[#ECEEF2] truncate select-all"
                      >
                        {effectiveTargetRootDir || '默认本地曲库保存目录'}
                      </div>
                      <button
                        type="button"
                        disabled={pickingFolder}
                        onClick={() => void handlePickTargetDir()}
                        className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
                      >
                        <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                        <span>更改目录</span>
                      </button>
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5 text-[12px] min-w-0">
                      <FileAudio className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                      <span className="text-[#9BA1AE] shrink-0">输出文件夹：</span>
                      <span
                        title={previewFullOutputDir}
                        className="font-mono text-[#ECEEF2] truncate min-w-0"
                      >
                        {previewFolderName}
                      </span>
                    </div>
                  </div>

                  {/* 3. Verification & Portable DAP Sync Options */}
                  <div className="rounded-lg bg-[#161920]/70 border border-white/[0.06] divide-y divide-white/[0.06]">
                    {isAudioCd ? (
                      <label className="block p-3.5 transition-colors cursor-pointer select-none hover:bg-white/[0.02]">
                        <div className="flex items-start gap-2.5">
                          <input
                            type="checkbox"
                            checked={secureDoubleRead}
                            onChange={(e) => setSecureDoubleRead(e.target.checked)}
                            className="mt-0.5 w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none cursor-pointer shrink-0"
                          />
                          <div className="min-w-0 flex-1 space-y-0.5">
                            <span className="block text-[13px] font-medium text-[#ECEEF2]">
                              双读扇区 CRC 校验
                            </span>
                            <p className="text-[12px] text-[#9BA1AE] leading-relaxed">
                              对每个 2352 字节扇区执行双遍读取与 CRC-32 比对，遇划痕自动重读校准
                            </p>
                          </div>
                        </div>
                      </label>
                    ) : (
                      <div className="px-3.5 py-3 space-y-0.5">
                        <p className="text-[13px] font-medium text-[#ECEEF2]">
                          数据光盘原文件导入
                        </p>
                        <p className="text-[12px] text-[#9BA1AE]">
                          保留光盘内 FLAC / WAV / DSF / DFF 原始文件并导入本地曲库
                        </p>
                      </div>
                    )}

                    {/* Auto-Sync to Portable DAP */}
                    <label
                      className={`block p-3.5 select-none transition-colors ${
                        dapConnected
                          ? 'hover:bg-white/[0.02] cursor-pointer'
                          : 'opacity-65 cursor-not-allowed'
                      }`}
                    >
                      <div className="flex items-start justify-between gap-3">
                        <div className="flex items-start gap-2.5 min-w-0 flex-1">
                          <input
                            type="checkbox"
                            checked={Boolean(dapConnected && syncToDap)}
                            disabled={!dapConnected}
                            onChange={(e) => setSyncToDap(e.target.checked)}
                            className="mt-0.5 w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none cursor-pointer disabled:cursor-not-allowed shrink-0"
                          />
                          <div className="min-w-0">
                            <span className="text-[13px] font-medium text-[#ECEEF2]">
                              完成后同步至随身播放器
                            </span>
                            <p className="text-[12px] text-[#9BA1AE] mt-0.5">
                              {dapConnected
                                ? `抓轨完成后自动将音轨同步至「${dapDeviceName}」`
                                : '接入随身播放器后可启用自动同步'}
                            </p>
                          </div>
                        </div>

                        <span
                          className={`text-[12px] inline-flex items-center gap-1.5 shrink-0 ${
                            dapConnected ? 'text-emerald-300' : 'text-[#636978]'
                          }`}
                        >
                          <Smartphone className="w-3.5 h-3.5 shrink-0" />
                          <span>{dapConnected ? dapDeviceName : '未连接'}</span>
                        </span>
                      </div>
                    </label>
                  </div>
                </>
              )}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 bg-[#0C0D10]/75 border-t border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          {showCompletionView && ripResult ? (
            <>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => setRipResult(null)}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  继续选择曲目
                </button>
                <button
                  type="button"
                  onClick={closeOpticalRipModal}
                  className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  关闭
                </button>
              </div>

              <button
                type="button"
                onClick={handleFinishAndOpenLibrary}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors"
              >
                <Library className="w-3.5 h-3.5" />
                <span>完成并查看曲库</span>
              </button>
            </>
          ) : isRipping ? (
            <>
              <div
                title={`已完成 ${tracksDone} / ${tracksTotal} 首 (${liveProgressPct.toFixed(1)}%)`}
                className="text-[12px] font-mono tabular-nums text-[#9BA1AE] truncate min-w-0 flex-1"
              >
                {`已完成 ${tracksDone} / ${tracksTotal} 首 (${liveProgressPct.toFixed(1)}%)`}
              </div>

              <div className="flex items-center gap-2 shrink-0">
                <button
                  type="button"
                  onClick={closeOpticalRipModal}
                  className="px-3.5 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.10] border border-white/[0.10] text-[#ECEEF2] text-[13px] font-medium transition-colors"
                >
                  后台运行
                </button>
                <button
                  type="button"
                  disabled={isStopping}
                  onClick={() => void handleCancelRip()}
                  className="px-3.5 py-1.5 rounded-lg bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
                >
                  <Square className="w-3 h-3 fill-current" />
                  <span>{isStopping ? '正在停止...' : '停止抓轨'}</span>
                </button>
              </div>
            </>
          ) : (
            <>
              <div
                title={
                  hasLoadedDisc
                    ? `待抓轨 ${sortedSelectedNos.length} 首 · ${
                        isAudioCd
                          ? secureDoubleRead
                            ? '双读 CRC 校验'
                            : '单遍读取'
                          : '原文件导入'
                      }`
                    : undefined
                }
                className="text-[12px] font-mono tabular-nums text-[#636978] truncate min-w-0 flex-1"
              >
                {hasLoadedDisc
                  ? `待抓轨 ${sortedSelectedNos.length} 首 · ${
                      isAudioCd
                        ? secureDoubleRead
                          ? '双读 CRC 校验'
                          : '单遍读取'
                        : '原文件导入'
                    }`
                  : ''}
              </div>

              <div className="flex items-center gap-2 shrink-0">
                <button
                  type="button"
                  onClick={closeOpticalRipModal}
                  className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={!canStartRip}
                  onClick={() => void handleStartRip()}
                  className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                >
                  <Disc3 className="w-3.5 h-3.5" />
                  <span>{isDataDisc ? '开始导入' : '开始抓轨'}</span>
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
};

export default OpticalRipModal;
