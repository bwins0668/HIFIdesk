import React, { useEffect, useMemo, useState } from 'react';
import {
  Disc3,
  Maximize2,
  Pause,
  Play,
  SkipBack,
  SkipForward,
} from 'lucide-react';
import { formatAudioSpec, resolveCoverSrc, tauriApi } from '../api/tauri';
import type { LocalTrack } from '../types/ipc';
import { useAppStore } from '../store/useAppStore';
import {
  clampTrackSeekPosition,
  resolveEffectiveTrackDuration,
  sanitizeFallbackReason,
} from '../utils/audioFormat';

interface MiniProgressHairlineProps {
  currentTrack: LocalTrack | null;
  isAudition: boolean;
  fallbackDuration?: number;
}

const MiniProgressHairline = React.memo<MiniProgressHairlineProps>(
  ({ currentTrack, isAudition, fallbackDuration = 0 }) => {
    const positionSecs = useAppStore((s) => s.playbackProgress.positionSecs);
    const progressDurationSecs = useAppStore((s) => s.playbackProgress.durationSecs);

    const reportedDur = progressDurationSecs > 0 ? progressDurationSecs : fallbackDuration;
    const duration = resolveEffectiveTrackDuration(currentTrack, reportedDur, isAudition);
    const position = clampTrackSeekPosition(positionSecs || 0, duration);
    const progressPct =
      duration > 0
        ? Math.min(100, Math.max(0, (position / duration) * 100))
        : 0;

    return (
      <div
        role="progressbar"
        aria-label="播放进度"
        aria-valuemin={0}
        aria-valuemax={Math.round(duration)}
        aria-valuenow={Math.round(position)}
        className="h-[2px] w-full bg-white/[0.06] shrink-0 overflow-hidden"
      >
        <div
          className="h-full bg-[#D4A853] transition-[width] duration-200 ease-linear"
          style={{ width: `${progressPct}%` }}
        />
      </div>
    );
  },
);
MiniProgressHairline.displayName = 'MiniProgressHairline';

