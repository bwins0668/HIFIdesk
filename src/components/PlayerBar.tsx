import React, {
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  AlertCircle,
  AlertTriangle,
  BookmarkPlus,
  Check,
  Cloud,
  Download,
  ListMusic,
  Loader2,
  Lock,
  Maximize2,
  Minimize2,
  Pause,
  Play,
  Radio,
  Repeat,
  Repeat1,
  Shuffle,
  SkipBack,
  SkipForward,
  Timer,
  Unlock,
  Volume1,
  Volume2,
  VolumeX,
} from 'lucide-react';
import {
  formatAudioSpec,
  formatBitrate,
  formatDuration,
  formatSpeed,
  resolveCoverSrc,
} from '../api/tauri';
import type {
  DapAlbum,
  GracefulStopMode,
  LocalAlbum,
  LocalTrack,
  TrackBookmark,
} from '../types/ipc';
import { useAppStore } from '../store/useAppStore';
import {
  TOP_MODAL_SELECTOR,
  clampTrackSeekPosition,
  formatFriendlyDeviceName,
  formatGracefulStopLabel,
  isVirtualCueTrack,
  resolveEffectiveTrackDuration,
  sanitizeFallbackReason,
} from '../utils/audioFormat';
import { VinylCoverPlaceholder } from './AlbumCard';

const QueueDrawer = React.lazy(() =>
  import('./QueueDrawer').then((m) => ({ default: m.QueueDrawer })),
);
const UnifiedAudioOutputPopover = React.lazy(() =>
  import('./UnifiedAudioOutputPopover').then((m) => ({
    default: m.UnifiedAudioOutputPopover,
  })),
);

const localAlbumCoverIndexCache = new WeakMap<LocalAlbum[], Map<string, string>>();
const dapAlbumCoverIndexCache = new WeakMap<DapAlbum[], Map<string, string>>();

function encodeAlbumCoverComposite(
  coverPath?: string | null,
  coverUpdatedAt?: number,
  coverThumbPath?: string | null,
): string {
  const thumb = coverThumbPath || '';
  const path = coverPath || '';
  const updated = coverUpdatedAt || 0;
  if (!thumb && !path && updated === 0) return '';
  return `${thumb}\0${path}\0${updated}`;
}

function getLocalAlbumCoverKey(albums: LocalAlbum[], albumId: string): string {
  if (!albumId || albums.length === 0) return '';
  let index = localAlbumCoverIndexCache.get(albums);
  if (!index) {
    index = new Map<string, string>();
    for (const album of albums) {
      const composite = encodeAlbumCoverComposite(
        album.coverPath,
        album.coverUpdatedAt,
        album.coverThumbPath,
      );
      if (composite) {
        index.set(album.id, composite);
      }
    }
    localAlbumCoverIndexCache.set(albums, index);
  }
  return index.get(albumId) || '';
}

function getDapAlbumCoverKey(albums: DapAlbum[], albumId: string): string {
  if (!albumId || albums.length === 0) return '';
  let index = dapAlbumCoverIndexCache.get(albums);
  if (!index) {
    index = new Map<string, string>();
    for (const dapAlbum of albums) {
      const composite = encodeAlbumCoverComposite(
        dapAlbum.coverPath,
        dapAlbum.coverUpdatedAt,
        dapAlbum.coverThumbPath,
      );
      if (composite) {
        index.set(dapAlbum.id, composite);
        if (!dapAlbum.id.startsWith('dap::')) {
          index.set(`dap::${dapAlbum.id}`, composite);
        }
      }
    }
    dapAlbumCoverIndexCache.set(albums, index);
  }
  return index.get(albumId) || '';
}

const SLEEP_TIMER_PRIMARY_OPTIONS: readonly { mode: GracefulStopMode; label: string }[] = [
  { mode: 'off', label: '关闭' },
  { mode: 'afterTrack', label: '播完当前曲停止' },
  { mode: 'afterAlbum', label: '播完本张专辑停止' },
];

function formatPreciseDuration(seconds: number): string {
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

const SLEEP_TIMER_DURATION_OPTIONS: readonly { mode: GracefulStopMode; label: string }[] = [
  { mode: 'timer15', label: '15 分钟' },
  { mode: 'timer30', label: '30 分钟' },
  { mode: 'timer60', label: '60 分钟' },
  { mode: 'timer90', label: '90 分钟' },
];

const COUNTDOWN_SLEEP_MODES = new Set<string>([
  'timer15',
  'timer30',
  'timer60',
  'timer90',
]);

function computeRemainingSleepSecs(targetAt?: number | null): number {
  if (typeof targetAt !== 'number' || !Number.isFinite(targetAt) || targetAt <= 0) {
    return 0;
  }
  const targetSecs = targetAt > 1e12 ? targetAt / 1000 : targetAt;
  return Math.ceil(targetSecs - Date.now() / 1000);
}

interface SleepTimerButtonLabelProps {
  mode: GracefulStopMode;
  targetAt: number | null;
  waitTrackEnd: boolean;
}

const SleepTimerButtonLabel = React.memo<SleepTimerButtonLabelProps>(
  ({ mode, targetAt, waitTrackEnd }) => {
    const [, setTick] = useState(0);
    const isCountdownMode = COUNTDOWN_SLEEP_MODES.has(mode);
    const remainingSecs = isCountdownMode ? computeRemainingSleepSecs(targetAt) : 0;
    const shouldTick = isCountdownMode && remainingSecs > 0;

    useEffect(() => {
      if (!shouldTick) return;
      const timer = window.setInterval(() => {
        if (computeRemainingSleepSecs(targetAt) <= 0) {
          setTick((t) => (t + 1) % 1_000_000);
          window.clearInterval(timer);
          return;
        }
        setTick((t) => (t + 1) % 1_000_000);
      }, 1000);
      return () => window.clearInterval(timer);
    }, [shouldTick, targetAt]);

    const label = formatGracefulStopLabel(mode, targetAt, waitTrackEnd);
    if (!label) return null;
    return <span>{label}</span>;
  },
);
SleepTimerButtonLabel.displayName = 'SleepTimerButtonLabel';

interface SleepTimerPopoverProps {
  open: boolean;
  onClose: () => void;
  triggerRef: React.RefObject<HTMLButtonElement | null>;
  currentMode: GracefulStopMode;
  targetAt: number | null;
  waitTrackEnd: boolean;
  onSelectMode: (mode: GracefulStopMode, waitTrackEnd?: boolean) => Promise<void>;
}

const SleepTimerPopover: React.FC<SleepTimerPopoverProps> = ({
  open,
  onClose,
  triggerRef,
  currentMode,
  targetAt,
  waitTrackEnd,
  onSelectMode,
}) => {
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const [rightOffsetPx, setRightOffsetPx] = useState(16);
  const [updating, setUpdating] = useState(false);

  useLayoutEffect(() => {
    if (!open) return;
    const clampPosition = () => {
      const el = popoverRef.current;
      const trigger = triggerRef.current;
      if (!el || typeof window === 'undefined') return;
      const pad = 12;
      const width = el.offsetWidth || 248;
      let desiredRight = 16;
      if (trigger) {
        const rect = trigger.getBoundingClientRect();
        desiredRight = Math.max(pad, Math.round(window.innerWidth - rect.right));
      }
      const leftEdge = window.innerWidth - desiredRight - width;
      if (leftEdge < pad) {
        desiredRight = Math.max(pad, window.innerWidth - width - pad);
      }
      setRightOffsetPx(desiredRight);
    };
    clampPosition();
    window.addEventListener('resize', clampPosition);
    return () => window.removeEventListener('resize', clampPosition);
  }, [open, triggerRef]);

  useEffect(() => {
    if (!open) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      const s = useAppStore.getState();
      const hasHigherModal = Boolean(
        s.opticalRipModalOpen ||
          s.cueSplitModalOpen ||
          s.editionDiffModalOpen ||
          s.purityModalOpen ||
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
      onClose();
    };
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popoverRef.current?.contains(target)) return;
      if (triggerRef.current?.contains(target)) return;
      onClose();
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    document.addEventListener('mousedown', onMouseDown);
    return () => {
      window.removeEventListener('keydown', onCaptureKeyDown, true);
      document.removeEventListener('mousedown', onMouseDown);
    };
  }, [open, onClose, triggerRef]);

  if (!open) return null;

  const handleChooseMode = async (mode: GracefulStopMode) => {
    if (updating) return;
    setUpdating(true);
    try {
      await onSelectMode(mode, waitTrackEnd);
      onClose();
    } finally {
      setUpdating(false);
    }
  };

  const handleToggleWaitTrackEnd = async (nextWait: boolean) => {
    if (updating) return;
    setUpdating(true);
    try {
      await onSelectMode(currentMode, nextWait);
    } finally {
      setUpdating(false);
    }
  };

  return (
    <div
      ref={popoverRef}
      role="dialog"
      aria-label="定时停止播放"
      style={{ right: `${rightOffsetPx}px` }}
      className="fixed bottom-[90px] z-[42] w-[248px] max-w-[calc(100vw-24px)] rounded-xl bg-[#161920] border border-white/[0.09] shadow-panel p-2 select-none"
    >
      <div className="px-2.5 py-1.5 flex items-center justify-between gap-2">
        <span className="text-[12px] font-medium text-[#ECEEF2]">定时停止</span>
        {currentMode !== 'off' && (
          <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
            <SleepTimerButtonLabel
              mode={currentMode}
              targetAt={targetAt}
              waitTrackEnd={waitTrackEnd}
            />
          </span>
        )}
      </div>

      <div className="space-y-0.5 py-1">
        {SLEEP_TIMER_PRIMARY_OPTIONS.map((opt) => {
          const active = currentMode === opt.mode;
          return (
            <button
              key={opt.mode}
              type="button"
              disabled={updating}
              onClick={() => void handleChooseMode(opt.mode)}
              className={`w-full px-2.5 py-1.5 rounded-lg text-[12px] flex items-center justify-between gap-2 transition-colors disabled:opacity-50 ${
                active
                  ? 'bg-[#D4A853]/14 text-[#D4A853] font-medium'
                  : 'text-[#ECEEF2] hover:bg-white/[0.06]'
              }`}
            >
              <span>{opt.label}</span>
              {active && <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />}
            </button>
          );
        })}
      </div>

      <div className="my-1 border-t border-white/[0.07]" />

      <div className="space-y-0.5 py-1">
        {SLEEP_TIMER_DURATION_OPTIONS.map((opt) => {
          const active = currentMode === opt.mode;
          return (
            <button
              key={opt.mode}
              type="button"
              disabled={updating}
              onClick={() => void handleChooseMode(opt.mode)}
              className={`w-full px-2.5 py-1.5 rounded-lg text-[12px] flex items-center justify-between gap-2 transition-colors disabled:opacity-50 ${
                active
                  ? 'bg-[#D4A853]/14 text-[#D4A853] font-medium'
                  : 'text-[#ECEEF2] hover:bg-white/[0.06]'
              }`}
            >
              <span className="tabular-nums">{opt.label}</span>
              {active && <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />}
            </button>
          );
        })}
      </div>

      <div className="my-1 border-t border-white/[0.07]" />

      <label className="px-2.5 py-2 flex items-center justify-between gap-2.5 rounded-lg hover:bg-white/[0.04] cursor-pointer transition-colors">
        <span className="text-[12px] text-[#9BA1AE]">到点后等待当前曲播完</span>
        <input
          type="checkbox"
          checked={waitTrackEnd}
          disabled={updating}
          onChange={(e) => void handleToggleWaitTrackEnd(e.target.checked)}
          className="w-3.5 h-3.5 accent-[#D4A853] shrink-0"
        />
      </label>
    </div>
  );
};

