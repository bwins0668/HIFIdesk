import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlignLeft,
  Bookmark,
  BookmarkPlus,
  BookOpen,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Cloud,
  Disc3,
  ExternalLink,
  FileText,
  Focus,
  Image as ImageIcon,
  Loader2,
  LocateFixed,
  Music2,
  Radio,
  RefreshCw,
  Repeat,
  Save,
  Upload,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react';
import type {
  AudioSignalPath,
  BookletImageItem,
  BookletPdfItem,
  LyricLine,
  StereoTelemetrySnapshot,
  TrackMediaAssets,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  isTauriRuntime,
  parseIpcError,
  resolveCoverSrc,
  tauriApi,
} from '../api/tauri';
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

type DrawerTab = 'lyrics' | 'booklet';

const EMPTY_BOOKLET_IMAGES: BookletImageItem[] = [];
const EMPTY_BOOKLET_PDFS: BookletPdfItem[] = [];
const EMPTY_BOOKLET_PATHS: string[] = [];
const autoMatchedLyricsTrackIds = new Set<string>();

function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (target.isContentEditable) return true;
  return false;
}

interface LyricCluster {
  timeSecs: number;
  primary: string;
  secondary?: string[];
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

function hasBlockingHigherOverlay(): boolean {
  const s = useAppStore.getState();
  return Boolean(
    s.opticalRipModalOpen ||
      s.cueSplitModalOpen ||
      s.editionDiffModalOpen ||
      s.purityModalOpen ||
      s.batchPurityModalOpen ||
      s.duplicateEditionsModalOpen ||
      s.coverRematchModalOpen ||
      s.commandPaletteOpen ||
      s.passwordPromptTask ||
      s.loginModalOpen ||
      s.baiduWizardModalOpen ||
      s.detailOpen ||
      s.queueDrawerOpen ||
      (typeof document !== 'undefined' && document.querySelector(TOP_MODAL_SELECTOR)),
  );
}

function resolveSignalPurityBadge(
  signalPath: AudioSignalPath | null | undefined,
  hasTrack: boolean,
  opts: {
    wasapiExclusive: boolean;
    bitPerfectMode: boolean;
    dopActive: boolean;
    hasFallbackReason: boolean;
    hasStandbyDevice: boolean;
    channelGuardActive: boolean;
  },
): {
  label: string;
  dotClass: string;
  textClass: string;
  pillClass: string;
} {
  const {
    wasapiExclusive,
    bitPerfectMode,
    dopActive,
    hasFallbackReason,
    hasStandbyDevice,
    channelGuardActive,
  } = opts;
  const quality = signalPath?.quality;
  const isIdle = !quality || quality === 'idle';
  const exclusiveLive = isIdle
    ? Boolean(signalPath ? signalPath.exclusiveActive : wasapiExclusive)
    : Boolean(signalPath?.exclusiveActive);
  const bitPerfectLive = isIdle
    ? Boolean(signalPath ? signalPath.bitPerfectActive : bitPerfectMode)
    : Boolean(signalPath?.bitPerfectActive);
  const sampleRateMismatch = Boolean(
    !isIdle &&
      !dopActive &&
      signalPath &&
      signalPath.sourceSampleRate > 0 &&
      signalPath.outputSampleRate > 0 &&
      signalPath.sourceSampleRate < 2_800_000 &&
      signalPath.sourceSampleRate !== signalPath.outputSampleRate,
  );
  const channelMismatch = Boolean(
    !isIdle &&
      !dopActive &&
      signalPath &&
      signalPath.sourceChannels > 0 &&
      signalPath.outputChannels > 0 &&
      signalPath.sourceChannels !== signalPath.outputChannels,
  );

  if (!hasTrack && isIdle) {
    return {
      label: '信号待机',
      dotClass: 'bg-[#636978]',
      textClass: 'text-[#9BA1AE]',
      pillClass: 'bg-white/[0.05] text-[#9BA1AE] border-white/[0.08]',
    };
  }
  if (!exclusiveLive) {
    const exclusiveFallback = hasFallbackReason || (wasapiExclusive && !isIdle);
    return {
      label: exclusiveFallback ? '独占已回退' : '系统混音',
      dotClass: 'bg-amber-400',
      textClass: 'text-amber-300',
      pillClass: 'bg-amber-500/12 text-amber-300 border-amber-500/25',
    };
  }
  if (hasFallbackReason) {
    return {
      label: '无损高清',
      dotClass: 'bg-sky-400',
      textClass: 'text-[#ECEEF2]',
      pillClass: 'bg-sky-500/12 text-sky-300 border-sky-500/25',
    };
  }
  if (sampleRateMismatch) {
    return {
      label: '独占重采样',
      dotClass: 'bg-amber-400',
      textClass: 'text-amber-300',
      pillClass: 'bg-amber-500/12 text-amber-300 border-amber-500/25',
    };
  }
  if (
    dopActive &&
    hasTrack &&
    exclusiveLive &&
    bitPerfectLive &&
    !hasStandbyDevice
  ) {
    return {
      label: 'DoP 原生',
      dotClass: 'bg-emerald-400',
      textClass: 'text-[#ECEEF2]',
      pillClass: 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25',
    };
  }
  if (
    Boolean(signalPath?.bitPerfectActive) &&
    Boolean(signalPath?.exclusiveActive) &&
    !hasStandbyDevice &&
    !channelGuardActive &&
    !sampleRateMismatch &&
    !channelMismatch &&
    (quality === 'bitPerfect' || (isIdle && bitPerfectMode))
  ) {
    return {
      label: '源码直通',
      dotClass: 'bg-emerald-400',
      textClass: 'text-[#ECEEF2]',
      pillClass: 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25',
    };
  }
  return {
    label: '无损高清',
    dotClass: 'bg-sky-400',
    textClass: 'text-[#ECEEF2]',
    pillClass: 'bg-sky-500/12 text-sky-300 border-sky-500/25',
  };
}

function resolveLyricSourceLabel(source: string | null | undefined): string | null {
  if (source === 'lrcFile') return '外挂 .lrc';
  if (source === 'embedded') return '内嵌标签';
  if (source === 'onlineCache') return '在线匹配';
  return null;
}

function formatLyricOffsetLabel(offsetMs: number): string {
  const secs = offsetMs / 1000;
  if (Math.abs(secs) < 0.001) return '0.0s';
  return `${secs > 0 ? '+' : ''}${secs.toFixed(1)}s`;
}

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

// ============================================================================
// Isolated 4Hz Synced Lyrics Viewport (ONLY subscriber to playbackProgress)
// ============================================================================

interface SyncedLyricsViewportProps {
  trackId: string | null;
  effectiveTrackDuration: number;
  strictCueBounds: boolean;
  syncedLyrics: LyricLine[];
  plainLyrics: string | null;
  lyricSource: string | null;
  lyricOffsetMs: number;
  loading: boolean;
  onlineLyricsLoading: boolean;
  hasTrack: boolean;
  isAudition: boolean;
  isOpticalTrack: boolean;
  bookletCount: number;
  pureFocusMode: boolean;
  dimChrome: boolean;
  onOpenBooklet: () => void;
  onMatchOnlineLyrics: () => void;
  onImportLocalLrc: () => void;
  seekPlayer: (positionSecs: number) => Promise<void>;
}

const SyncedLyricsViewport = React.memo<SyncedLyricsViewportProps>(
  ({
    trackId,
    effectiveTrackDuration,
    strictCueBounds,
    syncedLyrics,
    plainLyrics,
    lyricSource,
    lyricOffsetMs,
    loading,
    onlineLyricsLoading,
    hasTrack,
    isAudition,
    isOpticalTrack,
    bookletCount,
    pureFocusMode,
    dimChrome,
    onOpenBooklet,
    onMatchOnlineLyrics,
    onImportLocalLrc,
    seekPlayer,
  }) => {
    const rawPositionSecs = useAppStore((s) => s.playbackProgress.positionSecs);
    const positionSecs = clampTrackSeekPosition(
      rawPositionSecs,
      effectiveTrackDuration,
      strictCueBounds,
    );
    const offsetSecs = lyricOffsetMs / 1000;

    const scrollContainerRef = useRef<HTMLDivElement | null>(null);
    const lineButtonRefs = useRef<Record<number, HTMLButtonElement | null>>({});
    const manualPauseTimerRef = useRef<number | null>(null);
    const initialScrolledTrackRef = useRef<string | null>(null);
    const [autoScrollPaused, setAutoScrollPaused] = useState(false);

    const lyricClusters = useMemo(
      () => groupSyncedLyrics(syncedLyrics),
      [syncedLyrics],
    );

    const hasBilingual = useMemo(
      () => lyricClusters.some((c) => Boolean(c.secondary && c.secondary.length > 0)),
      [lyricClusters],
    );

    const activeIndex = useMemo(
      () => findActiveClusterIndex(lyricClusters, positionSecs - offsetSecs),
      [lyricClusters, positionSecs, offsetSecs],
    );

    const clearPauseTimer = useCallback(() => {
      if (manualPauseTimerRef.current !== null) {
        window.clearTimeout(manualPauseTimerRef.current);
        manualPauseTimerRef.current = null;
      }
    }, []);

    const scrollToLine = useCallback((index: number, behavior: ScrollBehavior) => {
      const lineEl = lineButtonRefs.current[index];
      if (!lineEl) return;
      lineEl.scrollIntoView({ behavior, block: 'center' });
    }, []);

    // Reset viewport when switching tracks
    useEffect(() => {
      clearPauseTimer();
      setAutoScrollPaused(false);
      initialScrolledTrackRef.current = null;
      if (scrollContainerRef.current) {
        scrollContainerRef.current.scrollTo({ top: 0, behavior: 'auto' });
      }
    }, [trackId, clearPauseTimer]);

    useEffect(() => {
      return () => {
        clearPauseTimer();
      };
    }, [clearPauseTimer]);

    // Smoothly auto-scroll active lyric cluster into center view
    useEffect(() => {
      if (lyricClusters.length === 0 || activeIndex < 0 || autoScrollPaused) return;
      const isInitialForTrack = initialScrolledTrackRef.current !== trackId;
      scrollToLine(activeIndex, isInitialForTrack ? 'auto' : 'smooth');
      initialScrolledTrackRef.current = trackId;
    }, [activeIndex, autoScrollPaused, lyricClusters.length, trackId, scrollToLine]);

    const handleUserScrollIntent = useCallback(() => {
      if (lyricClusters.length === 0) return;
      setAutoScrollPaused(true);
      clearPauseTimer();
      manualPauseTimerRef.current = window.setTimeout(() => {
        setAutoScrollPaused(false);
        manualPauseTimerRef.current = null;
      }, 4500);
    }, [lyricClusters.length, clearPauseTimer]);

    const handleRecenterActiveLine = useCallback(() => {
      clearPauseTimer();
      setAutoScrollPaused(false);
      if (activeIndex >= 0) {
        scrollToLine(activeIndex, 'smooth');
      }
    }, [activeIndex, clearPauseTimer, scrollToLine]);

    const handleSeekLine = useCallback(
      (timeSecs: number) => {
        clearPauseTimer();
        setAutoScrollPaused(false);
        const clampedTarget = clampTrackSeekPosition(
          timeSecs + offsetSecs,
          effectiveTrackDuration,
          strictCueBounds,
        );
        void seekPlayer(clampedTarget);
      },
      [clearPauseTimer, seekPlayer, offsetSecs, effectiveTrackDuration, strictCueBounds],
    );

    const sourceBadge = resolveLyricSourceLabel(lyricSource);

    if (loading || (onlineLyricsLoading && lyricClusters.length === 0 && !plainLyrics?.trim())) {
      return (
        <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 px-8 text-center">
          <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
          <p className="text-[13px] text-[#9BA1AE]">
            {onlineLyricsLoading ? '正在匹配在线同步歌词...' : '正在读取歌词与画册资源...'}
          </p>
        </div>
      );
    }

    if (lyricClusters.length > 0) {
      return (
        <div className="relative flex-1 min-h-0 flex flex-col">
          {/* Subtle Lyric Meta Bar */}
          <div
            className={`px-6 py-2 border-b border-white/[0.05] flex items-center justify-between gap-3 text-[11px] text-[#636978] shrink-0 transition-opacity ${
              dimChrome
                ? 'opacity-0 hover:opacity-100 duration-500'
                : 'opacity-100 duration-300'
            }`}
          >
            <div className="flex items-center gap-1.5 min-w-0 font-mono tabular-nums text-[#9BA1AE]">
              {sourceBadge && (
                <>
                  <span>{sourceBadge}</span>
                  <span className="text-[#636978]">·</span>
                </>
              )}
              <span>{lyricClusters.length} 句时间轴</span>
              {hasBilingual && (
                <>
                  <span className="text-[#636978]">·</span>
                  <span>双语</span>
                </>
              )}
            </div>
            <span title="点击任意歌词行跳转播放" className="truncate">
              点击任意歌词行跳转播放
            </span>
          </div>

          {/* Scrollable Synchronized Lyrics Feed (Bilingual Clusters) */}
          <div
            ref={scrollContainerRef}
            onWheel={handleUserScrollIntent}
            onTouchMove={handleUserScrollIntent}
            className="flex-1 min-h-0 overflow-y-auto px-6 sm:px-10 pt-[14vh] pb-[30vh]"
          >
            <div className="max-w-[680px] mx-auto space-y-1.5">
              {lyricClusters.map((cluster, idx) => {
                const isActive = idx === activeIndex;
                const isPast = activeIndex >= 0 && idx < activeIndex;
                const displayPrimary = cluster.primary || '· · ·';
                const translations = cluster.secondary ?? [];
                return (
                  <button
                    key={`${cluster.timeSecs}-${idx}`}
                    ref={(el) => {
                      lineButtonRefs.current[idx] = el;
                    }}
                    type="button"
                    onClick={() => handleSeekLine(cluster.timeSecs)}
                    className={`group relative w-full text-left px-4 py-2.5 rounded-xl border transition-all duration-200 flex items-baseline gap-4 ${
                      isActive
                        ? pureFocusMode
                          ? 'bg-[#121419] border-[#D4A853]/30 text-[#ECEEF2]'
                          : 'bg-[#161920] border-[#D4A853]/30 text-[#ECEEF2]'
                        : 'bg-transparent border-transparent hover:bg-white/[0.03] hover:border-white/[0.06]'
                    }`}
                  >
                    {isActive && (
                      <span className="absolute left-0 top-2.5 bottom-2.5 w-[3px] rounded-r-full bg-[#D4A853]" />
                    )}
                    <span
                      className={`w-12 shrink-0 font-mono text-[11px] tabular-nums transition-colors ${
                        isActive
                          ? 'text-[#D4A853] font-medium'
                          : 'text-[#636978]/70 group-hover:text-[#9BA1AE]'
                      }`}
                    >
                      {formatDuration(Math.max(0, cluster.timeSecs + offsetSecs))}
                    </span>
                    <span className="flex-1 min-w-0 flex flex-col">
                      <span
                        className={`block break-words leading-relaxed transition-colors ${
                          isActive
                            ? 'text-[15px] font-medium text-[#ECEEF2]'
                            : isPast
                              ? 'text-[13px] text-[#636978] group-hover:text-[#9BA1AE]'
                              : 'text-[13px] text-[#9BA1AE] group-hover:text-[#ECEEF2]'
                        }`}
                      >
                        {displayPrimary}
                      </span>
                      {translations.length > 0 && (
                        <span className="mt-1 flex flex-col gap-0.5">
                          {translations.map((sub, subIdx) => (
                            <span
                              key={subIdx}
                              className={`block text-[12px] leading-relaxed break-words transition-colors ${
                                isActive
                                  ? 'text-[#D4A853]/85'
                                  : isPast
                                    ? 'text-[#636978]/80 group-hover:text-[#9BA1AE]'
                                    : 'text-[#9BA1AE]/80 group-hover:text-[#ECEEF2]/85'
                              }`}
                            >
                              {sub}
                            </span>
                          ))}
                        </span>
                      )}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>

          {/* Floating Recenter Pill when User Scrolled Away */}
          {autoScrollPaused && activeIndex >= 0 && (
            <button
              type="button"
              onClick={handleRecenterActiveLine}
              className="absolute right-6 bottom-5 px-3 py-1.5 rounded-lg bg-[#161920]/95 hover:bg-[#1C2029] border border-[#D4A853]/35 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 shadow-popover transition-colors"
            >
              <LocateFixed className="w-3.5 h-3.5" />
              <span>回到当前句</span>
            </button>
          )}
        </div>
      );
    }

    const trimmedPlain = plainLyrics?.trim() || '';
    if (trimmedPlain.length > 0) {
      const plainLines = trimmedPlain.split(/\r?\n/);
      return (
        <div className="flex-1 min-h-0 flex flex-col">
          <div
            className={`px-6 py-2 border-b border-white/[0.05] flex items-center justify-between gap-3 text-[11px] text-[#636978] shrink-0 transition-opacity ${
              dimChrome
                ? 'opacity-0 hover:opacity-100 duration-500'
                : 'opacity-100 duration-300'
            }`}
          >
            <div className="flex items-center gap-1.5 font-mono text-[#9BA1AE]">
              {sourceBadge && (
                <>
                  <span>{sourceBadge}</span>
                  <span className="text-[#636978]">·</span>
                </>
              )}
              <span>文本歌词</span>
            </div>
            <span className="font-mono tabular-nums">{plainLines.length} 行</span>
          </div>
          <div className="flex-1 min-h-0 overflow-y-auto px-6 sm:px-10 py-8">
            <div className="max-w-[640px] mx-auto space-y-2">
              {plainLines.map((line, idx) =>
                line.trim().length === 0 ? (
                  <div key={idx} className="h-3" />
                ) : (
                  <p
                    key={idx}
                    className="text-[15px] text-[#ECEEF2]/90 leading-7 break-words"
                  >
                    {line}
                  </p>
                ),
              )}
            </div>
          </div>
        </div>
      );
    }

    return (
      <div className="flex-1 min-h-0 flex flex-col items-center justify-center px-8 text-center">
        <div className="w-12 h-12 rounded-xl bg-[#121419] border border-white/[0.07] flex items-center justify-center text-[#636978] mb-4">
          <Music2 className="w-5 h-5" />
        </div>
        <p className="text-[15px] font-medium text-[#ECEEF2]">
          {hasTrack ? '当前曲目暂无歌词' : '当前未播放曲目'}
        </p>
        <p className="text-[12px] text-[#636978] mt-1.5 max-w-[380px] leading-relaxed">
          {!hasTrack
            ? '在本地曲库、播放器或光驱中选择曲目后即可查看同步歌词与内页画册。'
            : isAudition
              ? '在线试听与云端音频暂不支持读取本地 .lrc 或内嵌歌词。'
              : isOpticalTrack
                ? '可尝试在线匹配歌词，或切换至「内页画册」浏览碟内扫描件。'
                : '支持在线匹配同步歌词、导入本地 .lrc 文件或读取同目录与内嵌歌词。'}
        </p>
        {hasTrack && !isAudition && (
          <div className="mt-5 flex items-center justify-center gap-2.5 flex-wrap">
            <button
              type="button"
              onClick={onMatchOnlineLyrics}
              disabled={onlineLyricsLoading}
              className="px-3.5 py-2 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[#D4A853] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${onlineLyricsLoading ? 'animate-spin' : ''}`} />
              <span>匹配歌词</span>
            </button>
            <button
              type="button"
              onClick={onImportLocalLrc}
              disabled={onlineLyricsLoading}
              className="px-3.5 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.09] text-[#ECEEF2] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <Upload className="w-3.5 h-3.5 text-[#9BA1AE]" />
              <span>导入 .lrc</span>
            </button>
            {bookletCount > 0 && (
              <button
                type="button"
                onClick={onOpenBooklet}
                className="px-3.5 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.09] text-[#ECEEF2] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors"
              >
                <BookOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                <span className="tabular-nums">查看内页画册 ({bookletCount})</span>
              </button>
            )}
          </div>
        )}
        {(!hasTrack || isAudition) && bookletCount > 0 && (
          <button
            type="button"
            onClick={onOpenBooklet}
            className="mt-5 px-3.5 py-2 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[#D4A853] text-[13px] font-medium inline-flex items-center gap-2 transition-colors"
          >
            <BookOpen className="w-4 h-4" />
            <span className="tabular-nums">查看内页画册 ({bookletCount})</span>
          </button>
        )}
      </div>
    );
  },
);
SyncedLyricsViewport.displayName = 'SyncedLyricsViewport';

// ============================================================================
// High-Res Digital Booklet & PDF Viewer (Isolated from 4Hz Playback Progress)
// ============================================================================

interface BookletGalleryViewportProps {
  trackId: string | null;
  images: BookletImageItem[];
  pdfs: BookletPdfItem[];
  loading: boolean;
  active: boolean;
  pureFocusMode: boolean;
  dimChrome: boolean;
}

const BookletGalleryViewport = React.memo<BookletGalleryViewportProps>(
  ({ trackId, images, pdfs, loading, active, pureFocusMode, dimChrome }) => {
    const [viewMode, setViewMode] = useState<'images' | 'pdf'>(() =>
      images.length === 0 && pdfs.length > 0 ? 'pdf' : 'images',
    );
    const [activeIndex, setActiveIndex] = useState(0);
    const [activePdfIndex, setActivePdfIndex] = useState(0);
    const [zoomed, setZoomed] = useState(false);
    const [failedPaths, setFailedPaths] = useState<Record<string, boolean>>({});

    const viewerScrollRef = useRef<HTMLDivElement | null>(null);
    const thumbRefs = useRef<Record<number, HTMLButtonElement | null>>({});

    const bookletSignature = useMemo(() => {
      const imgSig =
        images.length > 0
          ? `${images.length}:${images[0].path}:${images[images.length - 1].path}`
          : '0';
      const pdfSig =
        pdfs.length > 0
          ? `${pdfs.length}:${pdfs[0].path}:${pdfs[pdfs.length - 1].path}`
          : '0';
      return `${imgSig}|${pdfSig}`;
    }, [images, pdfs]);

    // Reset page, PDF index, mode & zoom on track/booklet change
    useEffect(() => {
      setActiveIndex(0);
      setActivePdfIndex(0);
      setZoomed(false);
      setFailedPaths({});
      setViewMode(images.length === 0 && pdfs.length > 0 ? 'pdf' : 'images');
    }, [trackId, bookletSignature, images.length, pdfs.length]);

    // Center scroll gently when zooming into 175% while keeping all edges reachable
    useEffect(() => {
      const el = viewerScrollRef.current;
      if (!el) return;
      if (!zoomed) {
        el.scrollTo({ top: 0, left: 0, behavior: 'auto' });
        return;
      }
      const raf = window.requestAnimationFrame(() => {
        const maxLeft = Math.max(0, el.scrollWidth - el.clientWidth);
        const maxTop = Math.max(0, el.scrollHeight - el.clientHeight);
        el.scrollTo({
          left: Math.round(maxLeft * 0.5),
          top: Math.round(maxTop * 0.2),
          behavior: 'auto',
        });
      });
      return () => window.cancelAnimationFrame(raf);
    }, [zoomed]);

    const safeIndex =
      images.length > 0 ? Math.min(Math.max(0, activeIndex), images.length - 1) : 0;

    // Reset viewer scroll offset when switching page
    useEffect(() => {
      if (viewerScrollRef.current) {
        viewerScrollRef.current.scrollTo({ top: 0, left: 0, behavior: 'auto' });
      }
      const thumbEl = thumbRefs.current[safeIndex];
      if (thumbEl) {
        thumbEl.scrollIntoView({ behavior: 'smooth', inline: 'center', block: 'nearest' });
      }
    }, [safeIndex]);

    const goPrevPage = useCallback(() => {
      setActiveIndex((prev) => {
        if (prev <= 0) return 0;
        setZoomed(false);
        return prev - 1;
      });
    }, []);

    const goNextPage = useCallback(() => {
      setActiveIndex((prev) => {
        const last = Math.max(0, images.length - 1);
        if (prev >= last) return last;
        setZoomed(false);
        return prev + 1;
      });
    }, [images.length]);

    // Capture-phase Left/Right and [ / ] page navigation when image booklet mode is active
    useEffect(() => {
      if (!active || viewMode !== 'images' || images.length <= 1) return;
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.ctrlKey || e.metaKey || e.altKey) return;
        if (isTypingTarget(e.target)) return;
        if (hasBlockingHigherOverlay()) return;
        if (e.key === 'ArrowLeft' || e.key === '[') {
          e.preventDefault();
          e.stopImmediatePropagation();
          goPrevPage();
        } else if (e.key === 'ArrowRight' || e.key === ']') {
          e.preventDefault();
          e.stopImmediatePropagation();
          goNextPage();
        }
      };
      window.addEventListener('keydown', onKeyDown, true);
      return () => window.removeEventListener('keydown', onKeyDown, true);
    }, [active, viewMode, images.length, goPrevPage, goNextPage]);

    const handleOpenExternalPdf = useCallback(async (pdfPath: string) => {
      try {
        await tauriApi.systemOpenFile(pdfPath);
      } catch (err) {
        useAppStore.getState().pushToast({
          tone: 'error',
          title: '打开画册文件失败',
          description: parseIpcError(err).message,
        });
      }
    }, []);

    if (loading) {
      return (
        <div className="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 px-8 text-center">
          <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
          <p className="text-[13px] text-[#9BA1AE]">正在扫描专辑数字画册...</p>
        </div>
      );
    }

    if (images.length === 0 && pdfs.length === 0) {
      return (
        <div className="flex-1 min-h-0 flex flex-col items-center justify-center px-8 text-center">
          <div className="w-12 h-12 rounded-xl bg-[#121419] border border-white/[0.07] flex items-center justify-center text-[#636978] mb-4">
            <BookOpen className="w-5 h-5" />
          </div>
          <p className="text-[15px] font-medium text-[#ECEEF2]">
            当前专辑未附带内页画册
          </p>
          <p className="text-[12px] text-[#636978] mt-1.5 max-w-[400px] leading-relaxed">
            支持自动读取专辑目录及 scans / booklet / artwork / covers 子目录中的扫描件与 PDF 画册（JPG / PNG / WebP / PDF）。
          </p>
        </div>
      );
    }

    const effectiveMode: 'images' | 'pdf' =
      viewMode === 'pdf' && pdfs.length > 0
        ? 'pdf'
        : images.length > 0
          ? 'images'
          : 'pdf';

    if (effectiveMode === 'pdf' && pdfs.length > 0) {
      const safePdfIdx = Math.min(Math.max(0, activePdfIndex), pdfs.length - 1);
      const activePdf = pdfs[safePdfIdx];
      return (
        <div className="flex-1 min-h-0 flex flex-col p-4 sm:p-5 gap-3.5 overflow-hidden">
          {/* PDF Booklet Toolbar */}
          <div
            className={`flex items-center justify-between gap-3 px-3.5 py-2 rounded-xl bg-[#121419] border border-white/[0.07] shrink-0 transition-opacity ${
              dimChrome
                ? 'opacity-0 hover:opacity-100 focus-within:opacity-100 duration-500'
                : 'opacity-100 duration-300'
            }`}
          >
            <div className="min-w-0 flex items-center gap-2">
              <FileText className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
              <span
                title={activePdf.fileName}
                className="text-[13px] font-medium text-[#ECEEF2] truncate"
              >
                {activePdf.fileName}
              </span>
              {activePdf.sizeBytes > 0 && (
                <>
                  <span className="text-[#636978] text-[11px] shrink-0">·</span>
                  <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                    {formatBytes(activePdf.sizeBytes)}
                  </span>
                </>
              )}
            </div>

            <div className="flex items-center gap-2 shrink-0">
              {images.length > 0 && (
                <div className="inline-flex items-center gap-1 p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07]">
                  <button
                    type="button"
                    onClick={() => setViewMode('images')}
                    className="px-2 py-1 rounded-md text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors tabular-nums"
                  >
                    扫描画页 ({images.length})
                  </button>
                  <button
                    type="button"
                    onClick={() => setViewMode('pdf')}
                    className="px-2 py-1 rounded-md text-[11px] font-medium bg-[#D4A853]/15 text-[#D4A853] tabular-nums"
                  >
                    PDF ({pdfs.length})
                  </button>
                </div>
              )}

              <button
                type="button"
                onClick={() => void handleOpenExternalPdf(activePdf.path)}
                title="使用系统默认阅读器打开 PDF"
                className="px-2.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] hover:border-[#D4A853]/35 text-[12px] font-medium text-[#ECEEF2] hover:text-[#D4A853] inline-flex items-center gap-1.5 transition-colors"
              >
                <ExternalLink className="w-3.5 h-3.5 shrink-0" />
                <span>外部阅读器打开</span>
              </button>
            </div>
          </div>

          {/* Embedded PDF Viewer */}
          <div className="flex-1 min-h-0 overflow-hidden">
            <iframe
              src={resolveCoverSrc(activePdf.path) ?? undefined}
              title={activePdf.fileName}
              className="w-full h-full rounded-lg border border-white/[0.07] bg-[#121419]"
            />
          </div>

          {/* Multi-PDF File Strip */}
          {pdfs.length > 1 && (
            <div
              className={`shrink-0 rounded-xl bg-[#121419] border border-white/[0.07] px-3 py-2 flex items-center gap-2 overflow-x-auto transition-opacity ${
                dimChrome
                  ? 'opacity-0 hover:opacity-100 focus-within:opacity-100 duration-500'
                  : 'opacity-100 duration-300'
              }`}
            >
              {pdfs.map((pdf, idx) => {
                const isSelected = idx === safePdfIdx;
                return (
                  <button
                    key={`${pdf.path}-${idx}`}
                    type="button"
                    onClick={() => setActivePdfIndex(idx)}
                    title={pdf.fileName}
                    className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors ${
                      isSelected
                        ? 'bg-[#D4A853]/14 border-[#D4A853]/35 text-[#D4A853]'
                        : 'bg-[#161920] hover:bg-white/[0.06] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2]'
                    }`}
                  >
                    <FileText className="w-3.5 h-3.5 shrink-0" />
                    <span className="max-w-[200px] truncate">{pdf.fileName}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      );
    }

    const currentItem = images[safeIndex];
    const currentSrc = resolveCoverSrc(currentItem.path);
    const currentFailed = Boolean(failedPaths[currentItem.path]);
    const hasPrev = safeIndex > 0;
    const hasNext = safeIndex < images.length - 1;

    return (
      <div className="flex-1 min-h-0 flex flex-col p-4 sm:p-5 gap-3.5 overflow-hidden">
        {/* Booklet Viewer Toolbar */}
        <div
          className={`flex items-center justify-between gap-3 px-3.5 py-2 rounded-xl bg-[#121419] border border-white/[0.07] shrink-0 transition-opacity ${
            dimChrome
              ? 'opacity-0 hover:opacity-100 focus-within:opacity-100 duration-500'
              : 'opacity-100 duration-300'
          }`}
        >
          <div className="min-w-0 flex items-center gap-2">
            <ImageIcon className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
            <span
              title={currentItem.fileName}
              className="text-[13px] font-medium text-[#ECEEF2] truncate"
            >
              {currentItem.fileName}
            </span>
            {currentItem.sizeBytes > 0 && (
              <>
                <span className="text-[#636978] text-[11px] shrink-0">·</span>
                <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                  {formatBytes(currentItem.sizeBytes)}
                </span>
              </>
            )}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {pdfs.length > 0 && (
              <div className="inline-flex items-center gap-1 p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07]">
                <button
                  type="button"
                  onClick={() => setViewMode('images')}
                  className="px-2 py-1 rounded-md text-[11px] font-medium bg-[#D4A853]/15 text-[#D4A853] tabular-nums"
                >
                  扫描画页 ({images.length})
                </button>
                <button
                  type="button"
                  onClick={() => setViewMode('pdf')}
                  className="px-2 py-1 rounded-md text-[11px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors tabular-nums"
                >
                  PDF ({pdfs.length})
                </button>
              </div>
            )}
            {images.length > 1 && (
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={goPrevPage}
                  disabled={!hasPrev}
                  title="上一页 (← / [)"
                  aria-label="上一页"
                  className="p-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[#ECEEF2] disabled:opacity-35 disabled:cursor-not-allowed transition-colors"
                >
                  <ChevronLeft className="w-3.5 h-3.5" />
                </button>
                <span className="px-2 font-mono text-[12px] tabular-nums text-[#9BA1AE]">
                  {safeIndex + 1} / {images.length}
                </span>
                <button
                  type="button"
                  onClick={goNextPage}
                  disabled={!hasNext}
                  title="下一页 (→ / ])"
                  aria-label="下一页"
                  className="p-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[#ECEEF2] disabled:opacity-35 disabled:cursor-not-allowed transition-colors"
                >
                  <ChevronRight className="w-3.5 h-3.5" />
                </button>
              </div>
            )}

            <div className="h-4 w-px bg-white/[0.08]" />

            <button
              type="button"
              onClick={() => setZoomed((z) => !z)}
              title={zoomed ? '还原至 100% 适配视图' : '放大至 175% 查看细节'}
              className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-mono tabular-nums font-medium inline-flex items-center gap-1.5 transition-colors ${
                zoomed
                  ? 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/30'
                  : 'bg-[#161920] hover:bg-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] border-white/[0.07]'
              }`}
            >
              {zoomed ? (
                <ZoomOut className="w-3.5 h-3.5" />
              ) : (
                <ZoomIn className="w-3.5 h-3.5" />
              )}
              <span>{zoomed ? '175%' : '100%'}</span>
            </button>
          </div>
        </div>

        {/* Main High-Res Viewer Stage */}
        <div
          className={`relative flex-1 min-h-0 rounded-xl border border-white/[0.07] overflow-hidden transition-colors duration-500 ${
            pureFocusMode ? 'bg-[#090A0D]' : 'bg-[#0C0D10]'
          }`}
        >
          <div
            ref={viewerScrollRef}
            className={`w-full h-full overflow-auto ${
              zoomed ? 'p-6' : 'p-4 flex items-center justify-center'
            }`}
          >
            {currentSrc && !currentFailed ? (
              zoomed ? (
                <img
                  src={currentSrc}
                  alt={currentItem.fileName}
                  decoding="async"
                  onClick={() => setZoomed(false)}
                  onError={() =>
                    setFailedPaths((prev) => ({ ...prev, [currentItem.path]: true }))
                  }
                  className="block w-[175%] max-w-none h-auto rounded-lg select-none cursor-zoom-out shadow-panel"
                />
              ) : (
                <div className="w-full h-full flex items-center justify-center">
                  <img
                    src={currentSrc}
                    alt={currentItem.fileName}
                    decoding="async"
                    onClick={() => setZoomed(true)}
                    onError={() =>
                      setFailedPaths((prev) => ({ ...prev, [currentItem.path]: true }))
                    }
                    className="max-w-full max-h-full object-contain rounded-lg select-none cursor-zoom-in shadow-panel"
                  />
                </div>
              )
            ) : (
              <div className="flex flex-col items-center justify-center text-center gap-2 text-[#636978]">
                <ImageIcon className="w-8 h-8 opacity-50" />
                <p className="text-[13px] text-[#9BA1AE]">无法加载该画册扫描页</p>
                <p
                  title={currentItem.fileName}
                  className="text-[11px] font-mono text-[#636978] truncate max-w-[320px]"
                >
                  {currentItem.fileName}
                </p>
              </div>
            )}
          </div>

          {/* Pinned Side Navigation Controls */}
          {images.length > 1 && hasPrev && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                goPrevPage();
              }}
              aria-label="上一页"
              title="上一页 (← / [)"
              className="absolute left-3 top-1/2 -translate-y-1/2 w-9 h-9 rounded-full bg-[#121419]/90 hover:bg-[#161920] border border-white/[0.12] text-[#ECEEF2] flex items-center justify-center shadow-popover transition-colors"
            >
              <ChevronLeft className="w-4 h-4" />
            </button>
          )}
          {images.length > 1 && hasNext && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                goNextPage();
              }}
              aria-label="下一页"
              title="下一页 (→ / ])"
              className="absolute right-3 top-1/2 -translate-y-1/2 w-9 h-9 rounded-full bg-[#121419]/90 hover:bg-[#161920] border border-white/[0.12] text-[#ECEEF2] flex items-center justify-center shadow-popover transition-colors"
            >
              <ChevronRight className="w-4 h-4" />
            </button>
          )}

          {/* Subtle Non-Blocking Zoom Hint */}
          {currentSrc && !currentFailed && (
            <div className="pointer-events-none absolute right-3 bottom-3 px-2.5 py-1 rounded-md bg-[#121419]/90 border border-white/[0.08] text-[11px] font-mono tabular-nums text-[#9BA1AE]">
              {zoomed ? '175% · 点击还原' : '100% · 点击放大至 175%'}
            </div>
          )}
        </div>

        {/* Bottom Thumbnail Strip */}
        <div
          className={`shrink-0 rounded-xl bg-[#121419] border border-white/[0.07] px-3 py-2.5 transition-opacity ${
            dimChrome
              ? 'opacity-0 hover:opacity-100 focus-within:opacity-100 duration-500'
              : 'opacity-100 duration-300'
          }`}
        >
          <div className="flex items-center gap-2 overflow-x-auto pb-0.5">
            {images.map((item, idx) => {
              const isSelected = idx === safeIndex;
              const thumbSrc = resolveCoverSrc(item.path);
              const thumbFailed = Boolean(failedPaths[item.path]);
              return (
                <button
                  key={`${item.path}-${idx}`}
                  ref={(el) => {
                    thumbRefs.current[idx] = el;
                  }}
                  type="button"
                  onClick={() => {
                    setActiveIndex(idx);
                    setZoomed(false);
                  }}
                  title={item.fileName}
                  className={`relative w-16 h-16 rounded-lg overflow-hidden shrink-0 border bg-[#0C0D10] transition-all flex items-center justify-center ${
                    isSelected
                      ? 'border-[#D4A853] ring-1 ring-[#D4A853]/50 opacity-100'
                      : 'border-white/[0.08] opacity-65 hover:opacity-100 hover:border-white/[0.2]'
                  }`}
                >
                  {thumbSrc && !thumbFailed ? (
                    <img
                      src={thumbSrc}
                      alt={item.fileName}
                      loading="lazy"
                      decoding="async"
                      onError={() =>
                        setFailedPaths((prev) => ({ ...prev, [item.path]: true }))
                      }
                      className="w-full h-full object-cover"
                    />
                  ) : (
                    <ImageIcon className="w-4 h-4 text-[#636978]" />
                  )}
                  <span
                    className={`absolute bottom-1 right-1 px-1 py-[1px] rounded text-[11px] font-mono tabular-nums leading-tight ${
                      isSelected
                        ? 'bg-[#D4A853] text-[#111215] font-semibold'
                        : 'bg-[#0C0D10]/85 text-[#ECEEF2]/85'
                    }`}
                  >
                    {String(idx + 1).padStart(2, '0')}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      </div>
    );
  },
);
BookletGalleryViewport.displayName = 'BookletGalleryViewport';

function dbToMeterPct(db: number): number {
  if (!Number.isFinite(db) || db <= -60) return 0;
  if (db >= 0) return 100;
  return ((db + 60) / 60) * 100;
}

function formatDbfsReadout(db: number): string {
  if (!Number.isFinite(db) || db <= -95.5) return '-∞';
  return db.toFixed(1);
}

interface StereoTelemetryPanelProps {
  currentTrackId: string | null;
  currentTrackFilePath: string | null;
  isPlaying: boolean;
  isAudition: boolean;
  chromeFadeClass: string;
}

const StereoTelemetryPanel = React.memo<StereoTelemetryPanelProps>(
  ({ currentTrackId, currentTrackFilePath, isPlaying, isAudition, chromeFadeClass }) => {
    const [telemetry, setTelemetry] = useState<StereoTelemetrySnapshot | null>(null);
    const [docVisible, setDocVisible] = useState<boolean>(
      () => typeof document === 'undefined' || document.visibilityState === 'visible',
    );
    const inFlightRef = useRef(false);
    const pendingSampleRef = useRef<(() => void) | null>(null);
    const mountedRef = useRef(true);

    useEffect(() => {
      mountedRef.current = true;
      return () => {
        mountedRef.current = false;
        pendingSampleRef.current = null;
      };
    }, []);

    useEffect(() => {
      if (typeof document === 'undefined') return;
      const onVisibilityChange = () => {
        setDocVisible(document.visibilityState === 'visible');
      };
      document.addEventListener('visibilitychange', onVisibilityChange);
      return () => {
        document.removeEventListener('visibilitychange', onVisibilityChange);
      };
    }, []);

    useEffect(() => {
      if (!currentTrackId || isAudition || !isTauriRuntime()) {
        pendingSampleRef.current = null;
        setTelemetry(null);
        return;
      }
      if (!docVisible) {
        pendingSampleRef.current = null;
        return;
      }

      let cancelled = false;
      const isRemoteHttp = Boolean(
        currentTrackFilePath && /^https?:\/\//i.test(currentTrackFilePath.trim()),
      );

      const sampleOnce = (queueIfBusy = false) => {
        if (cancelled || !mountedRef.current) return;
        if (typeof document !== 'undefined' && document.visibilityState !== 'visible') {
          return;
        }
        if (inFlightRef.current) {
          if (queueIfBusy) {
            pendingSampleRef.current = () => sampleOnce(false);
          }
          return;
        }
        inFlightRef.current = true;
        pendingSampleRef.current = null;
        void tauriApi
          .audioSampleLevelPhase()
          .then((snap) => {
            if (!cancelled && mountedRef.current) {
              setTelemetry(snap);
            }
          })
          .catch(() => {
            if (!cancelled && mountedRef.current) {
              setTelemetry({
                available: false,
                trackId: currentTrackId,
                positionSecs: 0,
                channels: 2,
                isDsd: false,
                leftPeakDbfs: -96,
                rightPeakDbfs: -96,
                leftRmsDbfs: -96,
                rightRmsDbfs: -96,
                crestFactorDb: 0,
                phaseCorrelation: 0,
                clipping: false,
              });
            }
          })
          .finally(() => {
            inFlightRef.current = false;
            const queued = pendingSampleRef.current;
            pendingSampleRef.current = null;
            if (queued && mountedRef.current) {
              queued();
            }
          });
      };

      sampleOnce(true);

      if (!isPlaying || isRemoteHttp) {
        return () => {
          cancelled = true;
          pendingSampleRef.current = null;
        };
      }

      const intervalId = window.setInterval(() => sampleOnce(false), 160);
      return () => {
        cancelled = true;
        pendingSampleRef.current = null;
        window.clearInterval(intervalId);
      };
    }, [currentTrackId, currentTrackFilePath, isPlaying, isAudition, docVisible]);

    const unavailable =
      !currentTrackId || isAudition || (telemetry !== null && !telemetry.available);

    if (unavailable) {
      return (
        <div className={`w-full mt-3 ${chromeFadeClass}`}>
          <div className="w-full rounded-xl bg-[#121419] border border-white/[0.07] px-4 py-2.5 flex items-center justify-between gap-2">
            <span className="text-[11px] text-[#636978] shrink-0">电平与相位</span>
            <p className="text-[11px] text-[#636978] text-right leading-snug">
              仅本地曲库音轨支持旁路电平与相位表
            </p>
          </div>
        </div>
      );
    }

    const activeSnap = telemetry;
    const leftPeakDb = activeSnap ? activeSnap.leftPeakDbfs : -96;
    const rightPeakDb = activeSnap ? activeSnap.rightPeakDbfs : -96;
    const leftRmsDb = activeSnap ? activeSnap.leftRmsDbfs : -96;
    const rightRmsDb = activeSnap ? activeSnap.rightRmsDbfs : -96;
    const crestDb =
      activeSnap && Number.isFinite(activeSnap.crestFactorDb)
        ? Math.max(0, activeSnap.crestFactorDb)
        : 0;
    const clipping = Boolean(activeSnap?.clipping);

    const clampedPhase =
      activeSnap && Number.isFinite(activeSnap.phaseCorrelation)
        ? Math.max(-1, Math.min(1, activeSnap.phaseCorrelation))
        : 0;
    const phasePct = ((clampedPhase + 1) / 2) * 100;
    const phaseLabel = activeSnap
      ? `${clampedPhase >= 0 ? '+' : ''}${clampedPhase.toFixed(2)}`
      : '—';
    const phaseTextClass = !activeSnap
      ? 'text-[#636978]'
      : clampedPhase >= 0.2
        ? 'text-emerald-300'
        : clampedPhase >= -0.2
          ? 'text-[#D4A853]'
          : 'text-rose-400';
    const phaseMarkerClass = !activeSnap
      ? 'bg-[#636978]'
      : clampedPhase >= 0.2
        ? 'bg-emerald-400'
        : clampedPhase >= -0.2
          ? 'bg-[#D4A853]'
          : 'bg-rose-400';
    const phaseSpanClass = !activeSnap
      ? 'bg-white/10'
      : clampedPhase >= 0.2
        ? 'bg-emerald-400/25'
        : clampedPhase >= -0.2
          ? 'bg-[#D4A853]/25'
          : 'bg-rose-400/30';

    const channels = [
      { key: 'L', peakDb: leftPeakDb, rmsDb: leftRmsDb },
      { key: 'R', peakDb: rightPeakDb, rmsDb: rightRmsDb },
    ];

    return (
      <div className={`w-full mt-2.5 ${chromeFadeClass}`}>
        <div className="w-full rounded-xl bg-[#121419] border border-white/[0.07] px-3.5 py-2.5 space-y-2">
          {/* Header Row */}
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 min-w-0">
              <span className="text-[11px] text-[#636978] shrink-0">电平与相位</span>
              {activeSnap?.isDsd && (
                <span className="text-[11px] font-mono text-[#9BA1AE] shrink-0">
                  · 1-bit
                </span>
              )}
            </div>
            {clipping ? (
              <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-rose-500/15 border border-rose-500/35 text-[11px] font-mono font-semibold text-rose-300 leading-none shrink-0">
                <span className="w-1.5 h-1.5 rounded-full bg-rose-400" />
                CLIP
              </span>
            ) : (
              <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                -60 · -6 · 0 dBFS
              </span>
            )}
          </div>

          {/* L & R Horizontal Peak / RMS Bars */}
          <div className="space-y-1.5">
            {channels.map((ch) => {
              const peakPct = dbToMeterPct(ch.peakDb);
              const rmsPct = Math.min(peakPct, dbToMeterPct(ch.rmsDb));
              const isClipCh = clipping && ch.peakDb >= -0.2;
              const isHotCh = !isClipCh && ch.peakDb > -6;
              const peakTrackClass = isClipCh
                ? 'bg-rose-400/35'
                : isHotCh
                  ? 'bg-[#D4A853]/35'
                  : 'bg-emerald-400/30';
              const rmsFillClass = isClipCh
                ? 'bg-rose-400'
                : isHotCh
                  ? 'bg-[#D4A853]'
                  : 'bg-emerald-400';
              const peakTickClass = isClipCh
                ? 'bg-rose-300'
                : isHotCh
                  ? 'bg-[#D4A853]'
                  : 'bg-emerald-300';
              const valueClass = isClipCh
                ? 'text-rose-300'
                : isHotCh
                  ? 'text-[#D4A853]'
                  : activeSnap
                    ? 'text-[#ECEEF2]'
                    : 'text-[#636978]';

              return (
                <div key={ch.key} className="flex items-center gap-2">
                  <span className="w-3 font-mono text-[11px] font-medium text-[#9BA1AE] shrink-0">
                    {ch.key}
                  </span>
                  <div className="relative flex-1 h-2 rounded-full bg-[#0C0D10] overflow-hidden">
                    <div
                      className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-150 ${peakTrackClass}`}
                      style={{ width: `${peakPct.toFixed(1)}%` }}
                    />
                    <div
                      className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-150 ${rmsFillClass}`}
                      style={{ width: `${rmsPct.toFixed(1)}%` }}
                    />
                    {peakPct > 1.5 && (
                      <span
                        className={`absolute inset-y-0 w-[2px] -translate-x-full transition-[left] duration-150 ${peakTickClass}`}
                        style={{ left: `${peakPct.toFixed(1)}%` }}
                      />
                    )}
                    {/* -6 dBFS reference tick (90% of -60..0 scale) */}
                    <span
                      className="pointer-events-none absolute inset-y-0 w-px bg-white/[0.14]"
                      style={{ left: '90%' }}
                    />
                  </div>
                  <span
                    className={`w-[54px] text-right font-mono text-[11px] tabular-nums shrink-0 ${valueClass}`}
                  >
                    {activeSnap ? `${formatDbfsReadout(ch.peakDb)} dB` : '—'}
                  </span>
                </div>
              );
            })}
          </div>

          {/* Numeric Readout Strip: RMS dBFS & Crest Factor */}
          <div className="flex items-center justify-between gap-2 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
            <span className="truncate">
              <span className="text-[#636978]">RMS </span>
              {activeSnap
                ? `${formatDbfsReadout(leftRmsDb)} / ${formatDbfsReadout(rightRmsDb)} dBFS`
                : '—'}
            </span>
            <span className="shrink-0">
              <span className="font-sans text-[#636978]">余量 </span>
              <span className="text-[#ECEEF2]">
                {activeSnap ? `${crestDb.toFixed(1)} dB` : '—'}
              </span>
            </span>
          </div>

          {/* Stereo Phase Correlation Meter (-1.00 .. 0 .. +1.00) */}
          <div className="pt-2 border-t border-white/[0.06] space-y-1">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[11px] text-[#636978]">立体声相位</span>
              <span className={`font-mono text-[11px] font-semibold tabular-nums ${phaseTextClass}`}>
                {phaseLabel}
              </span>
            </div>

            <div className="relative h-2 w-full rounded-full bg-[#0C0D10] overflow-hidden">
              {activeSnap && (
                <div
                  className={`absolute inset-y-0 transition-all duration-150 ${phaseSpanClass}`}
                  style={
                    clampedPhase >= 0
                      ? { left: '50%', width: `${(clampedPhase * 50).toFixed(1)}%` }
                      : {
                          left: `${(50 + clampedPhase * 50).toFixed(1)}%`,
                          width: `${(-clampedPhase * 50).toFixed(1)}%`,
                        }
                  }
                />
              )}
              <span className="pointer-events-none absolute inset-y-0 left-1/2 -translate-x-1/2 w-px bg-white/25 z-10" />
              {activeSnap && (
                <span
                  className={`absolute inset-y-0 w-1.5 -translate-x-1/2 rounded-full transition-[left] duration-150 z-20 ${phaseMarkerClass}`}
                  style={{ left: `${Math.max(2, Math.min(98, phasePct)).toFixed(1)}%` }}
                />
              )}
            </div>

            <div className="flex items-center justify-between text-[11px] font-mono tabular-nums text-[#636978] leading-none">
              <span>-1.00</span>
              <span>0</span>
              <span>+1.00</span>
            </div>
          </div>
        </div>
      </div>
    );
  },
);
StereoTelemetryPanel.displayName = 'StereoTelemetryPanel';

// ============================================================================
// NowPlayingDrawer Main Workspace Content (Atomic Store Subscriptions Only!)
// ============================================================================

const NowPlayingDrawerContent: React.FC = () => {
  // Atomic playback field subscriptions ONLY (never whole s.playback)
  const currentTrack = useAppStore((s) => s.playback.currentTrack);
  const auditionTrack = useAppStore((s) => s.playback.auditionTrack);
  const isAudition = useAppStore((s) => s.playback.isAudition);
  const isPlaying = useAppStore((s) => s.playback.isPlaying);
  const playbackDurationSecs = useAppStore((s) => s.playback.durationSecs);
  const signalPath = useAppStore((s) => s.playback.signalPath);
  const wasapiExclusive = useAppStore((s) => Boolean(s.playback.wasapiExclusive));
  const bitPerfectMode = useAppStore((s) => Boolean(s.playback.bitPerfectMode));
  const standbyDeviceName = useAppStore((s) => s.playback.standbyDeviceName ?? null);
  const deviceFallbackReason = useAppStore((s) => s.playback.deviceFallbackReason ?? null);
  const channelGuardActive = useAppStore((s) => Boolean(s.playback.channelGuardActive));
  const sampleRate = useAppStore((s) => s.playback.sampleRate);
  const bitDepth = useAppStore((s) => s.playback.bitDepth);
  const codecInfo = useAppStore((s) => s.playback.codecInfo);
  const gracefulStopMode = useAppStore((s) => s.playback.gracefulStopMode);
  const gracefulStopTargetAt = useAppStore((s) => s.playback.gracefulStopTargetAt);
  const gracefulStopWaitTrackEnd = useAppStore((s) => s.playback.gracefulStopWaitTrackEnd);
  const dopActive = useAppStore((s) => Boolean(s.playback.dopActive));
  const ramPreloadActive = useAppStore((s) => Boolean(s.playback.ramPreloadActive));
  const abCompareActive = useAppStore((s) =>
    Boolean(s.abCompare.active || s.abCompare.slotA || s.abCompare.slotB),
  );
  const autoMatchOnlineLyrics = useAppStore((s) => s.settings.autoMatchOnlineLyrics ?? true);

  // Store actions & media asset selectors
  const setNowPlayingOpen = useAppStore((s) => s.setNowPlayingOpen);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const currentMediaAssets = useAppStore((s) => s.currentMediaAssets);
  const mediaAssetsLoading = useAppStore((s) => s.mediaAssetsLoading);
  const onlineLyricsLoading = useAppStore((s) => s.onlineLyricsLoading);
  const loadCurrentTrackMediaAssets = useAppStore((s) => s.loadCurrentTrackMediaAssets);
  const fetchOnlineLyricsForCurrentTrack = useAppStore(
    (s) => s.fetchOnlineLyricsForCurrentTrack,
  );
  const setCurrentTrackLyricOffset = useAppStore((s) => s.setCurrentTrackLyricOffset);
  const importLocalLrcForCurrentTrack = useAppStore((s) => s.importLocalLrcForCurrentTrack);
  const saveCachedLrcToMusicDir = useAppStore((s) => s.saveCachedLrcToMusicDir);
  const seekPlayer = useAppStore((s) => s.seekPlayer);
  const currentTrackBookmarks = useAppStore((s) => s.currentTrackBookmarks);
  const loadCurrentTrackBookmarks = useAppStore((s) => s.loadCurrentTrackBookmarks);
  const abPassageLoop = useAppStore((s) => s.abPassageLoop);
  const cycleAbPassageLoop = useAppStore((s) => s.cycleAbPassageLoop);
  const clearAbPassageLoop = useAppStore((s) => s.clearAbPassageLoop);
  const upsertTrackBookmark = useAppStore((s) => s.upsertTrackBookmark);
  const deleteTrackBookmark = useAppStore((s) => s.deleteTrackBookmark);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const opticalCoverPath = useAppStore((s) => s.opticalSnapshot?.coverPath ?? null);
  const opticalCoverUpdatedAt = useAppStore((s) => s.opticalSnapshot?.coverUpdatedAt ?? 0);
  const opticalBooklets = useAppStore(
    (s) => s.opticalSnapshot?.bookletImages ?? EMPTY_BOOKLET_PATHS,
  );
  const opticalAlbumTitle = useAppStore((s) => s.opticalSnapshot?.albumTitle ?? '');
  const locateCurrentTrackAlbum = useAppStore((s) => s.locateCurrentTrackAlbum);
  const inspectTrackPurity = useAppStore((s) => s.inspectTrackPurity);

  const [activeTab, setActiveTab] = useState<DrawerTab>('lyrics');
  const [coverErr, setCoverErr] = useState(false);
  const [pureFocusMode, setPureFocusMode] = useState(false);
  const [telemetryOpen, setTelemetryOpen] = useState(false);
  const [bookmarksOpen, setBookmarksOpen] = useState(false);
  const [bookmarkNote, setBookmarkNote] = useState('');
  const [bookmarkSaving, setBookmarkSaving] = useState(false);
  const [focusIdle, setFocusIdle] = useState(false);
  const [stopTimerTick, setStopTimerTick] = useState(0);
  const [assetsSettledTrackId, setAssetsSettledTrackId] = useState<string | null>(null);
  const focusIdleTimerRef = useRef<number | null>(null);

  const activeTrackId = isAudition ? null : (currentTrack?.id ?? null);
  const activeTrackFilePath = isAudition ? null : (currentTrack?.filePath ?? null);
  const isDapPending = Boolean(
    activeTrackFilePath &&
      activeTrackFilePath.toLowerCase().startsWith('dap-pending://'),
  );

  // Load lyrics + booklet assets on open, track change, and whenever a cached DAP track
  // transitions from dap-pending://... to a real local dap_cache\... path
  useEffect(() => {
    let cancelled = false;
    setAssetsSettledTrackId(null);
    if (!activeTrackId || isDapPending) {
      void loadCurrentTrackMediaAssets(null).finally(() => {
        if (!cancelled) setAssetsSettledTrackId(null);
      });
      return () => {
        cancelled = true;
      };
    }
    void loadCurrentTrackMediaAssets(activeTrackId).finally(() => {
      if (!cancelled) setAssetsSettledTrackId(activeTrackId);
    });
    return () => {
      cancelled = true;
    };
  }, [
    activeTrackId,
    activeTrackFilePath,
    isDapPending,
    loadCurrentTrackMediaAssets,
  ]);

  // Dark-room Pure Focus idle auto-fade timer (2.8s of mouse stillness)
  const clearFocusIdleTimer = useCallback(() => {
    if (focusIdleTimerRef.current !== null) {
      window.clearTimeout(focusIdleTimerRef.current);
      focusIdleTimerRef.current = null;
    }
  }, []);

  const resetFocusIdleTimer = useCallback(() => {
    clearFocusIdleTimer();
    setFocusIdle(false);
    focusIdleTimerRef.current = window.setTimeout(() => {
      setFocusIdle(true);
      focusIdleTimerRef.current = null;
    }, 2800);
  }, [clearFocusIdleTimer]);

  useEffect(() => {
    if (!pureFocusMode) {
      clearFocusIdleTimer();
      setFocusIdle(false);
      return;
    }
    resetFocusIdleTimer();
    return () => {
      clearFocusIdleTimer();
    };
  }, [pureFocusMode, resetFocusIdleTimer, clearFocusIdleTimer]);

  const handleStageMouseMove = useCallback(() => {
    if (!pureFocusMode) return;
    resetFocusIdleTimer();
  }, [pureFocusMode, resetFocusIdleTimer]);

  // Esc closes the drawer (yielding to higher-z modals); F toggles Pure Focus mode
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      const hasBlockingModal = hasBlockingHigherOverlay();

      if (e.key === 'Escape') {
        if (hasBlockingModal) return;
        e.preventDefault();
        setNowPlayingOpen(false);
        return;
      }

      if (
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !hasBlockingModal &&
        !isTypingTarget(e.target) &&
        (e.key === 'f' || e.key === 'F')
      ) {
        e.preventDefault();
        setPureFocusMode((prev) => !prev);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [setNowPlayingOpen]);

  // Refresh countdown label gently every second when a sleep timer is armed
  useEffect(() => {
    if (!gracefulStopTargetAt) return;
    const id = window.setInterval(() => {
      setStopTimerTick((n) => (n + 1) % 1_000_000);
    }, 1000);
    return () => window.clearInterval(id);
  }, [gracefulStopTargetAt]);

  // Unified cover & album metadata lookup across local + portable player libraries
  const albumMetaLookup = useMemo(() => {
    const map = new Map<
      string,
      { title: string; coverPath: string | null; coverUpdatedAt?: number }
    >();
    for (const album of localAlbums) {
      map.set(album.id, {
        title: album.title,
        coverPath: album.coverPath,
        coverUpdatedAt: album.coverUpdatedAt,
      });
    }
    for (const dapAlbum of dapAlbums) {
      const entry = {
        title: dapAlbum.title,
        coverPath: dapAlbum.coverPath ?? null,
        coverUpdatedAt: dapAlbum.coverUpdatedAt,
      };
      map.set(dapAlbum.id, entry);
      if (!dapAlbum.id.startsWith('dap::')) {
        map.set(`dap::${dapAlbum.id}`, entry);
      }
    }
    return map;
  }, [localAlbums, dapAlbums]);

  const matchedAlbumMeta = useMemo(() => {
    if (isAudition || !currentTrack) return null;
    return albumMetaLookup.get(currentTrack.albumId) ?? null;
  }, [isAudition, currentTrack, albumMetaLookup]);

  const isOpticalTrack = Boolean(
    !isAudition && currentTrack?.id.startsWith('optical::'),
  );

  const coverSrc = useMemo(() => {
    if (isAudition) {
      return resolveCoverSrc(auditionTrack?.coverUrl);
    }
    if (!currentTrack) return null;
    if (isOpticalTrack) {
      const rawOpticalCover =
        currentTrack.coverPath || opticalCoverPath || matchedAlbumMeta?.coverPath || null;
      const cacheBust = opticalCoverUpdatedAt || matchedAlbumMeta?.coverUpdatedAt;
      return resolveCoverSrc(rawOpticalCover, cacheBust);
    }
    const rawCover = currentTrack.coverPath || matchedAlbumMeta?.coverPath || null;
    return resolveCoverSrc(rawCover, matchedAlbumMeta?.coverUpdatedAt);
  }, [
    isAudition,
    auditionTrack,
    currentTrack,
    isOpticalTrack,
    opticalCoverPath,
    opticalCoverUpdatedAt,
    matchedAlbumMeta,
  ]);

  useEffect(() => {
    setCoverErr(false);
  }, [coverSrc]);

  // Guard against briefly displaying stale assets from a previous track
  const effectiveAssets: TrackMediaAssets | null = useMemo(() => {
    if (!activeTrackId || !currentMediaAssets) return null;
    const assetKey = currentMediaAssets.trackId;
    if (
      assetKey &&
      assetKey !== activeTrackId &&
      assetKey !== currentTrack?.filePath
    ) {
      return null;
    }
    return currentMediaAssets;
  }, [activeTrackId, currentTrack?.filePath, currentMediaAssets]);

  const syncedLyrics: LyricLine[] = effectiveAssets?.syncedLyrics ?? [];
  const plainLyrics: string | null = effectiveAssets?.plainLyrics ?? null;
  const lyricSource: string | null = effectiveAssets?.lyricSource ?? null;
  const lyricOffsetMs: number = effectiveAssets?.lyricOffsetMs ?? 0;
  const mediaBookletImages: BookletImageItem[] =
    effectiveAssets?.bookletImages ?? EMPTY_BOOKLET_IMAGES;
  const bookletPdfs: BookletPdfItem[] =
    effectiveAssets?.bookletPdfs ?? EMPTY_BOOKLET_PDFS;
  const bookletImages: BookletImageItem[] = useMemo(() => {
    if (mediaBookletImages.length > 0) {
      return mediaBookletImages;
    }
    if (isOpticalTrack && opticalBooklets.length > 0) {
      return opticalBooklets.map((path, idx) => {
        const fileName =
          path.split(/[\\/]/).filter(Boolean).pop() || `booklet-${idx + 1}.jpg`;
        return {
          path,
          fileName,
          sizeBytes: 0,
        };
      });
    }
    return mediaBookletImages;
  }, [mediaBookletImages, isOpticalTrack, opticalBooklets]);
  const totalBookletCount = bookletImages.length + bookletPdfs.length;

  // Asynchronously auto-match online synced lyrics once per track when local lyrics are missing
  useEffect(() => {
    if (!activeTrackId || isAudition || isDapPending) return;
    if (!autoMatchOnlineLyrics) return;
    if (assetsSettledTrackId !== activeTrackId) return;
    if (mediaAssetsLoading || onlineLyricsLoading) return;
    if (syncedLyrics.length > 0 || Boolean(plainLyrics && plainLyrics.trim().length > 0)) return;
    if (autoMatchedLyricsTrackIds.has(activeTrackId)) return;
    autoMatchedLyricsTrackIds.add(activeTrackId);
    void fetchOnlineLyricsForCurrentTrack(false);
  }, [
    activeTrackId,
    isAudition,
    isDapPending,
    autoMatchOnlineLyrics,
    assetsSettledTrackId,
    mediaAssetsLoading,
    onlineLyricsLoading,
    syncedLyrics.length,
    plainLyrics,
    fetchOnlineLyricsForCurrentTrack,
  ]);

  const hasTrack = Boolean(currentTrack || auditionTrack);
  const isCloudStream = Boolean(isAudition && auditionTrack?.isCloudStream);
  const isDapTrack = Boolean(!isAudition && currentTrack?.id.startsWith('dap::'));
  const isLocalBookmarkTrack = Boolean(
    activeTrackId && !isAudition && !isDapTrack && !isOpticalTrack,
  );
  const trackBookmarks = useMemo(() => {
    if (!isLocalBookmarkTrack || !activeTrackId) return [];
    return currentTrackBookmarks.filter((bm) => bm.trackId === activeTrackId);
  }, [isLocalBookmarkTrack, activeTrackId, currentTrackBookmarks]);

  const activeAbLoopMode =
    !isAudition && activeTrackId && abPassageLoop.trackId === activeTrackId
      ? abPassageLoop.mode
      : 'off';

  useEffect(() => {
    if (!isLocalBookmarkTrack || !activeTrackId) {
      setBookmarksOpen(false);
      setBookmarkNote('');
      return;
    }
    void loadCurrentTrackBookmarks(activeTrackId);
  }, [isLocalBookmarkTrack, activeTrackId, loadCurrentTrackBookmarks]);

  const handleSubmitBookmark = useCallback(
    async (e?: React.FormEvent) => {
      if (e) e.preventDefault();
      if (!isLocalBookmarkTrack || bookmarkSaving) return;
      const state = useAppStore.getState();
      const prog = state.playbackProgress;
      const hasLive =
        prog.positionSecs > 0 || prog.durationSecs > 0 || prog.isPlaying;
      const livePos = hasLive ? prog.positionSecs : state.playback.positionSecs || 0;
      setBookmarkSaving(true);
      try {
        const saved = await upsertTrackBookmark(livePos, bookmarkNote);
        if (saved) {
          setBookmarkNote('');
        }
      } finally {
        setBookmarkSaving(false);
      }
    },
    [isLocalBookmarkTrack, bookmarkSaving, upsertTrackBookmark, bookmarkNote],
  );

  const opticalTransportLabel = useMemo(() => {
    if (!isOpticalTrack || !currentTrack) return null;
    const fmt = (currentTrack.format || '').trim();
    if (!fmt || /^cd-?da$/i.test(fmt) || /red\s*book/i.test(fmt)) {
      return '物理光盘直出 · Red Book CD-DA';
    }
    return `物理光盘 · ${fmt}`;
  }, [isOpticalTrack, currentTrack]);

  const activeTitle = isAudition
    ? auditionTrack?.title || (isCloudStream ? '云端播放' : '在线试听')
    : currentTrack?.title || '未播放';

  const activeArtist = isAudition
    ? auditionTrack?.artist || (isCloudStream ? '百度网盘' : '在线试听')
    : currentTrack?.artist || '选择曲目开始播放';

  const albumTitle =
    matchedAlbumMeta?.title ||
    (isOpticalTrack && opticalAlbumTitle.trim() ? opticalAlbumTitle.trim() : null);

  // True source specification summary (FLAC · 24bit / 96kHz, DSD64 · 2.8MHz, etc.)
  const specSummary = useMemo(() => {
    if (
      signalPath &&
      (signalPath.sourceSampleRate > 0 ||
        signalPath.sourceBitDepth > 0 ||
        (signalPath.sourceCodec && signalPath.sourceCodec.trim().length > 0))
    ) {
      return formatAudioSpec(
        signalPath.sourceSampleRate,
        signalPath.sourceBitDepth,
        signalPath.sourceCodec,
        signalPath.sourceBitrateKbps,
      );
    }
    if (!isAudition && currentTrack) {
      if (currentTrack.sampleRate > 0 || currentTrack.bitDepth > 0 || currentTrack.format) {
        return formatAudioSpec(
          currentTrack.sampleRate,
          currentTrack.bitDepth,
          currentTrack.format,
          currentTrack.bitrateKbps,
        );
      }
    }
    if (sampleRate > 0 || bitDepth > 0) {
      return formatAudioSpec(sampleRate, bitDepth, currentTrack?.format || codecInfo);
    }
    if (codecInfo && codecInfo.trim()) {
      return codecInfo.trim();
    }
    return null;
  }, [signalPath, isAudition, currentTrack, sampleRate, bitDepth, codecInfo]);

  const safeFallbackReason = useMemo(
    () => sanitizeFallbackReason(deviceFallbackReason),
    [deviceFallbackReason],
  );

  const effectiveTrackDuration = useMemo(
    () => resolveEffectiveTrackDuration(currentTrack, playbackDurationSecs, isAudition),
    [currentTrack, playbackDurationSecs, isAudition],
  );
  const strictCueBounds = useMemo(
    () => !isAudition && isVirtualCueTrack(currentTrack),
    [isAudition, currentTrack],
  );

  const hasStandbyDevice = Boolean(
    !safeFallbackReason && standbyDeviceName && standbyDeviceName.trim(),
  );

  const purityBadge = useMemo(
    () =>
      resolveSignalPurityBadge(signalPath, hasTrack, {
        wasapiExclusive,
        bitPerfectMode,
        dopActive,
        hasFallbackReason: Boolean(safeFallbackReason),
        hasStandbyDevice,
        channelGuardActive,
      }),
    [
      signalPath,
      hasTrack,
      wasapiExclusive,
      bitPerfectMode,
      dopActive,
      safeFallbackReason,
      hasStandbyDevice,
      channelGuardActive,
    ],
  );

  const signalSummaryLabel = purityBadge.label;

  const gracefulStopLabel = useMemo(() => {
    void stopTimerTick;
    return formatGracefulStopLabel(
      gracefulStopMode,
      gracefulStopTargetAt,
      gracefulStopWaitTrackEnd,
    );
  }, [gracefulStopMode, gracefulStopTargetAt, gracefulStopWaitTrackEnd, stopTimerTick]);

  const canLocateAlbum = Boolean(!isAudition && currentTrack);
  const canInspectPurity = Boolean(
    !isAudition &&
      currentTrack?.filePath &&
      currentTrack.filePath.trim().length > 0 &&
      !currentTrack.filePath.toLowerCase().startsWith('dap-pending://') &&
      !/^[a-z]{2,}[a-z0-9+.-]*:\/\//i.test(currentTrack.filePath.trim()),
  );
  const canSaveCachedLrc = Boolean(
    lyricSource === 'onlineCache' &&
      !isOpticalTrack &&
      !isDapTrack &&
      canInspectPurity,
  );

  const handleOpenOpticalWorkspace = useCallback(() => {
    setNowPlayingOpen(false);
    setWorkspace('optical');
  }, [setNowPlayingOpen, setWorkspace]);

  const handleLocateAlbum = useCallback(() => {
    if (!canLocateAlbum) return;
    if (isOpticalTrack) {
      setNowPlayingOpen(false);
      setWorkspace('optical');
      return;
    }
    void locateCurrentTrackAlbum();
    setNowPlayingOpen(false);
  }, [canLocateAlbum, isOpticalTrack, locateCurrentTrackAlbum, setNowPlayingOpen, setWorkspace]);

  const handleInspectPurity = useCallback(() => {
    if (!canInspectPurity || !currentTrack) return;
    void inspectTrackPurity(currentTrack.filePath, currentTrack.title);
  }, [canInspectPurity, currentTrack, inspectTrackPurity]);

  const dimChrome = pureFocusMode && focusIdle;
  const chromeFadeClass = dimChrome
    ? 'opacity-0 hover:opacity-100 focus-within:opacity-100 transition-opacity duration-500'
    : 'opacity-100 transition-opacity duration-300';

  const outputDeviceFriendly = useMemo(
    () => formatFriendlyDeviceName(signalPath?.outputDeviceName),
    [signalPath?.outputDeviceName],
  );

  const handleOpenBooklet = useCallback(() => {
    setActiveTab('booklet');
  }, []);

  const handleMatchOnlineLyrics = useCallback(() => {
    void fetchOnlineLyricsForCurrentTrack(true);
  }, [fetchOnlineLyricsForCurrentTrack]);

  const handleImportLocalLrc = useCallback(() => {
    void importLocalLrcForCurrentTrack();
  }, [importLocalLrcForCurrentTrack]);

  return (
    <section
      role="dialog"
      aria-label="正在播放"
      onMouseMove={handleStageMouseMove}
      className={`fixed inset-x-0 top-0 ${
        abCompareActive ? 'bottom-[138px]' : 'bottom-[82px]'
      } z-[35] flex flex-col overflow-hidden select-none transition-colors duration-500 ${
        pureFocusMode ? 'bg-[#090A0D]' : 'bg-[#0C0D10]/[0.98]'
      }`}
    >
      {/* Top Bar: Minimalist Breadcrumb + Pure Focus & Collapse Controls Only */}
      <header
        className={`h-14 px-6 border-b flex items-center justify-between gap-4 shrink-0 ${
          pureFocusMode
            ? 'bg-[#090A0D]/90 border-white/[0.05]'
            : 'bg-[#121419]/80 border-white/[0.07]'
        } ${chromeFadeClass}`}
      >
        <div className="flex items-center gap-2.5 min-w-0 flex-1">
          <span className="inline-flex items-center gap-2 text-[13px] font-medium text-[#ECEEF2] shrink-0">
            <span
              className={`w-1.5 h-1.5 rounded-full ${
                isPlaying ? 'bg-[#D4A853]' : 'bg-[#636978]'
              }`}
            />
            <span>正在播放</span>
          </span>

          {albumTitle && (
            <>
              <span className="text-[#4B5160] text-[12px] shrink-0">/</span>
              {canLocateAlbum ? (
                <button
                  type="button"
                  onClick={handleLocateAlbum}
                  title={`${albumTitle} · 跳转至所属专辑详情`}
                  className="text-[13px] text-[#9BA1AE] hover:text-[#D4A853] hover:underline underline-offset-4 truncate max-w-[340px] transition-colors"
                >
                  {albumTitle}
                </button>
              ) : (
                <span
                  title={albumTitle}
                  className="text-[13px] text-[#9BA1AE] truncate max-w-[340px]"
                >
                  {albumTitle}
                </span>
              )}
            </>
          )}

          {isAudition && (
            <>
              <span className="text-[#4B5160] text-[12px] shrink-0">·</span>
              <span className="inline-flex items-center gap-1 text-[12px] text-[#9BA1AE] shrink-0">
                {isCloudStream ? (
                  <>
                    <Cloud className="w-3 h-3" />
                    <span>云端播放</span>
                  </>
                ) : (
                  <>
                    <Radio className="w-3 h-3" />
                    <span>在线试听</span>
                  </>
                )}
              </span>
            </>
          )}

          {isDapTrack && (
            <>
              <span className="text-[#4B5160] text-[12px] shrink-0">·</span>
              <span className="text-[12px] text-[#9BA1AE] shrink-0">播放器</span>
            </>
          )}
        </div>

        <div className="flex items-center gap-2 shrink-0">
          {!isAudition && activeTrackId && (
            activeAbLoopMode === 'off' ? (
              <button
                type="button"
                onClick={cycleAbPassageLoop}
                title="乐段 A-B 循环（点击设定 A 点）"
                className="px-2.5 py-1.5 rounded-lg border bg-[#161920] hover:bg-white/[0.08] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors shrink-0 whitespace-nowrap"
              >
                <Repeat className="w-3.5 h-3.5 shrink-0" />
                <span className="font-mono tabular-nums">A-B</span>
              </button>
            ) : (
              <div className="inline-flex items-center rounded-lg border border-[#D4A853]/35 bg-[#D4A853]/12 overflow-hidden shrink-0 whitespace-nowrap">
                <button
                  type="button"
                  onClick={cycleAbPassageLoop}
                  title={
                    activeAbLoopMode === 'looping'
                      ? '点击关闭 A-B 乐段循环'
                      : '再次点击设定 B 点开始循环'
                  }
                  className="px-2.5 py-1.5 text-[12px] font-medium text-[#D4A853] hover:bg-[#D4A853]/15 inline-flex items-center gap-1.5 transition-colors"
                >
                  <Repeat className="w-3.5 h-3.5 shrink-0" />
                  <span>{activeAbLoopMode === 'looping' ? 'A-B 循环' : '已设 A 点'}</span>
                  {abPassageLoop.pointASecs !== null && (
                    <span className="font-mono text-[11px] tabular-nums text-[#ECEEF2]/90">
                      {activeAbLoopMode === 'looping' && abPassageLoop.pointBSecs !== null
                        ? `${formatPreciseDuration(abPassageLoop.pointASecs)}–${formatPreciseDuration(abPassageLoop.pointBSecs)}`
                        : formatPreciseDuration(abPassageLoop.pointASecs)}
                    </span>
                  )}
                </button>
                <button
                  type="button"
                  onClick={clearAbPassageLoop}
                  aria-label="清除 A-B 循环"
                  title="清除 A-B 循环"
                  className="px-1.5 py-1.5 border-l border-[#D4A853]/25 text-[#D4A853]/80 hover:text-[#ECEEF2] hover:bg-[#D4A853]/20 transition-colors"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              </div>
            )
          )}

          {isLocalBookmarkTrack && (
            <button
              type="button"
              onClick={() => setBookmarksOpen((prev) => !prev)}
              aria-expanded={bookmarksOpen}
              title={bookmarksOpen ? '收起乐段书签栏' : '展开乐段书签栏'}
              className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors shrink-0 whitespace-nowrap ${
                bookmarksOpen || trackBookmarks.length > 0
                  ? bookmarksOpen
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                    : 'bg-[#161920] hover:bg-white/[0.08] border-[#D4A853]/25 text-[#ECEEF2] hover:text-[#D4A853]'
                  : 'bg-[#161920] hover:bg-white/[0.08] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
              }`}
            >
              <Bookmark className="w-3.5 h-3.5 shrink-0" />
              <span className="tabular-nums">
                {trackBookmarks.length > 0 ? `书签 ${trackBookmarks.length}` : '书签'}
              </span>
            </button>
          )}

          <button
            type="button"
            onClick={() => setTelemetryOpen((prev) => !prev)}
            aria-pressed={telemetryOpen}
            title={telemetryOpen ? '收起实时电平与相位表' : '展开实时电平与立体声相位表'}
            className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
              telemetryOpen
                ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                : 'bg-[#161920] hover:bg-white/[0.08] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
            }`}
          >
            <Activity className="w-3.5 h-3.5" />
            <span>电平与相位</span>
          </button>

          <button
            type="button"
            onClick={() => setPureFocusMode((prev) => !prev)}
            aria-pressed={pureFocusMode}
            title={pureFocusMode ? '退出暗室纯净专注态 (F)' : '进入暗室纯净专注态 (F)'}
            className={`px-2.5 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
              pureFocusMode
                ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/35'
                : 'bg-[#161920] hover:bg-white/[0.08] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
            }`}
          >
            <Focus className="w-3.5 h-3.5" />
            <span>{pureFocusMode ? '专注中' : '纯净专注'}</span>
          </button>

          <button
            type="button"
            onClick={() => setNowPlayingOpen(false)}
            aria-label="收起正在播放"
            title="收起正在播放 (Esc)"
            className="px-2.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors"
          >
            <ChevronDown className="w-3.5 h-3.5" />
            <span>收起</span>
          </button>
        </div>
      </header>

      {/* Two-Column Audiophile Stage */}
      <div className="flex-1 min-h-0 flex flex-col lg:flex-row overflow-hidden">
        {/* Left Column: Enlarged Square Album Artwork, Metadata & Single Spec/Signal Strip */}
        <aside
          className={`w-full lg:w-[460px] xl:w-[500px] shrink-0 border-b lg:border-b-0 lg:border-r px-6 lg:px-9 flex flex-col items-center overflow-y-auto transition-colors duration-500 ${
            telemetryOpen
              ? 'py-3 lg:py-3.5 xl:py-5'
              : 'py-5 lg:py-5 xl:py-8'
          } ${
            pureFocusMode
              ? dimChrome
                ? 'bg-[#090A0D] border-white/[0.04]'
                : 'bg-[#090A0D] border-white/[0.06]'
              : 'bg-[#0C0D10] border-white/[0.07]'
          }`}
        >
          <div className="w-full max-w-[410px] xl:max-w-[430px] my-auto flex flex-col items-center">
            {/* Large Crisp Square Album Artwork (Compacts cleanly when Stereo Telemetry is expanded) */}
            <div
              className={`w-full mx-auto aspect-square rounded-xl border bg-[#111318] overflow-hidden shadow-panel flex items-center justify-center transition-all duration-300 ${
                telemetryOpen
                  ? 'max-w-[min(176px,22vh)] xl:max-w-[min(236px,26vh)]'
                  : 'max-w-[min(410px,38vh)] xl:max-w-[min(430px,44vh)]'
              } ${
                pureFocusMode ? 'border-white/[0.07]' : 'border-white/[0.09]'
              }`}
            >
              {coverSrc && !coverErr ? (
                <img
                  src={coverSrc}
                  alt={activeTitle}
                  decoding="async"
                  onError={() => setCoverErr(true)}
                  className="w-full h-full object-cover"
                />
              ) : (
                <VinylCoverPlaceholder iconSize="lg" spinning={isPlaying} />
              )}
            </div>

            {/* Track Title & Clickable Artist / Album Metadata */}
            <div
              className={`w-full text-left ${
                telemetryOpen ? 'mt-2.5 xl:mt-3.5' : 'mt-4 xl:mt-6'
              }`}
            >
              <h1
                title={activeTitle}
                className={`${
                  telemetryOpen ? 'text-[18px]' : 'text-[20px]'
                } font-semibold tracking-tight text-[#ECEEF2] leading-snug line-clamp-2`}
              >
                {activeTitle}
              </h1>
              {canLocateAlbum ? (
                <button
                  type="button"
                  onClick={handleLocateAlbum}
                  title={`${activeArtist}${albumTitle ? ` · ${albumTitle}` : ''} · 跳转至所属专辑详情`}
                  className={`group ${
                    telemetryOpen ? 'mt-1' : 'mt-1.5'
                  } max-w-full text-left block focus:outline-none`}
                >
                  <span
                    title={activeArtist}
                    className="block text-[13px] text-[#9BA1AE] group-hover:text-[#ECEEF2] group-hover:underline underline-offset-4 decoration-[#D4A853]/60 truncate transition-colors"
                  >
                    {activeArtist}
                  </span>
                  {albumTitle && (
                    <span
                      title={albumTitle}
                      className="block text-[12px] text-[#636978] group-hover:text-[#D4A853] truncate mt-0.5 transition-colors"
                    >
                      {albumTitle}
                    </span>
                  )}
                </button>
              ) : (
                <>
                  <p
                    title={activeArtist}
                    className={`text-[13px] text-[#9BA1AE] ${
                      telemetryOpen ? 'mt-1' : 'mt-1.5'
                    } truncate`}
                  >
                    {activeArtist}
                  </p>
                  {albumTitle && (
                    <p
                      title={albumTitle}
                      className={`text-[12px] text-[#636978] ${
                        telemetryOpen ? 'mt-0.5' : 'mt-1'
                      } truncate`}
                    >
                      {albumTitle}
                    </p>
                  )}
                </>
              )}

              {/* Physical Optical Disc Transport Source & Shortcut */}
              {isOpticalTrack && opticalTransportLabel && (
                <div className="mt-3 flex items-center justify-between gap-2 flex-wrap">
                  <span className="inline-flex items-center gap-1.5 text-[11px] font-mono text-emerald-300">
                    <span className="w-1.5 h-1.5 rounded-full bg-emerald-400 shrink-0" />
                    <span>{opticalTransportLabel}</span>
                  </span>
                  <button
                    type="button"
                    onClick={handleOpenOpticalWorkspace}
                    title="打开光驱工作台"
                    className={`px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-[#1C2029] border border-white/[0.08] hover:border-[#D4A853]/35 text-[#ECEEF2] hover:text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 shrink-0 transition-colors ${chromeFadeClass}`}
                  >
                    <Disc3 className="w-3.5 h-3.5 shrink-0" />
                    <span>打开光驱</span>
                  </button>
                </div>
              )}
            </div>

            {/* Single Calm Spec & Signal Strip */}
            <div
              className={`w-full ${
                telemetryOpen ? 'mt-2.5 xl:mt-3' : 'mt-3.5 xl:mt-5'
              } ${chromeFadeClass}`}
            >
              <div
                className={`w-full rounded-xl bg-[#121419] border border-white/[0.07] ${
                  telemetryOpen ? 'px-3.5 py-2.5' : 'px-4 py-3'
                } divide-y divide-white/[0.06]`}
              >
                <div className="pb-2 flex items-center justify-between gap-2 min-w-0">
                  <span className="text-[11px] text-[#636978] shrink-0">音源规格</span>
                  <div className="flex items-center gap-1.5 font-mono text-[11px] tabular-nums text-[#9BA1AE] min-w-0 truncate">
                    <span title={specSummary || '等待解析'} className="truncate">
                      {specSummary || '等待解析'}
                    </span>
                    {ramPreloadActive && (
                      <>
                        <span className="text-[#4B5160] shrink-0">·</span>
                        <span title="已预载至内存" className="shrink-0">
                          RAM
                        </span>
                      </>
                    )}
                    {gracefulStopLabel && (
                      <>
                        <span className="text-[#4B5160] shrink-0">·</span>
                        <span title="定时停止" className="text-[#D4A853] shrink-0">
                          {gracefulStopLabel}
                        </span>
                      </>
                    )}
                  </div>
                </div>

                <div className={`${safeFallbackReason ? 'py-2' : 'pt-2'} flex items-center justify-between gap-2 min-w-0`}>
                  <span className="text-[11px] text-[#636978] shrink-0">信号链路</span>
                  <div className="flex items-center gap-2 min-w-0">
                    <span
                      title={safeFallbackReason || signalSummaryLabel}
                      className={`text-[12px] truncate inline-flex items-center gap-1.5 min-w-0 ${
                        safeFallbackReason ? 'text-amber-300' : purityBadge.textClass
                      }`}
                    >
                      <span
                        className={`w-1.5 h-1.5 rounded-full shrink-0 ${purityBadge.dotClass}`}
                      />
                      <span className="truncate">{signalSummaryLabel}</span>
                    </span>
                    {canInspectPurity && (
                      <button
                        type="button"
                        onClick={handleInspectPurity}
                        title="查看音源频谱与位深"
                        className="px-2 py-0.5 rounded-md bg-[#161920] hover:bg-[#1C2029] border border-white/[0.08] hover:border-[#D4A853]/35 text-[11px] font-medium text-[#ECEEF2] hover:text-[#D4A853] shrink-0 transition-colors"
                      >
                        音源检测
                      </button>
                    )}
                  </div>
                </div>

                {safeFallbackReason && (
                  <div className="pt-2 space-y-1">
                    {outputDeviceFriendly && (
                      <div className="flex items-center justify-between gap-2 text-[11px] min-w-0">
                        <span className="text-[#636978] shrink-0">输出设备</span>
                        <span
                          title={outputDeviceFriendly}
                          className="font-mono text-[#9BA1AE] truncate min-w-0"
                        >
                          {outputDeviceFriendly}
                        </span>
                      </div>
                    )}
                    <p
                      title={safeFallbackReason}
                      className="text-[11px] text-amber-200/90 leading-snug break-words"
                    >
                      {safeFallbackReason}
                    </p>
                  </div>
                )}
              </div>
            </div>

            {/* Out-of-Band Stereo Peak/RMS & Phase Correlation Meter (Mounted ONLY when expanded) */}
            {telemetryOpen && (
              <StereoTelemetryPanel
                currentTrackId={activeTrackId}
                currentTrackFilePath={activeTrackFilePath}
                isPlaying={isPlaying}
                isAudition={isAudition}
                chromeFadeClass={chromeFadeClass}
              />
            )}
          </div>
        </aside>

        {/* Right Column: Crisp 2-Tab Stage (Synced Lyrics & High-Res Digital Booklet / PDF) */}
        <div
          className={`flex-1 min-w-0 min-h-0 flex flex-col transition-colors duration-500 ${
            pureFocusMode ? 'bg-[#090A0D]' : 'bg-[#0C0D10]'
          }`}
        >
          {/* Tab Bar + Minimalist Lyrics Toolbar */}
          <div
            className={`px-6 py-3 border-b flex items-center justify-between gap-3 flex-wrap shrink-0 ${
              pureFocusMode
                ? 'bg-[#090A0D]/90 border-white/[0.05]'
                : 'bg-[#121419]/50 border-white/[0.07]'
            } ${chromeFadeClass}`}
          >
            <div className="inline-flex items-center gap-1.5 p-1 rounded-xl bg-[#0C0D10] border border-white/[0.07]">
              <button
                type="button"
                onClick={() => setActiveTab('lyrics')}
                className={`px-3.5 py-1.5 rounded-lg text-[13px] font-medium inline-flex items-center gap-2 border transition-colors ${
                  activeTab === 'lyrics'
                    ? 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/30'
                    : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
                }`}
              >
                <AlignLeft className="w-3.5 h-3.5" />
                <span>同步歌词</span>
              </button>

              <button
                type="button"
                onClick={() => setActiveTab('booklet')}
                className={`px-3.5 py-1.5 rounded-lg text-[13px] font-medium inline-flex items-center gap-2 border transition-colors ${
                  activeTab === 'booklet'
                    ? 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/30'
                    : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
                }`}
              >
                <BookOpen className="w-3.5 h-3.5" />
                <span className="tabular-nums">内页画册 ({totalBookletCount})</span>
              </button>
            </div>

            {activeTab === 'lyrics' && !isAudition && activeTrackId && (
              <div className="flex items-center gap-1.5 flex-wrap">
                <div className="inline-flex items-center rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-hidden">
                  <button
                    type="button"
                    onClick={() => void setCurrentTrackLyricOffset(lyricOffsetMs - 500)}
                    title="歌词提前 0.5 秒"
                    className="px-2 py-1 text-[11px] font-mono tabular-nums text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                  >
                    -0.5s
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      if (lyricOffsetMs !== 0) {
                        void setCurrentTrackLyricOffset(0);
                      }
                    }}
                    disabled={lyricOffsetMs === 0}
                    title={
                      lyricOffsetMs !== 0 ? '点击重置歌词偏移为 0.0s' : '歌词时间偏移 0.0s'
                    }
                    className={`px-2 py-1 text-[11px] font-mono tabular-nums border-x border-white/[0.07] transition-colors ${
                      lyricOffsetMs !== 0
                        ? 'text-[#D4A853] hover:bg-[#D4A853]/12 cursor-pointer'
                        : 'text-[#636978] cursor-default'
                    }`}
                  >
                    {formatLyricOffsetLabel(lyricOffsetMs)}
                  </button>
                  <button
                    type="button"
                    onClick={() => void setCurrentTrackLyricOffset(lyricOffsetMs + 500)}
                    title="歌词延后 0.5 秒"
                    className="px-2 py-1 text-[11px] font-mono tabular-nums text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
                  >
                    +0.5s
                  </button>
                </div>

                <button
                  type="button"
                  onClick={handleImportLocalLrc}
                  disabled={onlineLyricsLoading}
                  title="选择本地 .lrc 歌词文件"
                  className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                >
                  <Upload className="w-3 h-3 shrink-0" />
                  <span>导入 .lrc</span>
                </button>

                <button
                  type="button"
                  onClick={handleMatchOnlineLyrics}
                  disabled={onlineLyricsLoading}
                  title="重新在线匹配同步歌词"
                  className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#D4A853] inline-flex items-center gap-1 transition-colors disabled:opacity-50"
                >
                  {onlineLyricsLoading ? (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                  ) : (
                    <RefreshCw className="w-3 h-3 shrink-0" />
                  )}
                  <span>匹配歌词</span>
                </button>

                {canSaveCachedLrc && (
                  <button
                    type="button"
                    onClick={() => void saveCachedLrcToMusicDir()}
                    title="将已匹配的在线歌词保存为音乐目录同名 .lrc"
                    className="px-2.5 py-1 rounded-lg bg-[#D4A853]/12 hover:bg-[#D4A853]/20 border border-[#D4A853]/30 text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1 transition-colors"
                  >
                    <Save className="w-3 h-3 shrink-0" />
                    <span>保存至目录</span>
                  </button>
                )}
              </div>
            )}

            {activeTab === 'booklet' && bookletImages.length > 1 && (
              <span className="hidden md:inline-block text-[11px] font-mono text-[#636978]">
                ← / → 或 [ / ] 翻页 · 点击画页切换 100% / 175%
              </span>
            )}
          </div>

          {/* Collapsible Passage Bookmarks Strip (Inside Right Column Only — Zero Left-Column Height Impact) */}
          {bookmarksOpen && isLocalBookmarkTrack && (
            <div
              className={`px-6 py-2.5 border-b border-white/[0.06] bg-[#121419]/75 shrink-0 space-y-2 ${chromeFadeClass}`}
            >
              <form
                onSubmit={(e) => void handleSubmitBookmark(e)}
                className="flex items-center gap-2"
              >
                <input
                  type="text"
                  value={bookmarkNote}
                  onChange={(e) => setBookmarkNote(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.stopPropagation();
                      e.preventDefault();
                      setBookmarksOpen(false);
                    }
                  }}
                  maxLength={64}
                  placeholder="乐段备注，如 华彩乐段"
                  aria-label="乐段书签备注"
                  className="flex-1 min-w-0 max-w-[280px] px-2.5 py-1 rounded-lg bg-[#0C0D10] border border-white/[0.09] focus:border-[#D4A853]/50 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                />
                <button
                  type="submit"
                  disabled={bookmarkSaving}
                  className="px-2.5 py-1 rounded-lg bg-[#D4A853]/15 hover:bg-[#D4A853]/25 border border-[#D4A853]/35 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1 shrink-0 transition-colors disabled:opacity-50"
                >
                  {bookmarkSaving ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                  ) : (
                    <BookmarkPlus className="w-3.5 h-3.5 shrink-0" />
                  )}
                  <span>打点</span>
                </button>
                {trackBookmarks.length === 0 && (
                  <span className="hidden xl:inline text-[11px] text-[#636978] truncate">
                    点击「打点」记录当前乐段位置，点击书签可跳转
                  </span>
                )}
              </form>

              {trackBookmarks.length > 0 && (
                <div className="flex items-center gap-1.5 flex-wrap max-h-[68px] overflow-y-auto">
                  {trackBookmarks.map((bm) => {
                    const ts = formatPreciseDuration(bm.positionSecs);
                    return (
                      <div
                        key={bm.id}
                        className="inline-flex items-center rounded-lg bg-[#161920] border border-white/[0.08] hover:border-[#D4A853]/35 overflow-hidden transition-colors max-w-full"
                      >
                        <button
                          type="button"
                          onClick={() => void seekPlayer(bm.positionSecs)}
                          title={`${ts}${bm.label ? ` · ${bm.label}` : ''} · 点击跳转`}
                          className="px-2 py-1 inline-flex items-center gap-1.5 text-left min-w-0 hover:bg-white/[0.04] transition-colors"
                        >
                          <span className="font-mono tabular-nums text-[11px] text-[#D4A853] shrink-0">
                            {ts}
                          </span>
                          {bm.label && (
                            <>
                              <span className="text-[#4B5160] text-[11px] shrink-0">·</span>
                              <span className="text-[12px] text-[#ECEEF2] truncate max-w-[160px]">
                                {bm.label}
                              </span>
                            </>
                          )}
                        </button>
                        <button
                          type="button"
                          onClick={() => void deleteTrackBookmark(bm.id)}
                          aria-label={`删除书签 ${ts}`}
                          title="删除书签"
                          className="px-1.5 py-1 border-l border-white/[0.06] text-[#636978] hover:text-rose-300 hover:bg-white/[0.06] transition-colors shrink-0"
                        >
                          <X className="w-3 h-3" />
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {/* Active Tab Viewport */}
          {activeTab === 'lyrics' ? (
            <SyncedLyricsViewport
              trackId={activeTrackId}
              effectiveTrackDuration={effectiveTrackDuration}
              strictCueBounds={strictCueBounds}
              syncedLyrics={syncedLyrics}
              plainLyrics={plainLyrics}
              lyricSource={lyricSource}
              lyricOffsetMs={lyricOffsetMs}
              loading={mediaAssetsLoading}
              onlineLyricsLoading={onlineLyricsLoading}
              hasTrack={hasTrack}
              isAudition={isAudition}
              isOpticalTrack={isOpticalTrack}
              bookletCount={totalBookletCount}
              pureFocusMode={pureFocusMode}
              dimChrome={dimChrome}
              onOpenBooklet={handleOpenBooklet}
              onMatchOnlineLyrics={handleMatchOnlineLyrics}
              onImportLocalLrc={handleImportLocalLrc}
              seekPlayer={seekPlayer}
            />
          ) : (
            <BookletGalleryViewport
              trackId={activeTrackId}
              images={bookletImages}
              pdfs={bookletPdfs}
              loading={mediaAssetsLoading && totalBookletCount === 0}
              active={activeTab === 'booklet'}
              pureFocusMode={pureFocusMode}
              dimChrome={dimChrome}
            />
          )}
        </div>
      </div>
    </section>
  );
};

export const NowPlayingDrawer: React.FC = () => {
  const nowPlayingOpen = useAppStore((s) => s.nowPlayingOpen);
  if (!nowPlayingOpen) return null;
  return <NowPlayingDrawerContent />;
};