function formatCompactSpec(spec: string | null): string | null {
  if (!spec) return null;
  const trimmed = spec.trim();
  if (!trimmed) return null;

  const dsdMatch = trimmed.match(/\b(DSD\d+)\b/i);
  if (dsdMatch) {
    return dsdMatch[1].toUpperCase();
  }

  const compact = trimmed
    .replace(/(\d+)\s*bit\s*\/\s*(\d+(?:\.\d+)?)\s*khz/gi, '$1/$2')
    .replace(/\s*·\s*/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();

  return compact || trimmed;
}

const MiniTransportBarInner: React.FC = () => {
  const isPlaying = useAppStore((s) => s.playback.isPlaying);
  const isAudition = useAppStore((s) => s.playback.isAudition);
  const currentTrack = useAppStore((s) => s.playback.currentTrack);
  const auditionTrack = useAppStore((s) => s.playback.auditionTrack);
  const playbackDurationSecs = useAppStore((s) => s.playback.durationSecs);
  const signalPath = useAppStore((s) => s.playback.signalPath);
  const wasapiExclusive = useAppStore((s) => s.playback.wasapiExclusive);
  const bitPerfectMode = useAppStore((s) => s.playback.bitPerfectMode);
  const dopActive = useAppStore((s) => Boolean(s.playback.dopActive));
  const channelGuardActive = useAppStore((s) => Boolean(s.playback.channelGuardActive));
  const deviceFallbackReason = useAppStore((s) => s.playback.deviceFallbackReason ?? null);
  const standbyDeviceName = useAppStore((s) => s.playback.standbyDeviceName ?? null);
  const sampleRate = useAppStore((s) => s.playback.sampleRate);
  const bitDepth = useAppStore((s) => s.playback.bitDepth);
  const codecInfo = useAppStore((s) => s.playback.codecInfo);

  const localAlbums = useAppStore((s) => s.localAlbums);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const opticalCoverPath = useAppStore((s) => s.opticalSnapshot?.coverPath ?? null);
  const opticalCoverUpdatedAt = useAppStore((s) => s.opticalSnapshot?.coverUpdatedAt ?? 0);
  const hasCloudQueueNav = useAppStore((s) =>
    Boolean(s.cloudStreamQueue && s.cloudStreamQueue.items.length > 1),
  );
  const togglePlay = useAppStore((s) => s.togglePlay);
  const prevTrack = useAppStore((s) => s.prevTrack);
  const nextTrack = useAppStore((s) => s.nextTrack);
  const setMiniMode = useAppStore((s) => s.setMiniMode);

  const [coverErr, setCoverErr] = useState(false);

  const hasTrack = Boolean(currentTrack || auditionTrack);
  const isCloudStream = Boolean(isAudition && auditionTrack?.isCloudStream);
  const canSwitchTrack = hasTrack && (!isAudition || hasCloudQueueNav);

  const activeTitle = isAudition
    ? auditionTrack?.title || (isCloudStream ? '云端播放' : '在线试听')
    : currentTrack?.title || '未播放';

  const activeArtist = isAudition
    ? auditionTrack?.artist || (isCloudStream ? '百度网盘' : '在线试听')
    : currentTrack?.artist || '';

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

  const coverSrc = useMemo(() => {
    if (isAudition) {
      return resolveCoverSrc(auditionTrack?.coverUrl);
    }
    if (!currentTrack) return null;
    if (currentTrack.id.startsWith('optical::') || currentTrack.albumId.startsWith('optical::')) {
      const rawOptical =
        opticalCoverPath || currentTrack.coverThumbPath || currentTrack.coverPath || null;
      return resolveCoverSrc(rawOptical, opticalCoverUpdatedAt > 0 ? opticalCoverUpdatedAt : undefined);
    }
    const fromAlbum = albumCoverLookup.get(currentTrack.albumId);
    const rawCover =
      currentTrack.coverThumbPath ||
      fromAlbum?.coverThumbPath ||
      currentTrack.coverPath ||
      fromAlbum?.coverPath ||
      null;
    return resolveCoverSrc(rawCover, fromAlbum?.coverUpdatedAt);
  }, [
    isAudition,
    auditionTrack,
    currentTrack,
    albumCoverLookup,
    opticalCoverPath,
    opticalCoverUpdatedAt,
  ]);

  useEffect(() => {
    setCoverErr(false);
  }, [coverSrc]);

  const fullSpec = useMemo(() => {
    if (!hasTrack) return null;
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
      );
    }
    if (!isAudition && currentTrack) {
      if (currentTrack.sampleRate > 0 || currentTrack.bitDepth > 0 || currentTrack.format) {
        return formatAudioSpec(
          currentTrack.sampleRate,
          currentTrack.bitDepth,
          currentTrack.format,
        );
      }
    }
    if (sampleRate > 0 || bitDepth > 0) {
      return formatAudioSpec(sampleRate, bitDepth, currentTrack?.format);
    }
    if (codecInfo && codecInfo.trim()) {
      return codecInfo.trim();
    }
    return null;
  }, [hasTrack, signalPath, isAudition, currentTrack, sampleRate, bitDepth, codecInfo]);

  const compactSpec = useMemo(() => formatCompactSpec(fullSpec), [fullSpec]);

  const dacStatus = useMemo(() => {
    const fallbackReason = sanitizeFallbackReason(deviceFallbackReason);
    const hasStandby = Boolean(!fallbackReason && standbyDeviceName?.trim());
    const quality = signalPath?.quality;
    const isIdleOrMissing = !quality || quality === 'idle';
    const exclusiveLive = isIdleOrMissing
      ? Boolean(signalPath ? signalPath.exclusiveActive : wasapiExclusive)
      : Boolean(signalPath?.exclusiveActive);
    const rateMismatch = Boolean(
      !isIdleOrMissing &&
        !dopActive &&
        signalPath &&
        signalPath.sourceSampleRate > 0 &&
        signalPath.outputSampleRate > 0 &&
        signalPath.sourceSampleRate < 2_800_000 &&
        signalPath.sourceSampleRate !== signalPath.outputSampleRate,
    );
    const chMismatch = Boolean(
      !isIdleOrMissing &&
        !dopActive &&
        signalPath &&
        signalPath.sourceChannels > 0 &&
        signalPath.outputChannels > 0 &&
        signalPath.sourceChannels !== signalPath.outputChannels,
    );

    if (fallbackReason) {
      if (exclusiveLive) {
        return {
          label: '无损',
          title: fallbackReason,
          dotClass: 'bg-sky-400',
          textClass: 'text-sky-300',
        };
      }
      return {
        label: '回退',
        title: fallbackReason,
        dotClass: 'bg-amber-400',
        textClass: 'text-amber-300',
      };
    }

    if (dopActive && exclusiveLive && Boolean(bitPerfectMode) && !hasStandby) {
      return {
        label: 'DoP',
        title: 'DoP 原生直出',
        dotClass: 'bg-emerald-400',
        textClass: 'text-emerald-300',
      };
    }

    if (
      !hasStandby &&
      !channelGuardActive &&
      !rateMismatch &&
      !chMismatch &&
      ((quality === 'bitPerfect' && exclusiveLive) ||
        (isIdleOrMissing && exclusiveLive && Boolean(bitPerfectMode)))
    ) {
      return {
        label: '直通',
        title: 'WASAPI 源码直通',
        dotClass: 'bg-emerald-400',
        textClass: 'text-emerald-300',
      };
    }
    if (quality === 'highQualityLossless' || exclusiveLive) {
      return {
        label: '无损',
        title: channelGuardActive
          ? 'WASAPI 独占 · 多声道折混'
          : rateMismatch
            ? 'WASAPI 独占 · 采样率适配'
            : 'WASAPI 独占无损',
        dotClass: 'bg-sky-400',
        textClass: 'text-sky-300',
      };
    }
    return {
      label: '混音',
      title: '系统混音输出',
      dotClass: 'bg-amber-400',
      textClass: 'text-amber-300',
    };
  }, [
    deviceFallbackReason,
    standbyDeviceName,
    signalPath,
    wasapiExclusive,
    dopActive,
    bitPerfectMode,
    channelGuardActive,
  ]);

  const titleTooltip = activeArtist ? `${activeTitle} — ${activeArtist}` : activeTitle;

  return (
    <div className="h-screen w-screen bg-[#0C0D10] border border-white/[0.1] flex flex-col select-none overflow-hidden">
      <MiniProgressHairline
        currentTrack={currentTrack}
        isAudition={isAudition}
        fallbackDuration={playbackDurationSecs || currentTrack?.durationSecs || 0}
      />

      <div
        className="flex-1 px-2.5 flex items-center gap-2.5 min-w-0"
        onMouseDown={(e) => {
          if (e.button === 0 && !(e.target as HTMLElement).closest('button')) {
            void tauriApi.windowStartDragging();
          }
        }}
      >
        {/* 44x44 Album Cover or Disc3 Placeholder */}
        <div className="w-[44px] h-[44px] rounded-md bg-[#121419] border border-white/[0.1] overflow-hidden shrink-0 flex items-center justify-center">
          {coverSrc && !coverErr ? (
            <img
              src={coverSrc}
              alt={activeTitle}
              draggable={false}
              onError={() => setCoverErr(true)}
              className="w-full h-full object-cover"
            />
          ) : (
            <Disc3
              className={`w-5 h-5 ${
                isPlaying
                  ? 'text-[#D4A853]/85 animate-spin [animation-duration:10s]'
                  : 'text-[#636978]'
              }`}
            />
          )}
        </div>

        {/* Center Track Title + DAC Status Dot & Clean Mono Spec */}
        <div className="min-w-0 flex-1">
          <p
            title={titleTooltip}
            className="text-[12px] font-medium text-[#ECEEF2] truncate leading-tight"
          >
            {activeTitle}
          </p>

          <div className="flex items-center gap-1.5 mt-1 min-w-0 text-[11px] leading-none">
            <span
              title={dacStatus.title}
              className="inline-flex items-center gap-1 shrink-0 font-medium"
            >
              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dacStatus.dotClass}`} />
              <span className={dacStatus.textClass}>{dacStatus.label}</span>
            </span>

            {compactSpec ? (
              <>
                <span className="text-[#636978] shrink-0">·</span>
                <span
                  title={fullSpec ?? compactSpec}
                  className="min-w-0 font-mono tabular-nums text-[#9BA1AE] truncate"
                >
                  {compactSpec}
                </span>
              </>
            ) : !hasTrack ? (
              <>
                <span className="text-[#636978] shrink-0">·</span>
                <span className="text-[#636978] truncate">待机</span>
              </>
            ) : null}
          </div>
        </div>

        {/* Right Transport Controls + Restore Main Window */}
        <div className="flex items-center gap-1 shrink-0">
          <button
            type="button"
            onClick={() => void prevTrack()}
            disabled={!canSwitchTrack}
            title="上一曲"
            aria-label="上一曲"
            className="p-1.5 rounded-md text-[#ECEEF2] hover:bg-[#121419] disabled:opacity-35 disabled:cursor-not-allowed transition-colors shrink-0 focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/60"
          >
            <SkipBack className="w-3.5 h-3.5 fill-current" />
          </button>

          <button
            type="button"
            onClick={() => void togglePlay()}
            disabled={!hasTrack}
            title={isPlaying ? '暂停 (Space)' : '播放 (Space)'}
            aria-label={isPlaying ? '暂停' : '播放'}
            className="w-7 h-7 rounded-full bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] flex items-center justify-center disabled:opacity-40 disabled:cursor-not-allowed transition-colors active:scale-95 shrink-0 focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/60"
          >
            {isPlaying ? (
              <Pause className="w-3.5 h-3.5 fill-current" />
            ) : (
              <Play className="w-3.5 h-3.5 fill-current ml-0.5" />
            )}
          </button>

          <button
            type="button"
            onClick={() => void nextTrack()}
            disabled={!canSwitchTrack}
            title="下一曲"
            aria-label="下一曲"
            className="p-1.5 rounded-md text-[#ECEEF2] hover:bg-[#121419] disabled:opacity-35 disabled:cursor-not-allowed transition-colors shrink-0 focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/60"
          >
            <SkipForward className="w-3.5 h-3.5 fill-current" />
          </button>

          <button
            type="button"
            onClick={() => void setMiniMode(false)}
            title="还原主窗口"
            aria-label="还原主窗口"
            className="ml-0.5 p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-[#121419] border border-transparent hover:border-white/[0.1] transition-colors shrink-0 focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/60"
          >
            <Maximize2 className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
    </div>
  );
};

export const MiniTransportBar = React.memo(MiniTransportBarInner);
MiniTransportBar.displayName = 'MiniTransportBar';

export default MiniTransportBar;