const StaticWaveformTrack = React.memo(function StaticWaveformTrack({
  bars,
  barClassName,
}: {
  bars: number[];
  barClassName: string;
}) {
  return (
    <div className="relative w-full h-full flex items-center justify-between">
      {bars.map((peak, idx) => {
        const heightPx = Math.round((2 + peak * 8) * 10) / 10;
        return (
          <span
            key={idx}
            className={`w-[2px] shrink-0 rounded-full ${barClassName}`}
            style={{ height: `${heightPx}px` }}
          />
        );
      })}
    </div>
  );
});
StaticWaveformTrack.displayName = 'StaticWaveformTrack';

interface PlaybackSeekSectionProps {
  hasTrack: boolean;
  trackKey: string;
  currentTrack: LocalTrack | null;
  isAudition: boolean;
  fallbackPosition: number;
  fallbackDuration: number;
  seekPlayer: (positionSecs: number) => Promise<void>;
}

const PlaybackSeekSection = React.memo<PlaybackSeekSectionProps>(
  ({
    hasTrack,
    trackKey,
    currentTrack,
    isAudition,
    fallbackPosition,
    fallbackDuration,
    seekPlayer,
  }) => {
    const playbackProgress = useAppStore((s) => s.playbackProgress);
    const currentWaveform = useAppStore((s) => s.currentWaveform);
    const currentTrackBookmarks = useAppStore((s) => s.currentTrackBookmarks);
    const abPassageLoop = useAppStore((s) => s.abPassageLoop);

    const [isScrubbing, setIsScrubbing] = useState(false);
    const [scrubPosition, setScrubPosition] = useState(0);
    const [hoverTime, setHoverTime] = useState<number | null>(null);
    const [hoverPercent, setHoverPercent] = useState(0);
    const [hoveredBookmark, setHoveredBookmark] = useState<TrackBookmark | null>(null);
    const railRef = useRef<HTMLDivElement | null>(null);

    useEffect(() => {
      setIsScrubbing(false);
      setHoverTime(null);
      setHoveredBookmark(null);
    }, [trackKey]);

    const waveformBars = useMemo(() => {
      if (!hasTrack || !currentWaveform || currentWaveform.peaks.length < 16) {
        return null;
      }
      const raw = currentWaveform.peaks;
      const targetCount = 180;
      const bars: number[] = new Array(targetCount);
      const maxIdx = raw.length - 1;
      for (let i = 0; i < targetCount; i++) {
        const pos = (i / (targetCount - 1)) * maxIdx;
        const lo = Math.floor(pos);
        const hi = Math.min(maxIdx, lo + 1);
        const t = pos - lo;
        const vLo = Number.isFinite(raw[lo]) ? raw[lo] : 0;
        const vHi = Number.isFinite(raw[hi]) ? raw[hi] : 0;
        const interp = vLo * (1 - t) + vHi * t;
        bars[i] = Math.min(1, Math.max(0, interp));
      }
      return bars;
    }, [hasTrack, currentWaveform]);

    const hasLiveProgress =
      playbackProgress.positionSecs > 0 ||
      playbackProgress.durationSecs > 0 ||
      playbackProgress.isPlaying;

    const reportedDur =
      (hasLiveProgress && playbackProgress.durationSecs > 0
        ? playbackProgress.durationSecs
        : 0) || fallbackDuration;
    const duration = resolveEffectiveTrackDuration(currentTrack, reportedDur, isAudition);
    const strictCue = !isAudition && isVirtualCueTrack(currentTrack);
    const livePos = hasLiveProgress ? playbackProgress.positionSecs : fallbackPosition;
    const clampedLivePos = clampTrackSeekPosition(livePos, duration, strictCue);
    const displayedPos = isScrubbing
      ? clampTrackSeekPosition(scrubPosition, duration, strictCue)
      : clampedLivePos;
    const progressPct =
      duration > 0 ? Math.min(100, Math.max(0, (displayedPos / duration) * 100)) : 0;
    const clampedPct = Number.isFinite(progressPct)
      ? Math.min(100, Math.max(0, progressPct))
      : 0;

    const activeTrackId = !isAudition ? currentTrack?.id ?? null : null;
    const showAbLoopOverlay = Boolean(
      hasTrack &&
        duration > 0 &&
        activeTrackId &&
        abPassageLoop.mode !== 'off' &&
        abPassageLoop.trackId === activeTrackId &&
        abPassageLoop.pointASecs !== null,
    );
    const abPointAPct =
      showAbLoopOverlay && abPassageLoop.pointASecs !== null
        ? Math.min(100, Math.max(0, (abPassageLoop.pointASecs / duration) * 100))
        : 0;
    const abPointBPct =
      showAbLoopOverlay &&
      abPassageLoop.mode === 'looping' &&
      abPassageLoop.pointBSecs !== null
        ? Math.min(100, Math.max(abPointAPct, (abPassageLoop.pointBSecs / duration) * 100))
        : abPointAPct;

    const visibleBookmarks = useMemo(() => {
      if (!hasTrack || duration <= 0 || !activeTrackId || currentTrackBookmarks.length === 0) {
        return [];
      }
      return currentTrackBookmarks.filter((bm) => bm.trackId === activeTrackId);
    }, [hasTrack, duration, activeTrackId, currentTrackBookmarks]);

    const computeTimeFromClientX = useCallback(
      (clientX: number): { time: number; pct: number } => {
        const rail = railRef.current;
        if (!rail || duration <= 0) return { time: 0, pct: 0 };
        const rect = rail.getBoundingClientRect();
        if (rect.width <= 0) return { time: 0, pct: 0 };
        const pct = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
        return {
          time: clampTrackSeekPosition(pct * duration, duration, strictCue),
          pct: pct * 100,
        };
      },
      [duration, strictCue],
    );

    useEffect(() => {
      if (!isScrubbing) return;
      const onMove = (e: MouseEvent) => {
        const { time } = computeTimeFromClientX(e.clientX);
        setScrubPosition(time);
      };
      const onUp = (e: MouseEvent) => {
        const { time } = computeTimeFromClientX(e.clientX);
        setIsScrubbing(false);
        void seekPlayer(clampTrackSeekPosition(time, duration, strictCue));
      };
      window.addEventListener('mousemove', onMove);
      window.addEventListener('mouseup', onUp);
      return () => {
        window.removeEventListener('mousemove', onMove);
        window.removeEventListener('mouseup', onUp);
      };
    }, [isScrubbing, computeTimeFromClientX, seekPlayer, duration, strictCue]);

    return (
      <>
        {/* Top Precision Interactive Scrub Bar (anchored to relative <footer>) */}
        <div
          ref={railRef}
          role="slider"
          aria-label="播放进度"
          aria-valuemin={0}
          aria-valuemax={Math.round(duration)}
          aria-valuenow={Math.round(displayedPos)}
          onMouseDown={(e) => {
            if (!hasTrack || duration <= 0) return;
            const { time } = computeTimeFromClientX(e.clientX);
            setIsScrubbing(true);
            setScrubPosition(time);
          }}
          onMouseMove={(e) => {
            if (!hasTrack || duration <= 0) return;
            const { time, pct } = computeTimeFromClientX(e.clientX);
            setHoverTime(time);
            setHoverPercent(pct);
          }}
          onMouseLeave={() => {
            setHoverTime(null);
            setHoveredBookmark(null);
          }}
          className={`group absolute inset-x-0 -top-[5px] h-[11px] flex items-center ${
            hasTrack && duration > 0 ? 'cursor-pointer' : 'cursor-default'
          }`}
        >
          {waveformBars ? (
            <div
              data-waveform-dual-layer="true"
              className="relative w-full h-[11px] px-0.5 flex items-center"
            >
              <div className="pointer-events-none absolute inset-x-0 top-1/2 -translate-y-1/2 h-[1px] bg-white/[0.06]">
                <div
                  className="h-full bg-[#D4A853]/75 relative"
                  style={{ width: `${clampedPct}%` }}
                >
                  {duration > 0 && (
                    <span className="absolute right-0 top-1/2 -translate-y-1/2 translate-x-1/2 w-2 h-2 rounded-full bg-[#DFB968] opacity-0 group-hover:opacity-100 transition-opacity" />
                  )}
                </div>
              </div>
              <StaticWaveformTrack bars={waveformBars} barClassName="bg-white/[0.13]" />
              <div
                data-waveform-played-clip="true"
                className="pointer-events-none absolute inset-0 px-0.5 flex items-center"
                style={{
                  clipPath: `inset(0 ${(100 - clampedPct).toFixed(3)}% 0 0)`,
                }}
              >
                <StaticWaveformTrack bars={waveformBars} barClassName="bg-[#D4A853]" />
              </div>
            </div>
          ) : (
            <div className="w-full h-[2.5px] group-hover:h-[4px] transition-all bg-white/[0.08] overflow-visible relative">
              <div
                className="h-full bg-[#D4A853] relative"
                style={{ width: `${progressPct}%` }}
              >
                {hasTrack && duration > 0 && (
                  <span className="absolute right-0 top-1/2 -translate-y-1/2 translate-x-1/2 w-2.5 h-2.5 rounded-full bg-[#DFB968] opacity-0 group-hover:opacity-100 transition-opacity" />
                )}
              </div>
            </div>
          )}

          {/* Subtle Amber A-B Passage Loop Overlay */}
          {showAbLoopOverlay && (
            abPassageLoop.mode === 'looping' ? (
              <div
                className="pointer-events-none absolute top-0 bottom-0 bg-[#D4A853]/20 border-x border-[#D4A853]/70 z-10"
                style={{
                  left: `${abPointAPct}%`,
                  width: `${Math.max(0.4, abPointBPct - abPointAPct)}%`,
                }}
              />
            ) : (
              <div
                className="pointer-events-none absolute top-0 bottom-0 w-[2px] -translate-x-1/2 bg-[#D4A853] z-10"
                style={{ left: `${abPointAPct}%` }}
              />
            )
          )}

          {/* Crisp Amber Track Bookmark Pin Ticks */}
          {visibleBookmarks.map((bm) => {
            const bmPct = Math.min(99.6, Math.max(0.4, (bm.positionSecs / duration) * 100));
            const tip = `${formatPreciseDuration(bm.positionSecs)} · ${bm.label || '书签'}`;
            return (
              <button
                key={bm.id}
                type="button"
                title={tip}
                aria-label={tip}
                onMouseDown={(e) => {
                  e.stopPropagation();
                }}
                onMouseEnter={() => setHoveredBookmark(bm)}
                onMouseLeave={() =>
                  setHoveredBookmark((prev) => (prev?.id === bm.id ? null : prev))
                }
                onClick={(e) => {
                  e.stopPropagation();
                  e.preventDefault();
                  void seekPlayer(bm.positionSecs);
                }}
                className="absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-[3px] h-[11px] rounded-full bg-[#D4A853] hover:bg-[#F0C975] hover:shadow-[0_0_8px_rgba(212,168,83,0.85)] transition-all z-20 cursor-pointer after:content-[''] after:absolute after:-inset-x-1.5 after:-inset-y-1"
                style={{ left: `${bmPct}%` }}
              />
            );
          })}

          {hoveredBookmark && hasTrack && duration > 0 ? (
            <div
              className="pointer-events-none absolute -top-7 -translate-x-1/2 px-2 py-0.5 rounded bg-[#161920] border border-[#D4A853]/40 text-[11px] font-mono tabular-nums text-[#ECEEF2] shadow-panel whitespace-nowrap z-30"
              style={{
                left: `${Math.min(
                  94,
                  Math.max(6, (hoveredBookmark.positionSecs / duration) * 100),
                )}%`,
              }}
            >
              {formatPreciseDuration(hoveredBookmark.positionSecs)} ·{' '}
              {hoveredBookmark.label || '书签'}
            </div>
          ) : hoverTime !== null && hasTrack && duration > 0 ? (
            <div
              className="pointer-events-none absolute -top-7 -translate-x-1/2 px-2 py-0.5 rounded bg-[#161920] border border-white/[0.12] text-[11px] font-mono tabular-nums text-[#ECEEF2] shadow-panel z-30"
              style={{ left: `${Math.min(96, Math.max(4, hoverPercent))}%` }}
            >
              {formatDuration(hoverTime)}
            </div>
          ) : null}
        </div>

        {/* Tabular Playback Timestamps */}
        <div className="flex items-center gap-1.5 text-[11px] font-mono tabular-nums text-[#636978]">
          <span className="text-[#9BA1AE]">{formatDuration(displayedPos)}</span>
          <span>/</span>
          <span>{formatDuration(duration)}</span>
        </div>
      </>
    );
  },
);
PlaybackSeekSection.displayName = 'PlaybackSeekSection';

