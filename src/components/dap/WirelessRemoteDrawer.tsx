import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ListMusic,
  Loader2,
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
import type { LanNowPlayingSnapshot, LanTransportCommand } from '../../types/ipc';
import {
  formatAudioSpec,
  formatDuration,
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

const LOOP_MODE_ORDER: readonly RemoteLoopMode[] = ['list', 'track', 'shuffle', 'off'];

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

export const WirelessRemoteDrawer: React.FC<WirelessRemoteDrawerProps> = ({
  open,
  deviceId,
  deviceName,
  onClose,
}) => {
  const sendDapRemoteTransport = useAppStore((s) => s.sendDapRemoteTransport);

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

  const drawerRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);
  const openRef = useRef(open);
  const deviceIdRef = useRef(deviceId);
  const inFlightPollRef = useRef(false);
  const activeCommandsRef = useRef(0);
  const snapshotSeqRef = useRef(0);
  const isDraggingRef = useRef(false);
  const dragPositionRef = useRef<number | null>(null);

  openRef.current = open;
  deviceIdRef.current = deviceId;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Reset transient state cleanly when closed or target device changes
  useEffect(() => {
    isDraggingRef.current = false;
    dragPositionRef.current = null;
    if (!open || !deviceId) {
      setInitialLoading(false);
      setRefreshing(false);
      setPollError(null);
      setBusyAction(null);
      setIsDragging(false);
      setDragPositionSecs(null);
      setPendingSeekSecs(null);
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
  }, [open, deviceId]);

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

  // Top-most Escape dismiss matching existing modals/drawers
  useEffect(() => {
    if (!open) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (!isTopMostModal(drawerRef.current)) return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [open, onClose]);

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

  const currentTrack = snapshot?.currentTrack ?? null;
  const queue = snapshot?.queue ?? [];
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

  if (!open) return null;

  return (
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
      </div>
    </div>
  );
};