interface LiveBitrateTextProps {
  fallbackBitrateKbps?: number | null;
  withLeadingDot?: boolean;
  onClick?: () => void;
  title?: string;
}

function isReadableLocalFilePath(filePath?: string | null): filePath is string {
  if (!filePath) return false;
  const trimmed = filePath.trim();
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

const LiveBitrateText = React.memo<LiveBitrateTextProps>(
  ({ fallbackBitrateKbps, withLeadingDot = false, onClick, title }) => {
    const liveBitrateKbps = useAppStore((s) => s.playbackProgress.bitrateKbps);
    const label = formatBitrate(
      liveBitrateKbps > 0 ? liveBitrateKbps : fallbackBitrateKbps,
    );
    if (!label) return null;
    if (withLeadingDot) {
      return (
        <>
          <span className="text-[#636978] shrink-0">·</span>
          <span className="tabular-nums shrink-0">{label}</span>
        </>
      );
    }
    if (onClick) {
      return (
        <button
          type="button"
          onClick={onClick}
          title={title}
          className="inline-flex items-center text-[11px] font-mono tabular-nums text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors shrink-0 whitespace-nowrap cursor-pointer"
        >
          {label}
        </button>
      );
    }
    return (
      <span className="inline-flex items-center text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0 whitespace-nowrap">
        {label}
      </span>
    );
  },
);
LiveBitrateText.displayName = 'LiveBitrateText';

export const PlayerBar: React.FC = () => {
  const playback = useAppStore((s) => s.playback);
  const activeTrackAlbumId = !playback.isAudition
    ? (playback.currentTrack?.albumId ?? null)
    : null;
  const fallbackCoverComposite = useAppStore(
    useCallback(
      (s) => {
        if (!activeTrackAlbumId || activeTrackAlbumId.startsWith('optical::')) {
          return '';
        }
        const loc = getLocalAlbumCoverKey(s.localAlbums, activeTrackAlbumId);
        if (loc) return loc;
        return getDapAlbumCoverKey(s.dapSnapshot.albums, activeTrackAlbumId);
      },
      [activeTrackAlbumId],
    ),
  );
  const dapCacheProgress = useAppStore((s) => s.dapCacheProgress);
  const opticalCoverPath = useAppStore((s) => s.opticalSnapshot?.coverPath ?? null);
  const opticalCoverUpdatedAt = useAppStore((s) => s.opticalSnapshot?.coverUpdatedAt ?? 0);
  const opticalDiscId = useAppStore((s) => s.opticalSnapshot?.discId ?? null);
  const audioDevices = useAppStore((s) => s.audioDevices);
  const cloudStreamQueue = useAppStore((s) => s.cloudStreamQueue);
  const cloudStreamLoadingFsId = useAppStore((s) => s.cloudStreamLoadingFsId);
  const queueDrawerOpen = useAppStore((s) => s.queueDrawerOpen);
  const setQueueDrawerOpen = useAppStore((s) => s.setQueueDrawerOpen);
  const setNowPlayingOpen = useAppStore((s) => s.setNowPlayingOpen);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const inspectTrackPurity = useAppStore((s) => s.inspectTrackPurity);
  const setMiniMode = useAppStore((s) => s.setMiniMode);
  const togglePlay = useAppStore((s) => s.togglePlay);
  const seekPlayer = useAppStore((s) => s.seekPlayer);
  const nextTrack = useAppStore((s) => s.nextTrack);
  const prevTrack = useAppStore((s) => s.prevTrack);
  const setVolume = useAppStore((s) => s.setVolume);
  const setMuted = useAppStore((s) => s.setMuted);
  const cycleLoopMode = useAppStore((s) => s.cycleLoopMode);
  const abPassageLoop = useAppStore((s) => s.abPassageLoop);
  const cycleAbPassageLoop = useAppStore((s) => s.cycleAbPassageLoop);
  const upsertTrackBookmark = useAppStore((s) => s.upsertTrackBookmark);
  const downloadCurrentCloudTrack = useAppStore((s) => s.downloadCurrentCloudTrack);
  const setBitPerfectMode = useAppStore((s) => s.setBitPerfectMode);
  const locateCurrentTrackAlbum = useAppStore((s) => s.locateCurrentTrackAlbum);
  const setGracefulStopMode = useAppStore((s) => s.setGracefulStopMode);

  const [coverErr, setCoverErr] = useState(false);
  const [downloadingCurrent, setDownloadingCurrent] = useState(false);
  const [audioPopoverOpen, setAudioPopoverOpen] = useState(false);
  const [sleepTimerOpen, setSleepTimerOpen] = useState(false);
  const [togglingBitPerfect, setTogglingBitPerfect] = useState(false);
  const sleepTimerButtonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (queueDrawerOpen) {
      setAudioPopoverOpen(false);
      setSleepTimerOpen(false);
    }
  }, [queueDrawerOpen]);

  const isCloudStream = Boolean(playback.isAudition && playback.auditionTrack?.isCloudStream);
  const isCloudLoading = cloudStreamLoadingFsId !== null;
  const isDapCaching = Boolean(dapCacheProgress?.running);
  const isBuffering = Boolean(playback.buffering || isCloudLoading || isDapCaching);
  const bufferingLabel = dapCacheProgress?.running
    ? `正在缓存 ${Math.round(dapCacheProgress.progress)}% · ${formatSpeed(dapCacheProgress.speedBytesPerSec)}`
    : playback.bufferingText || '正在缓存曲目...';
  const hasCloudQueueNav = Boolean(
    isCloudStream && cloudStreamQueue && cloudStreamQueue.items.length > 1,
  );
  const canDownloadCurrentCloud = Boolean(
    isCloudStream &&
      (playback.auditionTrack?.fsId != null ||
        cloudStreamQueue?.items[cloudStreamQueue.currentIndex]?.fsId != null),
  );

  const activeTitle = playback.isAudition
    ? playback.auditionTrack?.title || (isCloudStream ? '云端播放' : '在线试听')
    : playback.currentTrack?.title || '未播放';

  const activeArtist = playback.isAudition
    ? [
        playback.auditionTrack?.artist || cloudStreamQueue?.artist || '',
        isCloudStream && cloudStreamQueue?.albumTitle ? cloudStreamQueue.albumTitle : '',
      ]
        .filter(Boolean)
        .join(' · ') || (isCloudStream ? '百度网盘' : '在线试听')
    : playback.currentTrack?.artist || '选择曲目开始播放';

  const activeLocalTrack = !playback.isAudition ? playback.currentTrack : null;
  const isOpticalTrack = Boolean(
    activeLocalTrack &&
      (activeLocalTrack.id.startsWith('optical::') ||
        activeLocalTrack.albumId.startsWith('optical::')),
  );
  const isLocalLibraryTrack = Boolean(
    activeLocalTrack &&
      !isOpticalTrack &&
      !activeLocalTrack.id.startsWith('dap::'),
  );
  const canUseAbLoop = Boolean(activeLocalTrack?.id);
  const activeAbLoopMode =
    canUseAbLoop &&
    activeLocalTrack &&
    abPassageLoop.trackId === activeLocalTrack.id
      ? abPassageLoop.mode
      : 'off';
  const abLoopTooltip = useMemo(() => {
    if (!canUseAbLoop) return '乐段 A-B 循环（仅支持本地、播放器或光驱音轨）';
    if (
      activeAbLoopMode === 'looping' &&
      abPassageLoop.pointASecs !== null &&
      abPassageLoop.pointBSecs !== null
    ) {
      return `乐段 A-B 循环中：${formatPreciseDuration(abPassageLoop.pointASecs)} -> ${formatPreciseDuration(abPassageLoop.pointBSecs)}（点击关闭）`;
    }
    if (activeAbLoopMode === 'pointA' && abPassageLoop.pointASecs !== null) {
      return `已设 A 点：${formatPreciseDuration(abPassageLoop.pointASecs)}（再次点击设定 B 点）`;
    }
    return '乐段 A-B 循环（点击设定 A 点）';
  }, [canUseAbLoop, activeAbLoopMode, abPassageLoop.pointASecs, abPassageLoop.pointBSecs]);

  const handleQuickAddBookmark = () => {
    if (!isLocalLibraryTrack) return;
    const state = useAppStore.getState();
    const prog = state.playbackProgress;
    const hasLive =
      prog.positionSecs > 0 || prog.durationSecs > 0 || prog.isPlaying;
    const livePos = hasLive ? prog.positionSecs : state.playback.positionSecs || 0;
    void upsertTrackBookmark(livePos);
  };

  const fallbackAlbumCover = useMemo(() => {
    if (!fallbackCoverComposite) {
      return {
        coverThumbPath: null as string | null,
        coverPath: null as string | null,
        coverUpdatedAt: undefined as number | undefined,
      };
    }
    const parts = fallbackCoverComposite.split('\0');
    if (parts.length < 3) {
      return {
        coverThumbPath: null as string | null,
        coverPath: parts[0] || null,
        coverUpdatedAt: undefined as number | undefined,
      };
    }
    const coverThumbPath = parts[0] || null;
    const coverPath = parts[1] || null;
    const updatedRaw = Number(parts[2]);
    const coverUpdatedAt =
      Number.isFinite(updatedRaw) && updatedRaw > 0 ? updatedRaw : undefined;
    return { coverThumbPath, coverPath, coverUpdatedAt };
  }, [fallbackCoverComposite]);

  const matchedAlbumCover = useMemo(() => {
    if (playback.isAudition) {
      return resolveCoverSrc(playback.auditionTrack?.coverUrl);
    }
    const track = playback.currentTrack;
    if (!track) return null;

    if (track.id.startsWith('optical::') || track.albumId.startsWith('optical::')) {
      const trackOpticalDiscId = track.albumId.startsWith('optical::')
        ? track.albumId.slice('optical::'.length)
        : track.id.startsWith('optical::')
          ? (track.id.split('::')[1] ?? null)
          : null;
      const matchesLoadedDisc =
        !opticalDiscId || !trackOpticalDiscId || trackOpticalDiscId === opticalDiscId;
      const rawOpticalCover = matchesLoadedDisc
        ? opticalCoverPath || track.coverThumbPath || track.coverPath || null
        : track.coverThumbPath || track.coverPath || null;
      const cacheBust =
        matchesLoadedDisc && opticalCoverUpdatedAt > 0 ? opticalCoverUpdatedAt : undefined;
      return resolveCoverSrc(rawOpticalCover, cacheBust);
    }

    const rawCover =
      track.coverThumbPath ||
      fallbackAlbumCover.coverThumbPath ||
      track.coverPath ||
      fallbackAlbumCover.coverPath ||
      null;
    return resolveCoverSrc(rawCover, fallbackAlbumCover.coverUpdatedAt);
  }, [
    playback.isAudition,
    playback.auditionTrack,
    playback.currentTrack,
    fallbackAlbumCover,
    opticalCoverPath,
    opticalCoverUpdatedAt,
    opticalDiscId,
  ]);

  useEffect(() => {
    setCoverErr(false);
  }, [matchedAlbumCover]);

  const fallbackDuration = resolveEffectiveTrackDuration(
    playback.currentTrack,
    playback.durationSecs,
    playback.isAudition,
  );
  const activeTrackKey = playback.isAudition
    ? `audition::${playback.auditionTrack?.fsId ?? playback.auditionTrack?.url ?? ''}`
    : `local::${playback.currentTrack?.id ?? ''}`;

  // True source specification (never mixer output)
  const specBadge = useMemo(() => {
    const sp = playback.signalPath;
    const opticalCddaFormat =
      isOpticalTrack &&
      playback.currentTrack?.format &&
      playback.currentTrack.format.toUpperCase().includes('CD-DA')
        ? playback.currentTrack.format
        : null;

    if (
      sp &&
      (sp.sourceSampleRate > 0 ||
        sp.sourceBitDepth > 0 ||
        (sp.sourceCodec && sp.sourceCodec.trim().length > 0))
    ) {
      return formatAudioSpec(
        sp.sourceSampleRate,
        sp.sourceBitDepth,
        opticalCddaFormat || sp.sourceCodec,
      );
    }
    if (!playback.isAudition && playback.currentTrack) {
      const t = playback.currentTrack;
      if (t.sampleRate > 0 || t.bitDepth > 0 || t.format) {
        return formatAudioSpec(t.sampleRate, t.bitDepth, t.format);
      }
    }
    if (playback.sampleRate > 0 || playback.bitDepth > 0) {
      return formatAudioSpec(
        playback.sampleRate,
        playback.bitDepth,
        playback.currentTrack?.format,
      );
    }
    if (playback.codecInfo && playback.codecInfo.trim()) {
      return playback.codecInfo.trim();
    }
    return null;
  }, [
    playback.signalPath,
    playback.isAudition,
    playback.currentTrack,
    playback.sampleRate,
    playback.bitDepth,
    playback.codecInfo,
    isOpticalTrack,
  ]);

  const specAlreadyHasBitrate = Boolean(specBadge && /(kbps|mbps)/i.test(specBadge));
  const fallbackBitrateKbps =
    playback.signalPath?.sourceBitrateKbps ||
    playback.bitrateKbps ||
    playback.currentTrack?.bitrateKbps ||
    0;

  const hasTrack = Boolean(playback.currentTrack || playback.auditionTrack);
  const canSwitchTrack = hasTrack && (!playback.isAudition || hasCloudQueueNav);
  const displayQueueCount =
    isCloudStream && cloudStreamQueue ? cloudStreamQueue.items.length : playback.queue.length;

  const bitPerfectEnabled = Boolean(playback.bitPerfectMode);
  const dopActive = Boolean(playback.dopActive);
  const ramPreloadActive = Boolean(playback.ramPreloadActive);
  const gracefulStopMode = (playback.gracefulStopMode || 'off') as GracefulStopMode;
  const gracefulStopTargetAt = playback.gracefulStopTargetAt ?? null;
  const gracefulStopWaitTrackEnd = playback.gracefulStopWaitTrackEnd ?? true;
  const hasActiveGracefulStop =
    gracefulStopMode === 'afterTrack' ||
    gracefulStopMode === 'afterAlbum' ||
    COUNTDOWN_SLEEP_MODES.has(gracefulStopMode);
  const gracefulStopButtonTitle =
    gracefulStopMode === 'afterTrack'
      ? '定时停止：本曲后停'
      : gracefulStopMode === 'afterAlbum'
        ? '定时停止：本专后停'
        : hasActiveGracefulStop
          ? '定时停止已开启（点击调整）'
          : '定时停止播放';

  const fallbackReasonText = useMemo(
    () => sanitizeFallbackReason(playback.deviceFallbackReason),
    [playback.deviceFallbackReason],
  );
  const hasDeviceFallback = Boolean(
    playback.deviceFallbackReason && playback.deviceFallbackReason.trim(),
  );
  const standbyDeviceLabel = useMemo(() => {
    if (hasDeviceFallback) return null;
    const raw = playback.standbyDeviceName?.trim();
    if (!raw) return null;
    return formatFriendlyDeviceName(raw) || raw;
  }, [hasDeviceFallback, playback.standbyDeviceName]);
  const isIdleExclusiveReleased = Boolean(
    playback.idleExclusiveReleased && !playback.isPlaying,
  );
  const channelGuardActive = Boolean(playback.channelGuardActive);

  const signalPurityPill = useMemo(() => {
    const sp = playback.signalPath;
    const q = sp?.quality;
    const isIdleOrMissing = !q || q === 'idle';
    const exclusiveLive = isIdleOrMissing
      ? Boolean(sp ? sp.exclusiveActive : playback.wasapiExclusive)
      : Boolean(sp?.exclusiveActive);
    const sampleRateMismatch = Boolean(
      !isIdleOrMissing &&
        !dopActive &&
        sp &&
        sp.sourceSampleRate > 0 &&
        sp.outputSampleRate > 0 &&
        sp.sourceSampleRate < 2_800_000 &&
        sp.sourceSampleRate !== sp.outputSampleRate,
    );
    const channelMismatch = Boolean(
      !isIdleOrMissing &&
        !dopActive &&
        sp &&
        sp.sourceChannels > 0 &&
        sp.outputChannels > 0 &&
        sp.sourceChannels !== sp.outputChannels,
    );

    if (hasDeviceFallback) {
      if (exclusiveLive) {
        return {
          label: '无损高清',
          dotClass: 'bg-sky-400',
          pillClass: 'bg-sky-500/12 text-sky-300 border-sky-500/25 hover:bg-sky-500/20',
        };
      }
      return {
        label: '系统混音',
        dotClass: 'bg-amber-400',
        pillClass:
          'bg-amber-500/12 text-amber-300 border-amber-500/25 hover:bg-amber-500/20',
      };
    }

    if (dopActive && exclusiveLive && bitPerfectEnabled && !standbyDeviceLabel) {
      return {
        label: 'DoP 原生',
        dotClass: 'bg-[#34d399]',
        pillClass:
          'bg-emerald-500/12 text-emerald-300 border-emerald-500/25 hover:bg-emerald-500/20',
      };
    }

    if (
      !standbyDeviceLabel &&
      !channelGuardActive &&
      !sampleRateMismatch &&
      !channelMismatch &&
      ((q === 'bitPerfect' && exclusiveLive) ||
        (isIdleOrMissing && exclusiveLive && bitPerfectEnabled))
    ) {
      return {
        label: '源码直通',
        dotClass: 'bg-emerald-400',
        pillClass:
          'bg-emerald-500/12 text-emerald-300 border-emerald-500/25 hover:bg-emerald-500/20',
      };
    }

    if (q === 'highQualityLossless' || exclusiveLive) {
      return {
        label: '无损高清',
        dotClass: 'bg-sky-400',
        pillClass: 'bg-sky-500/12 text-sky-300 border-sky-500/25 hover:bg-sky-500/20',
      };
    }
    return {
      label: '系统混音',
      dotClass: 'bg-amber-400',
      pillClass: 'bg-amber-500/12 text-amber-300 border-amber-500/25 hover:bg-amber-500/20',
    };
  }, [
    dopActive,
    playback.signalPath,
    playback.wasapiExclusive,
    bitPerfectEnabled,
    hasDeviceFallback,
    standbyDeviceLabel,
    channelGuardActive,
  ]);

  const configuredDeviceId = playback.audioDevice || 'auto';
  const isUsingFallbackOrStandby = Boolean(hasDeviceFallback || standbyDeviceLabel);
  const activeDeviceRaw =
    playback.activeAudioDevice && playback.activeAudioDevice !== 'auto'
      ? playback.activeAudioDevice
      : isUsingFallbackOrStandby
        ? 'auto'
        : configuredDeviceId;

  const activeOutputLabel = useMemo(() => {
    const directActive = formatFriendlyDeviceName(playback.activeDeviceName);
    if (directActive) return directActive;

    const signalOutName = formatFriendlyDeviceName(playback.signalPath?.outputDeviceName);
    if (signalOutName) return signalOutName;

    if (activeDeviceRaw && activeDeviceRaw !== 'auto') {
      const matched = audioDevices.find(
        (d) => d.id === activeDeviceRaw || d.name === activeDeviceRaw,
      );
      const matchedFriendly = formatFriendlyDeviceName(matched?.name);
      if (matchedFriendly) return matchedFriendly;
    }

    if (!isUsingFallbackOrStandby) {
      const configuredFriendly = formatFriendlyDeviceName(playback.configuredDeviceName);
      if (configuredFriendly) return configuredFriendly;
    }

    if (!activeDeviceRaw || activeDeviceRaw === 'auto') {
      const def = audioDevices.find((d) => d.isDefault && d.id !== 'auto');
      const defFriendly = formatFriendlyDeviceName(def?.name);
      if (defFriendly) return defFriendly;
    }

    return formatFriendlyDeviceName(activeDeviceRaw) || '系统默认';
  }, [
    playback.activeDeviceName,
    playback.signalPath?.outputDeviceName,
    playback.configuredDeviceName,
    activeDeviceRaw,
    audioDevices,
    isUsingFallbackOrStandby,
  ]);

  const outputPillTooltip = useMemo(() => {
    const releaseSuffix = isIdleExclusiveReleased
      ? ' · 独占锁已暂释 · 继续播放自动重锁'
      : '';
    if (hasDeviceFallback) {
      const reason = fallbackReasonText || '音频输出设备已回退至系统默认';
      return `${reason}（当前输出：${activeOutputLabel}）${releaseSuffix}`;
    }
    if (standbyDeviceLabel) {
      return `当前输出：${activeOutputLabel}（已绑定外置 DAC「${standbyDeviceLabel}」待机离线，开启电源后自动接管）${releaseSuffix}`;
    }
    if (isIdleExclusiveReleased) {
      return `当前输出：${activeOutputLabel}（独占锁已暂释 · 继续播放自动重锁）· 点击查看信号链路与切换设备`;
    }
    return `音频输出：${activeOutputLabel}${playback.wasapiExclusive ? '（WASAPI 独占）' : ''} · 点击查看信号链路与切换设备`;
  }, [
    hasDeviceFallback,
    fallbackReasonText,
    activeOutputLabel,
    standbyDeviceLabel,
    isIdleExclusiveReleased,
    playback.wasapiExclusive,
  ]);

  const handleToggleAudioPopover = () => {
    const nextOpen = !audioPopoverOpen;
    if (nextOpen) {
      setQueueDrawerOpen(false);
      setSleepTimerOpen(false);
    }
    setAudioPopoverOpen(nextOpen);
  };

  const handleToggleSleepTimer = () => {
    const nextOpen = !sleepTimerOpen;
    if (nextOpen) {
      setAudioPopoverOpen(false);
      setQueueDrawerOpen(false);
    }
    setSleepTimerOpen(nextOpen);
  };

  const handleLocateActiveTrack = () => {
    if (playback.isAudition || !playback.currentTrack) return;
    setAudioPopoverOpen(false);
    setSleepTimerOpen(false);
    setQueueDrawerOpen(false);
    if (isOpticalTrack) {
      setNowPlayingOpen(false);
      setWorkspace('optical');
      return;
    }
    locateCurrentTrackAlbum();
  };

  const canInspectActivePurity = Boolean(
    !isOpticalTrack &&
      activeLocalTrack &&
      isReadableLocalFilePath(activeLocalTrack.filePath),
  );

  const specBadgeTooltip = isOpticalTrack
    ? '打开光驱工作台'
    : canInspectActivePurity
      ? '查看音源频谱与位深'
      : '查看信号链路与输出设备';

  const handleSpecBadgeClick = () => {
    if (isOpticalTrack) {
      setAudioPopoverOpen(false);
      setSleepTimerOpen(false);
      setQueueDrawerOpen(false);
      setNowPlayingOpen(false);
      setWorkspace('optical');
      return;
    }
    if (activeLocalTrack && isReadableLocalFilePath(activeLocalTrack.filePath)) {
      setAudioPopoverOpen(false);
      setSleepTimerOpen(false);
      setQueueDrawerOpen(false);
      void inspectTrackPurity(activeLocalTrack.filePath, activeLocalTrack.title);
      return;
    }
    handleToggleAudioPopover();
  };

  const handleToggleBitPerfect = async (nextEnabled?: boolean) => {
    const target = nextEnabled !== undefined ? nextEnabled : !bitPerfectEnabled;
    setTogglingBitPerfect(true);
    try {
      await setBitPerfectMode(target);
    } finally {
      setTogglingBitPerfect(false);
    }
  };

  const handleVolumeWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    if (bitPerfectEnabled) return;
    e.preventDefault();
    const step = e.deltaY < 0 ? 5 : -5;
    const base = playback.muted ? 0 : playback.volume;
    const next = Math.max(0, Math.min(100, base + step));
    if (playback.muted && next > 0) {
      void setMuted(false);
    }
    void setVolume(next);
  };

  const handleDownloadCurrentCloud = async () => {
    setDownloadingCurrent(true);
    try {
      await downloadCurrentCloudTrack();
    } finally {
      setDownloadingCurrent(false);
    }
  };

  const LoopIcon =
    playback.loopMode === 'one'
      ? Repeat1
      : playback.loopMode === 'shuffle'
        ? Shuffle
        : Repeat;

  const loopLabel =
    playback.loopMode === 'one'
      ? '单曲循环'
      : playback.loopMode === 'shuffle'
        ? '随机播放'
        : '列表循环';

  const VolumeIcon =
    playback.muted || (!bitPerfectEnabled && playback.volume === 0)
      ? VolumeX
      : !bitPerfectEnabled && playback.volume < 45
        ? Volume1
        : Volume2;

  return (
    <div className="relative shrink-0 z-[38] select-none">
      {/* Unified DAC & Signal Path Popover */}
      {audioPopoverOpen && (
        <Suspense fallback={null}>
          <UnifiedAudioOutputPopover
            open={audioPopoverOpen}
            onClose={() => setAudioPopoverOpen(false)}
          />
        </Suspense>
      )}

      {/* Sleep Timer Popover */}
      <SleepTimerPopover
        open={sleepTimerOpen}
        onClose={() => setSleepTimerOpen(false)}
        triggerRef={sleepTimerButtonRef}
        currentMode={gracefulStopMode}
        targetAt={gracefulStopTargetAt}
        waitTrackEnd={gracefulStopWaitTrackEnd}
        onSelectMode={setGracefulStopMode}
      />

      {/* Virtualized Slide-Up Playback Queue Drawer */}
      {queueDrawerOpen && (
        <Suspense fallback={null}>
          <QueueDrawer />
        </Suspense>
      )}

      {/* Main Player Surface */}
      <footer className="relative h-[82px] bg-[#121419] border-t border-white/[0.07] px-5 flex items-center justify-between gap-4">
        {/* Left: Square Album Cover + Track Info + Source Spec & Signal Purity */}
        <div className="flex items-center gap-3 min-w-0 w-[35%]">
          <button
            type="button"
            onClick={() => {
              if (!hasTrack) return;
              setAudioPopoverOpen(false);
              setSleepTimerOpen(false);
              setQueueDrawerOpen(false);
              setNowPlayingOpen(true);
            }}
            disabled={!hasTrack}
            title="展开歌词与数字画册"
            aria-label="展开歌词与数字画册"
            className={`group relative w-[50px] h-[50px] rounded-lg bg-[#111318] border border-white/[0.08] overflow-hidden shrink-0 flex items-center justify-center transition-colors ${
              hasTrack
                ? 'cursor-pointer hover:border-[#D4A853]/45 focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/60'
                : 'cursor-default'
            }`}
          >
            {matchedAlbumCover && !coverErr ? (
              <img
                src={matchedAlbumCover}
                alt={activeTitle}
                decoding="async"
                onError={() => setCoverErr(true)}
                className="w-full h-full object-cover"
              />
            ) : (
              <VinylCoverPlaceholder iconSize="sm" spinning={playback.isPlaying} />
            )}
            {hasTrack && (
              <span className="pointer-events-none absolute inset-0 bg-[#0C0D10]/55 opacity-0 group-hover:opacity-100 transition-opacity flex items-center justify-center">
                <Maximize2 className="w-4 h-4 text-[#ECEEF2]" />
              </span>
            )}
          </button>

          <div className="min-w-0 flex-1">
            {!playback.isAudition && playback.currentTrack ? (
              <button
                type="button"
                onClick={handleLocateActiveTrack}
                title={
                  isOpticalTrack
                    ? `${activeTitle} · 打开光驱工作台`
                    : `${activeTitle} · 跳转至所属专辑详情 (Ctrl+L)`
                }
                className="block max-w-full text-left text-[13px] font-medium text-[#ECEEF2] hover:text-[#D4A853] truncate leading-tight transition-colors cursor-pointer"
              >
                {activeTitle}
              </button>
            ) : (
              <p
                title={activeTitle}
                className="text-[13px] font-medium text-[#ECEEF2] truncate leading-tight"
              >
                {activeTitle}
              </p>
            )}
            {!playback.isAudition && playback.currentTrack ? (
              <button
                type="button"
                onClick={handleLocateActiveTrack}
                title={
                  isOpticalTrack
                    ? `${activeArtist} · 打开光驱工作台`
                    : `${activeArtist} · 跳转至所属专辑详情 (Ctrl+L)`
                }
                className="block max-w-full text-left text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] hover:underline underline-offset-2 truncate mt-0.5 leading-tight transition-colors cursor-pointer"
              >
                {activeArtist}
              </button>
            ) : (
              <p
                title={activeArtist}
                className="text-[12px] text-[#9BA1AE] truncate mt-0.5 leading-tight"
              >
                {activeArtist}
              </p>
            )}
            <div className="flex items-center gap-1.5 mt-1 flex-nowrap overflow-hidden min-w-0 text-[11px]">
              {isBuffering && (
                <span
                  title={bufferingLabel}
                  className="inline-flex items-center gap-1 font-mono tabular-nums text-[#D4A853] min-w-0 shrink whitespace-nowrap"
                >
                  <Loader2 className="w-3 h-3 animate-spin shrink-0" />
                  <span className="truncate max-w-[196px]">
                    {bufferingLabel}
                  </span>
                </span>
              )}

              {!isBuffering && playback.isAudition && (
                <>
                  {isCloudStream ? (
                    <span className="inline-flex items-center gap-1 text-[#9BA1AE] shrink-0 whitespace-nowrap">
                      <Cloud className="w-3 h-3 shrink-0" />
                      <span>云端播放</span>
                    </span>
                  ) : (
                    <span className="inline-flex items-center gap-1 text-[#9BA1AE] shrink-0 whitespace-nowrap">
                      <Radio className="w-3 h-3 shrink-0" />
                      <span>在线试听</span>
                    </span>
                  )}
                  {(specBadge || hasTrack) && (
                    <span className="text-[#636978] shrink-0">·</span>
                  )}
                </>
              )}

              {/* Clickable Signal Purity Pill (single core transport status badge) */}
              {hasTrack && (
                <button
                  type="button"
                  onClick={handleToggleAudioPopover}
                  title={
                    hasDeviceFallback
                      ? `${fallbackReasonText || '音频输出设备已回退'}（点击查看信号链路）`
                      : isIdleExclusiveReleased
                        ? '独占锁已暂释 · 继续播放自动重锁（点击查看信号链路）'
                        : '查看信号链路与输出设备'
                  }
                  className={`inline-flex items-center gap-1 px-1.5 py-[1px] rounded text-[11px] font-medium border transition-colors shrink-0 whitespace-nowrap ${
                    audioPopoverOpen
                      ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                      : signalPurityPill.pillClass
                  }`}
                >
                  <span
                    className={`w-1.5 h-1.5 rounded-full shrink-0 ${signalPurityPill.dotClass}`}
                  />
                  <span>{signalPurityPill.label}</span>
                </button>
              )}

              {/* Clean unbordered mono audio specs separated by · */}
              {specBadge ? (
                <>
                  {hasTrack && <span className="text-[#636978] shrink-0">·</span>}
                  <button
                    type="button"
                    onClick={handleSpecBadgeClick}
                    title={`${specBadge} · ${specBadgeTooltip}`}
                    className="inline-flex items-center gap-1 font-mono tabular-nums text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors min-w-0 shrink overflow-hidden whitespace-nowrap cursor-pointer"
                  >
                    <span className="truncate">{specBadge}</span>
                    {!specAlreadyHasBitrate && (
                      <LiveBitrateText
                        fallbackBitrateKbps={fallbackBitrateKbps}
                        withLeadingDot
                      />
                    )}
                  </button>
                </>
              ) : hasTrack ? (
                <LiveBitrateText
                  fallbackBitrateKbps={fallbackBitrateKbps}
                  onClick={handleSpecBadgeClick}
                  title={specBadgeTooltip}
                />
              ) : null}

              {hasTrack && ramPreloadActive && (
                <>
                  <span className="text-[#636978] shrink-0">·</span>
                  <button
                    type="button"
                    onClick={handleToggleAudioPopover}
                    title="已预载至内存"
                    className="font-mono tabular-nums text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors shrink-0 whitespace-nowrap"
                  >
                    RAM
                  </button>
                </>
              )}

              {hasTrack && hasDeviceFallback && (
                <>
                  <span className="text-[#636978] shrink-0">·</span>
                  <button
                    type="button"
                    onClick={handleToggleAudioPopover}
                    title={fallbackReasonText || '输出设备已回退至系统默认'}
                    className="inline-flex items-center gap-1 text-amber-300 hover:text-amber-200 transition-colors shrink-0 whitespace-nowrap"
                  >
                    <AlertTriangle className="w-3 h-3 shrink-0" />
                    <span>输出已回退</span>
                  </button>
                </>
              )}

              {playback.playbackError && (
                <>
                  <span className="text-[#636978] shrink-0">·</span>
                  <span
                    title={playback.playbackError}
                    className="inline-flex items-center gap-1 text-rose-300 min-w-0 shrink max-w-[180px] whitespace-nowrap"
                  >
                    <AlertCircle className="w-3 h-3 shrink-0" />
                    <span className="truncate">{playback.playbackError}</span>
                  </span>
                </>
              )}
            </div>
          </div>
        </div>

        {/* Center: Transport Controls + Isolated 250ms Seek Bar & Timestamps */}
        <div className="flex flex-col items-center justify-center gap-1 w-[26%] pt-[3px]">
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => void cycleLoopMode()}
              title={`循环模式：${loopLabel}`}
              className={`p-1.5 rounded-lg transition-colors shrink-0 ${
                playback.loopMode !== 'list'
                  ? 'text-[#D4A853] bg-[#D4A853]/12'
                  : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
              }`}
            >
              <LoopIcon className="w-4 h-4" />
            </button>

            <button
              type="button"
              onClick={() => void prevTrack()}
              disabled={!canSwitchTrack || isCloudLoading}
              title={hasCloudQueueNav ? '上一首云端单曲' : '上一曲'}
              className="p-2 rounded-lg text-[#ECEEF2] hover:bg-white/[0.06] disabled:opacity-35 disabled:cursor-not-allowed transition-colors shrink-0"
            >
              <SkipBack className="w-4 h-4 fill-current" />
            </button>

            <button
              type="button"
              onClick={() => void togglePlay()}
              disabled={!hasTrack || isCloudLoading}
              title={
                isBuffering
                  ? bufferingLabel
                  : playback.isPlaying
                    ? '暂停 (Space)'
                    : '播放 (Space)'
              }
              className="w-9 h-9 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] flex items-center justify-center disabled:opacity-40 disabled:cursor-not-allowed transition-colors active:scale-95 shrink-0"
            >
              {isBuffering ? (
                <Loader2 className="w-4 h-4 animate-spin" />
              ) : playback.isPlaying ? (
                <Pause className="w-4 h-4 fill-current" />
              ) : (
                <Play className="w-4 h-4 fill-current ml-0.5" />
              )}
            </button>

            <button
              type="button"
              onClick={() => void nextTrack()}
              disabled={!canSwitchTrack || isCloudLoading}
              title={hasCloudQueueNav ? '下一首云端单曲' : '下一曲'}
              className="p-2 rounded-lg text-[#ECEEF2] hover:bg-white/[0.06] disabled:opacity-35 disabled:cursor-not-allowed transition-colors shrink-0"
            >
              <SkipForward className="w-4 h-4 fill-current" />
            </button>

            <button
              type="button"
              onClick={cycleAbPassageLoop}
              disabled={!canUseAbLoop || isCloudLoading}
              title={abLoopTooltip}
              aria-label="乐段 A-B 循环"
              aria-pressed={activeAbLoopMode !== 'off'}
              className={`px-1.5 h-7 rounded-lg border text-[11px] font-mono font-medium tabular-nums inline-flex items-center justify-center transition-colors shrink-0 whitespace-nowrap disabled:opacity-35 disabled:cursor-not-allowed ${
                activeAbLoopMode === 'looping'
                  ? 'bg-[#D4A853]/18 text-[#D4A853] border-[#D4A853]/45 hover:bg-[#D4A853]/25'
                  : activeAbLoopMode === 'pointA'
                    ? 'bg-[#D4A853]/10 text-[#D4A853] border-[#D4A853]/30 hover:bg-[#D4A853]/18'
                    : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] border-transparent'
              }`}
            >
              {activeAbLoopMode === 'pointA' ? 'A·' : 'A-B'}
            </button>

            {isLocalLibraryTrack && (
              <button
                type="button"
                onClick={handleQuickAddBookmark}
                title="在当前位置添加书签"
                aria-label="在当前位置添加书签"
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#D4A853] hover:bg-white/[0.05] transition-colors shrink-0"
              >
                <BookmarkPlus className="w-4 h-4" />
              </button>
            )}
          </div>

          <PlaybackSeekSection
            hasTrack={hasTrack}
            trackKey={activeTrackKey}
            currentTrack={playback.currentTrack}
            isAudition={playback.isAudition}
            fallbackPosition={playback.positionSecs || 0}
            fallbackDuration={fallbackDuration}
            seekPlayer={seekPlayer}
          />
        </div>

        {/* Right: Cloud Single Download + Output Device Pill + Bit-Perfect/Volume + Queue */}
        <div className="flex items-center justify-end gap-2 w-[39%] min-w-0">
          {canDownloadCurrentCloud && (
            <button
              type="button"
              onClick={() => void handleDownloadCurrentCloud()}
              disabled={downloadingCurrent}
              title="下载当前播放的云端单曲"
              className="px-2.5 py-1.5 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/25 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors disabled:opacity-50"
            >
              {downloadingCurrent ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Download className="w-3.5 h-3.5" />
              )}
              <span>下载此曲</span>
            </button>
          )}

          {/* Clickable Output Device Quick-Switch Button */}
          <button
            type="button"
            onClick={handleToggleAudioPopover}
            title={outputPillTooltip}
            className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 min-w-0 shrink ${
              isIdleExclusiveReleased ? 'max-w-[196px]' : 'max-w-[156px]'
            } transition-colors ${
              audioPopoverOpen
                ? 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/25'
                : hasDeviceFallback
                  ? 'bg-amber-500/10 text-amber-200 border-amber-500/25 hover:bg-amber-500/15'
                  : standbyDeviceLabel
                    ? 'bg-white/[0.04] hover:bg-white/[0.08] border-white/[0.09] text-[#ECEEF2]'
                    : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] border-white/[0.08]'
            }`}
          >
            <span
              className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                hasDeviceFallback
                  ? 'bg-amber-400'
                  : standbyDeviceLabel
                    ? 'bg-amber-400/65'
                    : isIdleExclusiveReleased
                      ? 'bg-[#D4A853]'
                      : playback.wasapiExclusive
                        ? 'bg-emerald-400'
                        : 'bg-[#636978]'
              }`}
            />
            <span className="truncate">{activeOutputLabel}</span>
            {isIdleExclusiveReleased && (
              <span
                title="独占锁已暂释 · 继续播放自动重锁"
                className="text-[11px] font-normal text-[#D4A853] shrink-0 whitespace-nowrap"
              >
                · 已暂释
              </span>
            )}
          </button>

          {/* Bit-Perfect 0.0 dB Volume Lock OR Software Volume Slider */}
          {bitPerfectEnabled ? (
            <div className="flex items-center gap-1 shrink-0">
              <button
                type="button"
                onClick={() => void setMuted(!playback.muted)}
                title={playback.muted ? '取消静音' : '静音'}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] transition-colors"
              >
                <VolumeIcon className="w-4 h-4" />
              </button>
              <button
                type="button"
                disabled={togglingBitPerfect}
                onClick={() => void handleToggleBitPerfect(false)}
                title="已锁定 0.0 dB 源码直通，点击切换为软件音量"
                className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-emerald-500/10 hover:bg-emerald-500/18 border border-emerald-500/25 text-emerald-300 text-[11px] font-mono font-medium tabular-nums transition-colors disabled:opacity-50"
              >
                {togglingBitPerfect ? (
                  <Loader2 className="w-3 h-3 animate-spin shrink-0" />
                ) : (
                  <Lock className="w-3 h-3 shrink-0" />
                )}
                <span>0.0 dB</span>
              </button>
            </div>
          ) : (
            <div
              onWheel={handleVolumeWheel}
              title="滚动滚轮调节音量 (±5%)"
              className="flex items-center gap-1.5 group shrink-0"
            >
              <button
                type="button"
                onClick={() => void setMuted(!playback.muted)}
                title={playback.muted ? '取消静音' : '静音'}
                className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] transition-colors"
              >
                <VolumeIcon className="w-4 h-4" />
              </button>
              <input
                type="range"
                min={0}
                max={100}
                value={playback.muted ? 0 : playback.volume}
                onChange={(e) => {
                  const v = Number(e.target.value);
                  if (playback.muted && v > 0) void setMuted(false);
                  void setVolume(v);
                }}
                aria-label="音量"
                className="hires-slider w-20"
              />
              <span className="w-8 text-right font-mono text-[11px] tabular-nums text-[#636978]">
                {playback.muted ? 0 : playback.volume}%
              </span>
              <button
                type="button"
                disabled={togglingBitPerfect}
                onClick={() => void handleToggleBitPerfect(true)}
                title="锁定 0.0 dB 源码直通"
                aria-label="锁定 0.0 dB 源码直通"
                className="p-1.5 rounded-lg text-[#636978] hover:text-[#D4A853] hover:bg-white/[0.05] transition-colors disabled:opacity-50"
              >
                {togglingBitPerfect ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                ) : (
                  <Unlock className="w-3.5 h-3.5" />
                )}
              </button>
            </div>
          )}

          <div className="h-4 w-[1px] bg-white/[0.08] shrink-0" />

          {/* Permanent Minimalist Sleep Timer Button */}
          <button
            ref={sleepTimerButtonRef}
            type="button"
            onClick={handleToggleSleepTimer}
            aria-expanded={sleepTimerOpen}
            aria-label="定时停止播放"
            title={gracefulStopButtonTitle}
            className={`inline-flex items-center gap-1 rounded-lg border shrink-0 whitespace-nowrap transition-colors ${
              hasActiveGracefulStop
                ? 'px-2 py-1.5 bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border-[#D4A853]/35 text-[#D4A853] text-[11px] font-mono font-medium tabular-nums'
                : sleepTimerOpen
                  ? 'p-1.5 bg-[#D4A853]/12 border-[#D4A853]/30 text-[#D4A853]'
                  : 'p-1.5 bg-transparent hover:bg-white/[0.05] border-transparent text-[#9BA1AE] hover:text-[#ECEEF2]'
            }`}
          >
            <Timer className="w-4 h-4 shrink-0" />
            {hasActiveGracefulStop && (
              <SleepTimerButtonLabel
                mode={gracefulStopMode}
                targetAt={gracefulStopTargetAt}
                waitTrackEnd={gracefulStopWaitTrackEnd}
              />
            )}
          </button>

          <button
            type="button"
            onClick={() => {
              const next = !queueDrawerOpen;
              if (next) {
                setAudioPopoverOpen(false);
                setSleepTimerOpen(false);
              }
              setQueueDrawerOpen(next);
            }}
            title="播放队列"
            className={`inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] font-medium transition-colors shrink-0 ${
              queueDrawerOpen
                ? 'bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/25'
                : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] border border-transparent'
            }`}
          >
            <ListMusic className="w-4 h-4" />
            <span className="font-mono tabular-nums text-[11px]">
              {displayQueueCount}
            </span>
          </button>

          <button
            type="button"
            onClick={() => {
              setAudioPopoverOpen(false);
              setSleepTimerOpen(false);
              setQueueDrawerOpen(false);
              void setMiniMode(true);
            }}
            title="切换桌面置顶迷你转盘"
            aria-label="切换桌面置顶迷你转盘"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#D4A853] hover:bg-white/[0.05] border border-transparent hover:border-white/[0.08] transition-colors shrink-0"
          >
            <Minimize2 className="w-4 h-4" />
          </button>
        </div>
      </footer>
    </div>
  );
};
