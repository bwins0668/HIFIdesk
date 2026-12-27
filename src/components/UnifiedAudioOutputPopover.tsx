import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowDownLeft,
  ArrowUpRight,
  Check,
  ChevronDown,
  ChevronRight,
  Loader2,
  RefreshCw,
  Settings2,
  Wifi,
  X,
} from 'lucide-react';
import type { AudioSignalPath } from '../types/ipc';
import { formatBitrate, formatBytes } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import {
  TOP_MODAL_SELECTOR,
  formatFriendlyDeviceName,
  formatRateLabel,
  sanitizeFallbackReason,
} from '../utils/audioFormat';

export interface UnifiedAudioOutputPopoverProps {
  open: boolean;
  onClose: () => void;
}

type PurityTier = 'bitPerfect' | 'highQualityLossless' | 'osMixerResampled';
type DsdOutputMode = 'pcm' | 'native';

const RAM_PRELOAD_OPTIONS: ReadonlyArray<{ label: string; value: number }> = [
  { label: '关闭', value: 0 },
  { label: '256M', value: 256 },
  { label: '512M', value: 512 },
  { label: '1G', value: 1024 },
];

const DAC_PROBE_RATES: ReadonlyArray<{ hz: number; label: string; ultraHigh: boolean }> = [
  { hz: 44100, label: '44.1k', ultraHigh: false },
  { hz: 48000, label: '48k', ultraHigh: false },
  { hz: 88200, label: '88.2k', ultraHigh: false },
  { hz: 96000, label: '96k', ultraHigh: false },
  { hz: 176400, label: '176.4k', ultraHigh: true },
  { hz: 192000, label: '192k', ultraHigh: true },
  { hz: 352800, label: '352.8k', ultraHigh: true },
  { hz: 384000, label: '384k', ultraHigh: true },
  { hz: 705600, label: '705.6k', ultraHigh: true },
  { hz: 768000, label: '768k', ultraHigh: true },
];

const DAC_PROBE_BIT_DEPTHS: readonly number[] = [16, 24, 32];

function normalizeDsdMode(raw?: string | null): DsdOutputMode {
  const normalized = (raw || '').trim().toLowerCase();
  if (normalized === 'native' || normalized === 'dop') return 'native';
  return 'pcm';
}

interface HonestPurityInput {
  signalPath: AudioSignalPath | null | undefined;
  wasapiExclusive: boolean;
  bitPerfectMode: boolean;
  dopActive: boolean;
  hasFallbackReason: boolean;
  hasOfflineTargetDevice: boolean;
  channelGuardActive: boolean;
  sampleRateAdapted: boolean;
  channelAdapted: boolean;
}

function resolvePurityTier(input: HonestPurityInput): PurityTier {
  const {
    signalPath,
    wasapiExclusive,
    bitPerfectMode,
    dopActive,
    hasFallbackReason,
    hasOfflineTargetDevice,
    channelGuardActive,
    sampleRateAdapted,
    channelAdapted,
  } = input;

  const raw = signalPath?.quality;
  const isIdle = !raw || raw === 'idle';
  const exclusiveLive = isIdle
    ? Boolean(signalPath ? signalPath.exclusiveActive : wasapiExclusive)
    : Boolean(signalPath?.exclusiveActive);

  // Never fake a green Bit-Perfect indicator when ANY device/exclusive/DoP fallback,
  // offline standby DAC, multichannel fold-down, or hardware clock adaptation is active.
  if (!exclusiveLive || raw === 'osMixerResampled') {
    return 'osMixerResampled';
  }
  if (
    hasFallbackReason ||
    hasOfflineTargetDevice ||
    channelGuardActive ||
    sampleRateAdapted ||
    channelAdapted
  ) {
    return 'highQualityLossless';
  }
  if (dopActive && bitPerfectMode) {
    return 'bitPerfect';
  }
  if (raw === 'bitPerfect' && bitPerfectMode) {
    return 'bitPerfect';
  }
  if (raw === 'highQualityLossless') {
    return 'highQualityLossless';
  }
  if (isIdle && bitPerfectMode) {
    return 'bitPerfect';
  }
  return 'highQualityLossless';
}

const PURITY_META: Record<
  PurityTier,
  {
    pillLabel: string;
    dotClass: string;
    textClass: string;
  }
> = {
  bitPerfect: {
    pillLabel: '源码直通',
    dotClass: 'bg-emerald-400',
    textClass: 'text-emerald-300',
  },
  highQualityLossless: {
    pillLabel: '无损高清',
    dotClass: 'bg-sky-400',
    textClass: 'text-sky-300',
  },
  osMixerResampled: {
    pillLabel: '系统混音',
    dotClass: 'bg-amber-400',
    textClass: 'text-amber-300',
  },
};

interface LiveSourceSpecLineProps {
  codec: string;
  sampleRate: number;
  bitDepth: number;
  channels: number;
  fallbackBitrateKbps: number;
  hasTrack: boolean;
  isOpticalSource: boolean;
  isWirelessDapSource: boolean;
  ramPreloadActive: boolean;
  ramPreloadBytes: number;
}

const LiveSourceSpecLine = React.memo<LiveSourceSpecLineProps>(
  ({
    codec,
    sampleRate,
    bitDepth,
    channels,
    fallbackBitrateKbps,
    hasTrack,
    isOpticalSource,
    isWirelessDapSource,
    ramPreloadActive,
    ramPreloadBytes,
  }) => {
    const liveBitrateKbps = useAppStore((s) => s.playbackProgress.bitrateKbps);
    const effectiveBitrate = liveBitrateKbps > 0 ? liveBitrateKbps : fallbackBitrateKbps;

    if (!hasTrack) {
      return (
        <span className="text-[12px] font-mono tabular-nums text-[#636978] truncate">
          待机
        </span>
      );
    }

    const parts: string[] = [];
    if (isWirelessDapSource) {
      parts.push('无线直拉');
    } else if (isOpticalSource && !/cd-?da/i.test(codec)) {
      parts.push('光盘');
    }
    if (codec) parts.push(codec.toUpperCase());

    const rateText = formatRateLabel(sampleRate);
    if (bitDepth > 0 && rateText) {
      parts.push(`${bitDepth}-bit / ${rateText}`);
    } else if (rateText) {
      parts.push(rateText);
    } else if (bitDepth > 0) {
      parts.push(`${bitDepth}-bit`);
    }

    if (channels > 0) {
      parts.push(`${channels}ch`);
    }

    const bitrateText = formatBitrate(effectiveBitrate);
    if (bitrateText) {
      parts.push(bitrateText);
    }

    if (ramPreloadActive) {
      parts.push(ramPreloadBytes > 0 ? `RAM ${formatBytes(ramPreloadBytes)}` : 'RAM');
    }

    const line = parts.length > 0 ? parts.join(' · ') : '解析中';

    return (
      <span
        title={line}
        className="text-[12px] font-mono tabular-nums text-[#ECEEF2] truncate"
      >
        {line}
      </span>
    );
  },
);
LiveSourceSpecLine.displayName = 'LiveSourceSpecLine';

const UnifiedAudioOutputPopoverContent: React.FC<{ onClose: () => void }> = ({ onClose }) => {
  // Atomic Zustand selectors only (never subscribe to whole `s.playback`)
  const audioDevices = useAppStore((s) => s.audioDevices);
  const loadAudioDevices = useAppStore((s) => s.loadAudioDevices);
  const setAudioDevice = useAppStore((s) => s.setAudioDevice);
  const setWasapiExclusive = useAppStore((s) => s.setWasapiExclusive);
  const setBitPerfectMode = useAppStore((s) => s.setBitPerfectMode);
  const setDsdOutputMode = useAppStore((s) => s.setDsdOutputMode);
  const setRamPreloadMaxMb = useAppStore((s) => s.setRamPreloadMaxMb);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const dacCapabilities = useAppStore((s) => s.dacCapabilities);
  const dacCapabilitiesLoading = useAppStore((s) => s.dacCapabilitiesLoading);
  const probeDacCapabilities = useAppStore((s) => s.probeDacCapabilities);
  const setChannelGuardEnabled = useAppStore((s) => s.setChannelGuardEnabled);
  const setReleaseExclusiveOnPause = useAppStore((s) => s.setReleaseExclusiveOnPause);
  const adoptSystemDefaultAudioDevice = useAppStore((s) => s.adoptSystemDefaultAudioDevice);
  const dapDevice = useAppStore((s) => s.dapSnapshot.device);
  const handoffBusy = useAppStore((s) => s.handoffBusy);
  const pushHandoffToPlayer = useAppStore((s) => s.pushHandoffToPlayer);
  const pullHandoffFromPlayer = useAppStore((s) => s.pullHandoffFromPlayer);

  const settingsDsdOutputMode = useAppStore((s) => s.settings.dsdOutputMode);
  const dsdTargetSampleRate = useAppStore((s) => s.settings.dsdTargetSampleRate);
  const ramPreloadMaxMb = useAppStore((s) => s.settings.ramPreloadMaxMb ?? 512);
  const releaseExclusiveOnPause = useAppStore((s) => s.settings.releaseExclusiveOnPause ?? true);
  const channelGuardEnabled = useAppStore(
    (s) => s.playback.channelGuardEnabled ?? s.settings.channelGuardEnabled ?? true,
  );
  const channelGuardActive = useAppStore((s) => Boolean(s.playback.channelGuardActive));
  const channelGuardNote = useAppStore((s) => s.playback.channelGuardNote ?? null);
  const standbyDeviceName = useAppStore((s) => s.playback.standbyDeviceName ?? null);
  const idleExclusiveReleased = useAppStore((s) => Boolean(s.playback.idleExclusiveReleased));

  const signalPath = useAppStore((s) => s.playback.signalPath);
  const wasapiExclusive = useAppStore((s) => s.playback.wasapiExclusive);
  const bitPerfectModeRaw = useAppStore((s) => s.playback.bitPerfectMode);
  const audioDevice = useAppStore((s) => s.playback.audioDevice);
  const activeAudioDevice = useAppStore((s) => s.playback.activeAudioDevice);
  const activeDeviceName = useAppStore((s) => s.playback.activeDeviceName);
  const configuredDeviceName = useAppStore((s) => s.playback.configuredDeviceName);
  const deviceFallbackReason = useAppStore((s) => s.playback.deviceFallbackReason);
  const isAudition = useAppStore((s) => Boolean(s.playback.isAudition));
  const hasCurrentTrack = useAppStore((s) => Boolean(s.playback.currentTrack));
  const hasAuditionTrack = useAppStore((s) => Boolean(s.playback.auditionTrack));
  const currentTrackId = useAppStore((s) => s.playback.currentTrack?.id);
  const activeTrackId = currentTrackId ?? '';
  const currentTrackFilePath = useAppStore((s) => s.playback.currentTrack?.filePath ?? '');
  const currentTrackFormat = useAppStore((s) => s.playback.currentTrack?.format ?? '');
  const currentTrackSampleRate = useAppStore((s) => s.playback.currentTrack?.sampleRate ?? 0);
  const currentTrackBitDepth = useAppStore((s) => s.playback.currentTrack?.bitDepth ?? 0);
  const currentTrackChannels = useAppStore((s) => s.playback.currentTrack?.channels ?? 0);
  const currentTrackBitrateKbps = useAppStore((s) => s.playback.currentTrack?.bitrateKbps ?? 0);
  const sampleRate = useAppStore((s) => s.playback.sampleRate);
  const bitDepth = useAppStore((s) => s.playback.bitDepth);
  const channels = useAppStore((s) => s.playback.channels);
  const bitrateKbps = useAppStore((s) => s.playback.bitrateKbps);
  const codecInfo = useAppStore((s) => s.playback.codecInfo);
  const playbackDsdOutputMode = useAppStore((s) => s.playback.dsdOutputMode);
  const dopActive = useAppStore((s) => Boolean(s.playback.dopActive));
  const ramPreloadActive = useAppStore((s) => Boolean(s.playback.ramPreloadActive));
  const ramPreloadBytes = useAppStore((s) => s.playback.ramPreloadBytes ?? 0);

  const [refreshingDevices, setRefreshingDevices] = useState(false);
  const [switchingDeviceId, setSwitchingDeviceId] = useState<string | null>(null);
  const [adoptingDefaultDevice, setAdoptingDefaultDevice] = useState(false);
  const [togglingExclusive, setTogglingExclusive] = useState(false);
  const [togglingIdleRelease, setTogglingIdleRelease] = useState(false);
  const [togglingBitPerfect, setTogglingBitPerfect] = useState(false);
  const [switchingRamPreload, setSwitchingRamPreload] = useState(false);
  const [switchingDsdMode, setSwitchingDsdMode] = useState(false);
  const [enablingBitPerfect, setEnablingBitPerfect] = useState(false);
  const [togglingChannelGuard, setTogglingChannelGuard] = useState(false);
  const [dacMatrixOpen, setDacMatrixOpen] = useState(() => Boolean(dacCapabilities));
  const [rightOffsetPx, setRightOffsetPx] = useState<number>(16);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useLayoutEffect(() => {
    const clampHorizontal = () => {
      const el = popoverRef.current;
      if (!el || typeof window === 'undefined') return;
      const pad = 8;
      const width = el.offsetWidth || 384;
      const preferredRight = 16;
      const leftIfPreferred = window.innerWidth - preferredRight - width;
      if (leftIfPreferred < pad) {
        const adjustedRight = Math.max(pad, window.innerWidth - width - pad);
        setRightOffsetPx(adjustedRight);
      } else {
        setRightOffsetPx(preferredRight);
      }
    };
    clampHorizontal();
    window.addEventListener('resize', clampHorizontal);
    return () => window.removeEventListener('resize', clampHorizontal);
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      const s = useAppStore.getState();
      const hasHigherModal = Boolean(
        s.opticalRipModalOpen ||
          s.cueSplitModalOpen ||
          s.purityModalOpen ||
          s.repackageModalOpen ||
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
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  useEffect(() => {
    let active = true;
    setRefreshingDevices(true);
    void loadAudioDevices().finally(() => {
      if (active && mountedRef.current) {
        setRefreshingDevices(false);
      }
    });
    return () => {
      active = false;
    };
  }, [loadAudioDevices]);

  const bitPerfectEnabled = Boolean(bitPerfectModeRaw);
  const hasTrack = hasCurrentTrack || hasAuditionTrack;
  const isOpticalSource = !isAudition && activeTrackId.startsWith('optical::');
  const isWirelessDapSource =
    !isAudition &&
    activeTrackId.startsWith('dap::') &&
    /^https?:\/\//i.test(currentTrackFilePath);
  const effectiveDsdMode = normalizeDsdMode(playbackDsdOutputMode || settingsDsdOutputMode);
  const dsdTargetRateText = formatRateLabel(dsdTargetSampleRate || 176400) || '176.4 kHz';

  const hasActiveSignal = Boolean(
    signalPath && signalPath.quality && signalPath.quality !== 'idle',
  );
  const bitPerfectActive = hasActiveSignal ? signalPath!.bitPerfectActive : bitPerfectEnabled;
  const exclusiveActive = hasActiveSignal
    ? signalPath!.exclusiveActive
    : Boolean(signalPath ? signalPath.exclusiveActive : wasapiExclusive);
  const dopSafetyFallback =
    effectiveDsdMode === 'native' && (!exclusiveActive || !bitPerfectActive);

  const rawSourceCodec =
    (signalPath?.sourceCodec && signalPath.sourceCodec.trim()) ||
    (currentTrackFormat && currentTrackFormat.trim()) ||
    (codecInfo && codecInfo.trim()) ||
    '';
  const sourceSampleRate =
    (signalPath?.sourceSampleRate && signalPath.sourceSampleRate > 0
      ? signalPath.sourceSampleRate
      : currentTrackSampleRate || sampleRate) || 0;
  const sourceBitDepth =
    (signalPath?.sourceBitDepth && signalPath.sourceBitDepth > 0
      ? signalPath.sourceBitDepth
      : currentTrackBitDepth || bitDepth) || 0;
  const sourceChannels =
    (signalPath?.sourceChannels && signalPath.sourceChannels > 0
      ? signalPath.sourceChannels
      : currentTrackChannels || channels) || 0;
  const sourceBitrateKbps =
    (signalPath?.sourceBitrateKbps && signalPath.sourceBitrateKbps > 0
      ? signalPath.sourceBitrateKbps
      : bitrateKbps || currentTrackBitrateKbps) || 0;

  const isOpticalCdda = useMemo(() => {
    if (!isOpticalSource) return false;
    const fmtUpper = (currentTrackFormat || rawSourceCodec).trim().toUpperCase();
    if (fmtUpper.includes('CD-DA') || fmtUpper === 'CDDA') return true;
    if (currentTrackFilePath.startsWith('http://127.0.0.1:')) return true;
    if (
      (fmtUpper === 'WAV' || fmtUpper.startsWith('PCM') || fmtUpper === '') &&
      (sourceSampleRate === 0 || sourceSampleRate === 44100) &&
      (sourceBitDepth === 0 || sourceBitDepth === 16)
    ) {
      return true;
    }
    return false;
  }, [
    isOpticalSource,
    currentTrackFormat,
    rawSourceCodec,
    currentTrackFilePath,
    sourceSampleRate,
    sourceBitDepth,
  ]);

  const sourceCodec = useMemo(() => {
    if (isOpticalCdda && /^(pcm|wav|cdda|cd-da)/i.test(rawSourceCodec)) {
      return 'CD-DA';
    }
    return rawSourceCodec;
  }, [isOpticalCdda, rawSourceCodec]);

  const isDsdSource = useMemo(() => {
    const upper = sourceCodec.toUpperCase();
    return (
      upper.includes('DSD') ||
      upper === 'DSF' ||
      upper === 'DFF' ||
      sourceSampleRate >= 2_800_000
    );
  }, [sourceCodec, sourceSampleRate]);

  const safeFallbackReason = sanitizeFallbackReason(deviceFallbackReason);

  const friendlyStandbyDeviceName = useMemo(() => {
    if (!standbyDeviceName || !standbyDeviceName.trim()) return null;
    return (
      formatFriendlyDeviceName(standbyDeviceName) ||
      formatFriendlyDeviceName(configuredDeviceName) ||
      '已绑定外置音频设备'
    );
  }, [standbyDeviceName, configuredDeviceName]);

  const hasStandbyDevice = !safeFallbackReason && Boolean(friendlyStandbyDeviceName);

  const configuredDeviceId = audioDevice || 'auto';
  const activeDeviceRaw =
    activeAudioDevice && activeAudioDevice !== 'auto'
      ? activeAudioDevice
      : hasStandbyDevice
        ? 'auto'
        : configuredDeviceId;

  const deviceOptions = useMemo(() => {
    return audioDevices.filter((d) => d.id && d.id !== 'auto');
  }, [audioDevices]);

  const defaultSystemDeviceName = useMemo(() => {
    const def = deviceOptions.find((d) => d.isDefault);
    return formatFriendlyDeviceName(def?.name);
  }, [deviceOptions]);

  const activeDeviceInfo = useMemo(() => {
    if (activeDeviceRaw && activeDeviceRaw !== 'auto') {
      const matched = deviceOptions.find(
        (d) => d.id === activeDeviceRaw || d.name === activeDeviceRaw,
      );
      if (matched) return matched;
    }
    return deviceOptions.find((d) => d.isDefault) ?? null;
  }, [deviceOptions, activeDeviceRaw]);

  const outputDeviceName = useMemo(() => {
    if (hasActiveSignal) {
      const liveOut = formatFriendlyDeviceName(signalPath?.outputDeviceName);
      if (liveOut) return liveOut;
    }
    const directActive = formatFriendlyDeviceName(activeDeviceName);
    if (directActive && (!hasStandbyDevice || directActive !== friendlyStandbyDeviceName)) {
      return directActive;
    }

    const signalOut = formatFriendlyDeviceName(signalPath?.outputDeviceName);
    if (signalOut && (!hasStandbyDevice || signalOut !== friendlyStandbyDeviceName)) {
      return signalOut;
    }

    const matchedFriendly = formatFriendlyDeviceName(activeDeviceInfo?.name);
    if (matchedFriendly) return matchedFriendly;

    if (hasStandbyDevice) {
      return defaultSystemDeviceName || '系统默认';
    }

    const configuredFriendly = formatFriendlyDeviceName(configuredDeviceName);
    if (configuredFriendly) return configuredFriendly;

    return formatFriendlyDeviceName(activeDeviceRaw) || '系统默认';
  }, [
    hasActiveSignal,
    signalPath?.outputDeviceName,
    activeDeviceName,
    activeDeviceInfo?.name,
    configuredDeviceName,
    activeDeviceRaw,
    hasStandbyDevice,
    friendlyStandbyDeviceName,
    defaultSystemDeviceName,
  ]);

  const isSavedDeviceOffline = useMemo(() => {
    if (configuredDeviceId === 'auto') return false;
    return !deviceOptions.some((d) => d.id === configuredDeviceId);
  }, [configuredDeviceId, deviceOptions]);

  const outputSampleRate = signalPath?.outputSampleRate ?? 0;
  const outputChannels = signalPath?.outputChannels ?? 0;

  const sampleRateAdaptationReason = useMemo(() => {
    if (
      !hasActiveSignal ||
      isDsdSource ||
      dopActive ||
      sourceSampleRate <= 0 ||
      outputSampleRate <= 0 ||
      sourceSampleRate === outputSampleRate
    ) {
      return null;
    }
    const srcLabel = formatRateLabel(sourceSampleRate) || `${sourceSampleRate} Hz`;
    const outLabel = formatRateLabel(outputSampleRate) || `${outputSampleRate} Hz`;
    if (exclusiveActive) {
      return `设备不支持 ${srcLabel}，已适配为 ${outLabel}`;
    }
    return `经系统混音重采样：${srcLabel} → ${outLabel}`;
  }, [
    hasActiveSignal,
    isDsdSource,
    dopActive,
    sourceSampleRate,
    outputSampleRate,
    exclusiveActive,
  ]);

  const channelAdaptationReason = useMemo(() => {
    if (!hasActiveSignal || isDsdSource || dopActive) return null;
    if (channelGuardActive) {
      if (channelGuardNote && channelGuardNote.trim()) {
        return channelGuardNote.trim();
      }
      const chLabel = sourceChannels === 6 ? '5.1' : `${sourceChannels || 6}`;
      return `${chLabel} 声道已折混为立体声`;
    }
    if (
      sourceChannels > 0 &&
      outputChannels > 0 &&
      sourceChannels !== outputChannels
    ) {
      return `${sourceChannels} 声道已适配为 ${outputChannels} 声道`;
    }
    return null;
  }, [
    hasActiveSignal,
    isDsdSource,
    dopActive,
    channelGuardActive,
    channelGuardNote,
    sourceChannels,
    outputChannels,
  ]);

  const exclusiveHandshakeFallbackReason = useMemo(() => {
    if (safeFallbackReason) return null;
    if (wasapiExclusive && !exclusiveActive && (hasActiveSignal || signalPath)) {
      return '独占模式被占用，已回退至共享模式';
    }
    return null;
  }, [safeFallbackReason, wasapiExclusive, exclusiveActive, hasActiveSignal, signalPath]);

  const dsdPcmFallbackReason = useMemo(() => {
    if (!hasActiveSignal || !isDsdSource || dopActive) return null;
    if (dopSafetyFallback) {
      return '未同时开启独占与 0.0 dB，DSD 已转为 28-bit PCM';
    }
    return 'DSD 已转为 28-bit PCM 输出';
  }, [hasActiveSignal, isDsdSource, dopActive, dopSafetyFallback]);

  const purity = resolvePurityTier({
    signalPath,
    wasapiExclusive,
    bitPerfectMode: bitPerfectEnabled,
    dopActive,
    hasFallbackReason: Boolean(safeFallbackReason || exclusiveHandshakeFallbackReason),
    hasOfflineTargetDevice: Boolean(hasStandbyDevice || isSavedDeviceOffline),
    channelGuardActive,
    sampleRateAdapted: Boolean(sampleRateAdaptationReason),
    channelAdapted: Boolean(channelAdaptationReason),
  });
  const purityMeta = PURITY_META[purity];

  const friendlySavedOfflineName =
    friendlyStandbyDeviceName ||
    formatFriendlyDeviceName(configuredDeviceName) ||
    '已保存的音频设备';

  const decoderSpecLine = useMemo(() => {
    if (!hasTrack) return '待机';
    if (dopActive) return 'DoP v1.1 · 24-bit';
    if (isDsdSource) {
      if (effectiveDsdMode === 'native' && !dopSafetyFallback) {
        return 'DoP v1.1';
      }
      return `DSD → PCM · 28-bit / ${dsdTargetRateText}`;
    }
    const srcFmt = sourceCodec ? sourceCodec.toUpperCase() : 'PCM';
    return srcFmt === 'PCM' ? 'PCM' : `${srcFmt} → PCM`;
  }, [
    hasTrack,
    dopActive,
    isDsdSource,
    effectiveDsdMode,
    dopSafetyFallback,
    dsdTargetRateText,
    sourceCodec,
  ]);

  const channelSpecLine = useMemo(() => {
    const modePart = exclusiveActive ? 'WASAPI 独占' : 'WASAPI 共享';
    if (wasapiExclusive && idleExclusiveReleased) {
      return `${modePart} · 已暂释`;
    }
    const gainPart = bitPerfectActive ? '0.0 dB' : '软件音量';
    return `${modePart} · ${gainPart}`;
  }, [exclusiveActive, wasapiExclusive, idleExclusiveReleased, bitPerfectActive]);

  const outputDeviceSpecLine = useMemo(() => {
    const outputRateText = formatRateLabel(signalPath?.outputSampleRate);
    const parts = [
      outputDeviceName,
      signalPath?.outputFormat && signalPath.outputFormat.trim()
        ? signalPath.outputFormat.trim()
        : null,
      outputRateText,
      signalPath?.outputChannels && signalPath.outputChannels > 0
        ? `${signalPath.outputChannels}ch`
        : null,
    ].filter(Boolean) as string[];
    return parts.join(' · ');
  }, [
    outputDeviceName,
    signalPath?.outputFormat,
    signalPath?.outputSampleRate,
    signalPath?.outputChannels,
  ]);

  const sourceDotClass = hasTrack ? 'bg-emerald-400' : 'bg-[#636978]';
  const decoderDotClass = !hasTrack
    ? 'bg-[#636978]'
    : dopActive
      ? 'bg-emerald-400'
      : isDsdSource && (effectiveDsdMode === 'pcm' || dopSafetyFallback)
        ? 'bg-sky-400'
        : 'bg-emerald-400';
  const modeDotClass = !hasTrack
    ? 'bg-[#636978]'
    : exclusiveActive && bitPerfectActive
      ? 'bg-emerald-400'
      : exclusiveActive
        ? 'bg-sky-400'
        : 'bg-amber-400';
  const hardwareDotClass = !hasTrack
    ? 'bg-[#636978]'
    : safeFallbackReason || exclusiveHandshakeFallbackReason
      ? 'bg-amber-400'
      : purity === 'bitPerfect'
        ? 'bg-emerald-400'
        : exclusiveActive
          ? 'bg-sky-400'
          : 'bg-amber-400';

  const fallbackNotices = useMemo(() => {
    const items: string[] = [];
    if (safeFallbackReason) items.push(safeFallbackReason);
    if (exclusiveHandshakeFallbackReason) items.push(exclusiveHandshakeFallbackReason);
    if (sampleRateAdaptationReason) items.push(sampleRateAdaptationReason);
    if (channelAdaptationReason) items.push(channelAdaptationReason);
    if (dsdPcmFallbackReason) items.push(dsdPcmFallbackReason);
    return items;
  }, [
    safeFallbackReason,
    exclusiveHandshakeFallbackReason,
    sampleRateAdaptationReason,
    channelAdaptationReason,
    dsdPcmFallbackReason,
  ]);

  const handleRefreshDevices = async () => {
    setRefreshingDevices(true);
    try {
      await loadAudioDevices();
    } finally {
      if (mountedRef.current) setRefreshingDevices(false);
    }
  };

  const handleSelectDevice = async (deviceId: string) => {
    setSwitchingDeviceId(deviceId);
    try {
      await setAudioDevice(deviceId);
    } finally {
      if (mountedRef.current) setSwitchingDeviceId(null);
    }
  };

  const handleAdoptSystemDefaultDevice = async () => {
    if (adoptingDefaultDevice) return;
    setAdoptingDefaultDevice(true);
    try {
      await adoptSystemDefaultAudioDevice();
    } finally {
      if (mountedRef.current) setAdoptingDefaultDevice(false);
    }
  };

  const handleToggleExclusive = async () => {
    setTogglingExclusive(true);
    try {
      await setWasapiExclusive(!wasapiExclusive);
    } finally {
      if (mountedRef.current) setTogglingExclusive(false);
    }
  };

  const handleToggleReleaseExclusiveOnPause = async () => {
    if (!wasapiExclusive || togglingIdleRelease) return;
    setTogglingIdleRelease(true);
    try {
      await setReleaseExclusiveOnPause(!releaseExclusiveOnPause);
    } finally {
      if (mountedRef.current) setTogglingIdleRelease(false);
    }
  };

  const handleToggleBitPerfect = async () => {
    setTogglingBitPerfect(true);
    try {
      await setBitPerfectMode(!bitPerfectEnabled);
    } finally {
      if (mountedRef.current) setTogglingBitPerfect(false);
    }
  };

  const handleSelectRamPreloadMaxMb = async (mb: number) => {
    if (switchingRamPreload || mb === ramPreloadMaxMb) return;
    setSwitchingRamPreload(true);
    try {
      await setRamPreloadMaxMb(mb);
    } finally {
      if (mountedRef.current) setSwitchingRamPreload(false);
    }
  };

  const handleSelectDsdMode = async (mode: DsdOutputMode) => {
    if (switchingDsdMode || mode === effectiveDsdMode) return;
    setSwitchingDsdMode(true);
    try {
      await setDsdOutputMode(mode);
    } finally {
      if (mountedRef.current) setSwitchingDsdMode(false);
    }
  };

  const handleEnableBitPerfect = async () => {
    setEnablingBitPerfect(true);
    try {
      if (!wasapiExclusive || (wasapiExclusive && bitPerfectEnabled && purity !== 'bitPerfect')) {
        await setWasapiExclusive(true);
      }
      if (!bitPerfectEnabled || purity !== 'bitPerfect') {
        await setBitPerfectMode(true);
      }
    } finally {
      if (mountedRef.current) setEnablingBitPerfect(false);
    }
  };

  const handleToggleChannelGuard = async () => {
    setTogglingChannelGuard(true);
    try {
      await setChannelGuardEnabled(!channelGuardEnabled);
    } finally {
      if (mountedRef.current) setTogglingChannelGuard(false);
    }
  };

  const handleProbeDacMatrix = async () => {
    setDacMatrixOpen(true);
    await probeDacCapabilities(activeDeviceRaw);
  };

  const supportedRatesSet = useMemo(
    () => new Set(dacCapabilities?.supportedSampleRates ?? []),
    [dacCapabilities],
  );
  const supportedBitsSet = useMemo(
    () => new Set(dacCapabilities?.supportedBitDepths ?? []),
    [dacCapabilities],
  );
  const probedDeviceFriendlyName = useMemo(
    () => formatFriendlyDeviceName(dacCapabilities?.deviceName) || outputDeviceName,
    [dacCapabilities?.deviceName, outputDeviceName],
  );

  const showLanHandoff = Boolean(
    dapDevice && dapDevice.connected && dapDevice.transport === 'lanWifi',
  );

  return (
    <>
      <div className="fixed inset-0 z-30 bg-black/25" onClick={onClose} />
      <div
        ref={popoverRef}
        role="dialog"
        aria-label="信号链路"
        style={{ right: rightOffsetPx }}
        className="fixed bottom-[92px] z-40 w-[384px] max-w-[calc(100vw-16px)] max-h-[calc(100vh-108px)] overflow-y-auto overscroll-contain flex flex-col rounded-xl bg-[#121419]/98 backdrop-blur-xl border border-white/[0.08] shadow-popover"
      >
        {/* Header */}
        <div className="px-4 py-3 border-b border-white/[0.06] bg-[#161920]/60 flex items-center justify-between gap-2 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <h3 className="text-[15px] font-medium text-[#ECEEF2] truncate">
              信号链路
            </h3>
            <span className="inline-flex items-center gap-1.5 text-[11px] font-medium shrink-0">
              <span className={`w-1.5 h-1.5 rounded-full ${purityMeta.dotClass}`} />
              <span className={purityMeta.textClass}>{purityMeta.pillLabel}</span>
            </span>
          </div>

          <div className="flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              onClick={() => void handleRefreshDevices()}
              disabled={refreshingDevices}
              title="刷新输出设备"
              aria-label="刷新输出设备"
              className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors disabled:opacity-50"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 ${refreshingDevices ? 'animate-spin' : ''}`}
              />
            </button>
            <button
              type="button"
              onClick={() => {
                onClose();
                setWorkspace('settings');
              }}
              title="打开音频设置"
              aria-label="打开音频设置"
              className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
            >
              <Settings2 className="w-3.5 h-3.5" />
            </button>
            <button
              type="button"
              onClick={onClose}
              aria-label="关闭信号链路面板"
              className="p-1.5 rounded-md text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {/* Scrollable Body */}
        <div className="flex-1 min-h-0 overflow-y-auto divide-y divide-white/[0.06]">
          {/* Section 1: Minimalist 4-Node Signal Path */}
          <div className="px-4 py-3.5 bg-[#0C0D10]/45">
            {/* Node 1: 音源 */}
            <div className="flex items-stretch gap-3">
              <div className="w-2.5 flex flex-col items-center shrink-0 pt-[7px]">
                <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${sourceDotClass}`} />
                <span className="w-px flex-1 bg-white/[0.08] my-1 min-h-[14px]" />
              </div>
              <div className="min-w-0 flex-1 pb-2.5 flex items-baseline justify-between gap-3">
                <span className="text-[12px] text-[#9BA1AE] shrink-0">音源</span>
                <LiveSourceSpecLine
                  codec={sourceCodec}
                  sampleRate={sourceSampleRate}
                  bitDepth={sourceBitDepth}
                  channels={sourceChannels}
                  fallbackBitrateKbps={sourceBitrateKbps}
                  hasTrack={hasTrack}
                  isOpticalSource={isOpticalSource}
                  isWirelessDapSource={isWirelessDapSource}
                  ramPreloadActive={ramPreloadActive}
                  ramPreloadBytes={ramPreloadBytes}
                />
              </div>
            </div>

            {/* Node 2: 解码 */}
            <div className="flex items-stretch gap-3">
              <div className="w-2.5 flex flex-col items-center shrink-0 pt-[7px]">
                <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${decoderDotClass}`} />
                <span className="w-px flex-1 bg-white/[0.08] my-1 min-h-[14px]" />
              </div>
              <div className="min-w-0 flex-1 pb-2.5 flex items-baseline justify-between gap-3">
                <span className="text-[12px] text-[#9BA1AE] shrink-0">解码</span>
                <span
                  title={decoderSpecLine}
                  className={`text-[12px] font-mono tabular-nums truncate ${
                    hasTrack ? 'text-[#ECEEF2]' : 'text-[#636978]'
                  }`}
                >
                  {decoderSpecLine}
                </span>
              </div>
            </div>

            {/* Node 3: 输出通道 */}
            <div className="flex items-stretch gap-3">
              <div className="w-2.5 flex flex-col items-center shrink-0 pt-[7px]">
                <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${modeDotClass}`} />
                <span className="w-px flex-1 bg-white/[0.08] my-1 min-h-[14px]" />
              </div>
              <div className="min-w-0 flex-1 pb-2.5 flex items-baseline justify-between gap-3">
                <span className="text-[12px] text-[#9BA1AE] shrink-0">输出通道</span>
                <span
                  title={channelSpecLine}
                  className="text-[12px] font-mono tabular-nums text-[#ECEEF2] truncate"
                >
                  {channelSpecLine}
                </span>
              </div>
            </div>

            {/* Node 4: 输出设备 */}
            <div className="flex items-stretch gap-3">
              <div className="w-2.5 flex flex-col items-center shrink-0 pt-[7px]">
                <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${hardwareDotClass}`} />
              </div>
              <div className="min-w-0 flex-1 flex items-baseline justify-between gap-3">
                <span className="text-[12px] text-[#9BA1AE] shrink-0">输出设备</span>
                <span
                  title={outputDeviceSpecLine}
                  className="text-[12px] font-mono tabular-nums text-[#ECEEF2] truncate"
                >
                  {outputDeviceSpecLine}
                </span>
              </div>
            </div>

            {/* Explanation lines ONLY when an actual downgrade, fallback, or offline device occurs */}
            {fallbackNotices.length > 0 && (
              <div className="mt-3 pt-2.5 border-t border-white/[0.06] space-y-1.5">
                {fallbackNotices.map((notice, idx) => (
                  <div
                    key={`${idx}-${notice}`}
                    className="flex items-start justify-between gap-2 text-[12px] text-amber-200/90"
                  >
                    <div className="flex items-start gap-1.5 min-w-0">
                      <AlertTriangle className="w-3.5 h-3.5 text-amber-400 shrink-0 mt-0.5" />
                      <span className="leading-snug break-words">{notice}</span>
                    </div>
                    {idx === 0 && safeFallbackReason && (
                      <button
                        type="button"
                        disabled={adoptingDefaultDevice || switchingDeviceId !== null}
                        onClick={() => void handleAdoptSystemDefaultDevice()}
                        className="text-[11px] font-medium text-[#D4A853] hover:text-[#DFB968] shrink-0 transition-colors disabled:opacity-50"
                      >
                        设为默认
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}

            {hasStandbyDevice && friendlyStandbyDeviceName && (
              <div className="mt-3 pt-2.5 border-t border-white/[0.06] flex items-center justify-between gap-2 text-[12px] text-[#9BA1AE]">
                <span
                  title={`外置设备「${friendlyStandbyDeviceName}」离线，当前使用系统默认输出`}
                  className="truncate min-w-0"
                >
                  外置设备「{friendlyStandbyDeviceName}」离线，暂用系统默认
                </span>
                <button
                  type="button"
                  disabled={adoptingDefaultDevice || switchingDeviceId !== null}
                  onClick={() => void handleAdoptSystemDefaultDevice()}
                  className="text-[11px] font-medium text-[#D4A853] hover:text-[#DFB968] shrink-0 transition-colors disabled:opacity-50"
                >
                  设为默认
                </button>
              </div>
            )}

            {(!wasapiExclusive || !bitPerfectEnabled || !exclusiveActive) && (
              <button
                type="button"
                disabled={enablingBitPerfect}
                onClick={() => void handleEnableBitPerfect()}
                className="mt-3 w-full py-1.5 px-3 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-55"
              >
                {enablingBitPerfect && (
                  <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                )}
                <span>开启源码直通</span>
              </button>
            )}
          </div>

          {/* Section 1.5: Wireless LAN Playback Handoff (when Wi-Fi player connected) */}
          {showLanHandoff && dapDevice && (
            <div className="px-4 py-2.5 bg-[#121419] space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-[12px] font-medium text-[#ECEEF2] shrink-0">
                  <Wifi className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                  <span>播放接力</span>
                </span>
                <span
                  title={dapDevice.name}
                  className="text-[11px] text-[#9BA1AE] truncate min-w-0"
                >
                  {dapDevice.name}
                </span>
              </div>

              <div className="grid grid-cols-2 gap-1.5">
                <button
                  type="button"
                  disabled={!currentTrackId || handoffBusy}
                  onClick={() => void pushHandoffToPlayer(dapDevice.deviceId)}
                  className="px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center justify-center gap-1 transition-colors disabled:opacity-45 disabled:cursor-not-allowed whitespace-nowrap"
                >
                  {handoffBusy ? (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                  ) : (
                    <ArrowUpRight className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                  )}
                  <span className="truncate">推送至播放器续播</span>
                </button>

                <button
                  type="button"
                  disabled={handoffBusy}
                  onClick={() => void pullHandoffFromPlayer(dapDevice.deviceId)}
                  className="px-2 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center justify-center gap-1 transition-colors disabled:opacity-45 disabled:cursor-not-allowed whitespace-nowrap"
                >
                  {handoffBusy ? (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                  ) : (
                    <ArrowDownLeft className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                  )}
                  <span className="truncate">拉取播放器当前播放</span>
                </button>
              </div>
            </div>
          )}

          {/* Section 2: Core Transport Controls */}
          <div className="bg-[#121419] divide-y divide-white/[0.06]">
            {/* WASAPI Exclusive */}
            <div className="px-4 py-2.5 flex items-center justify-between gap-3">
              <div className="min-w-0">
                <p className="text-[13px] font-medium text-[#ECEEF2]">WASAPI 独占模式</p>
                <p className="text-[11px] text-[#636978] mt-0.5 truncate">
                  绕过系统混音器，输出原生采样率
                </p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={wasapiExclusive}
                aria-label="WASAPI 独占模式"
                disabled={togglingExclusive || enablingBitPerfect}
                onClick={() => void handleToggleExclusive()}
                className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 ${
                  wasapiExclusive
                    ? 'bg-[#D4A853] border-[#D4A853]'
                    : 'bg-white/[0.08] border-white/[0.12]'
                }`}
              >
                <span
                  className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                    wasapiExclusive
                      ? 'translate-x-4 bg-[#111215]'
                      : 'translate-x-0.5 bg-[#9BA1AE]'
                  }`}
                />
              </button>
            </div>

            {/* Auto-Release Exclusive Lock on Pause */}
            <div
              className={`px-4 py-2.5 flex items-center justify-between gap-3 ${
                !wasapiExclusive ? 'opacity-60' : ''
              }`}
            >
              <div className="min-w-0">
                <p className="text-[13px] font-medium text-[#ECEEF2]">
                  暂停自动释放独占锁
                </p>
                <p className="text-[11px] text-[#636978] mt-0.5 truncate">
                  暂停满 3 秒释放声卡占用，继续播放自动恢复
                </p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={releaseExclusiveOnPause}
                aria-label="暂停自动释放独占锁"
                disabled={!wasapiExclusive || togglingIdleRelease}
                onClick={() => void handleToggleReleaseExclusiveOnPause()}
                className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-45 disabled:cursor-not-allowed ${
                  wasapiExclusive && releaseExclusiveOnPause
                    ? 'bg-[#D4A853] border-[#D4A853]'
                    : 'bg-white/[0.08] border-white/[0.12]'
                }`}
              >
                <span
                  className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                    releaseExclusiveOnPause
                      ? wasapiExclusive
                        ? 'translate-x-4 bg-[#111215]'
                        : 'translate-x-4 bg-[#9BA1AE]'
                      : 'translate-x-0.5 bg-[#9BA1AE]'
                  }`}
                />
              </button>
            </div>

            {/* 0.0 dB Bit-Perfect */}
            <div className="px-4 py-2.5 flex items-center justify-between gap-3">
              <div className="min-w-0">
                <p className="text-[13px] font-medium text-[#ECEEF2]">
                  0.0 dB 源码直通
                </p>
                <p className="text-[11px] text-[#636978] mt-0.5 truncate">
                  固定满幅输出，禁用软件音量调节
                </p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={bitPerfectEnabled}
                aria-label="0.0 dB 源码直通"
                disabled={togglingBitPerfect || enablingBitPerfect}
                onClick={() => void handleToggleBitPerfect()}
                className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 ${
                  bitPerfectEnabled
                    ? 'bg-emerald-500 border-emerald-500'
                    : 'bg-white/[0.08] border-white/[0.12]'
                }`}
              >
                <span
                  className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                    bitPerfectEnabled
                      ? 'translate-x-4 bg-[#0B120E]'
                      : 'translate-x-0.5 bg-[#9BA1AE]'
                  }`}
                />
              </button>
            </div>

            {/* RAM Preload */}
            <div className="px-4 py-2.5 flex items-center justify-between gap-2.5">
              <div className="min-w-0 flex items-center gap-1.5">
                <p className="text-[13px] font-medium text-[#ECEEF2] truncate">
                  内存播放预载
                </p>
                {switchingRamPreload && (
                  <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                )}
              </div>

              <div
                role="radiogroup"
                aria-label="内存播放预载"
                className="inline-flex items-center p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07] shrink-0"
              >
                {RAM_PRELOAD_OPTIONS.map((opt) => {
                  const active = ramPreloadMaxMb === opt.value;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      disabled={switchingRamPreload}
                      onClick={() => void handleSelectRamPreloadMaxMb(opt.value)}
                      className={`px-2 py-1 rounded-md text-[11px] font-mono tabular-nums font-medium transition-colors disabled:opacity-60 whitespace-nowrap ${
                        active
                          ? 'bg-[#161920] text-[#D4A853]'
                          : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>

            {/* DSD Output Mode */}
            <div className="px-4 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="min-w-0 flex items-center gap-1.5">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">DSD 输出</p>
                  {switchingDsdMode && (
                    <Loader2 className="w-3 h-3 animate-spin text-[#D4A853] shrink-0" />
                  )}
                </div>

                <div
                  role="radiogroup"
                  aria-label="DSD 输出模式"
                  className="inline-flex items-center p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07] shrink-0"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={effectiveDsdMode === 'pcm'}
                    disabled={switchingDsdMode}
                    onClick={() => void handleSelectDsdMode('pcm')}
                    className={`px-2 py-1 rounded-md text-[11px] font-medium transition-colors disabled:opacity-60 whitespace-nowrap ${
                      effectiveDsdMode === 'pcm'
                        ? 'bg-[#161920] text-[#D4A853]'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                    }`}
                  >
                    28-bit PCM
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={effectiveDsdMode === 'native'}
                    disabled={switchingDsdMode}
                    onClick={() => void handleSelectDsdMode('native')}
                    className={`px-2 py-1 rounded-md text-[11px] font-medium transition-colors disabled:opacity-60 whitespace-nowrap ${
                      effectiveDsdMode === 'native'
                        ? 'bg-[#161920] text-[#D4A853]'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                    }`}
                  >
                    DoP 原生
                  </button>
                </div>
              </div>

              {dopSafetyFallback && !dsdPcmFallbackReason && (
                <p className="mt-1.5 text-[11px] text-amber-300/90 leading-snug">
                  需同时开启 WASAPI 独占与 0.0 dB 源码直通，当前以 28-bit PCM 输出
                </p>
              )}
            </div>

            {/* Multichannel Downmix Guard */}
            <div className="px-4 py-2.5 flex items-center justify-between gap-3">
              <div className="min-w-0">
                <p className="text-[13px] font-medium text-[#ECEEF2] truncate">
                  多声道折混保护
                </p>
                <p className="text-[11px] text-[#636978] mt-0.5 truncate">
                  双声道设备独占播放多声道时自动折混为立体声
                </p>
              </div>

              <button
                type="button"
                role="switch"
                aria-checked={channelGuardEnabled}
                aria-label="多声道折混保护"
                disabled={togglingChannelGuard}
                onClick={() => void handleToggleChannelGuard()}
                className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 ${
                  channelGuardEnabled
                    ? 'bg-[#D4A853] border-[#D4A853]'
                    : 'bg-white/[0.08] border-white/[0.12]'
                }`}
              >
                <span
                  className={`inline-block h-3.5 w-3.5 rounded-full transition-transform ${
                    channelGuardEnabled
                      ? 'translate-x-4 bg-[#111215]'
                      : 'translate-x-0.5 bg-[#9BA1AE]'
                  }`}
                />
              </button>
            </div>
          </div>

          {/* Section 2.5: Collapsible Device Sample Rate Capability Matrix */}
          <div className="bg-[#121419]">
            <div className="px-4 py-2.5 flex items-center justify-between gap-2">
              <button
                type="button"
                onClick={() => setDacMatrixOpen((prev) => !prev)}
                aria-expanded={dacMatrixOpen}
                className="flex items-center gap-1.5 min-w-0 text-left text-[12px] font-medium text-[#ECEEF2] hover:text-[#D4A853] transition-colors"
              >
                {dacMatrixOpen ? (
                  <ChevronDown className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                ) : (
                  <ChevronRight className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                )}
                <span className="truncate">设备采样率支持</span>
                {dacCapabilities && (
                  <span className="text-[11px] font-mono tabular-nums text-[#636978] shrink-0">
                    · {dacCapabilities.supportedSampleRates.length} 档
                  </span>
                )}
              </button>

              <button
                type="button"
                disabled={dacCapabilitiesLoading}
                onClick={() => void handleProbeDacMatrix()}
                className="text-[11px] font-medium text-[#D4A853] hover:text-[#DFB968] inline-flex items-center gap-1 shrink-0 transition-colors disabled:opacity-55"
              >
                {dacCapabilitiesLoading && (
                  <Loader2 className="w-3 h-3 animate-spin shrink-0" />
                )}
                <span>{dacCapabilitiesLoading ? '检测中...' : '检测支持规格'}</span>
              </button>
            </div>

            {dacMatrixOpen && (
              <div className="px-4 pb-3 pt-0.5">
                {dacCapabilitiesLoading ? (
                  <div className="py-2 flex items-center gap-2 text-[12px] text-[#9BA1AE]">
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                    <span>正在检测设备支持的采样率与位深...</span>
                  </div>
                ) : dacCapabilities ? (
                  <div className="rounded-lg bg-[#0C0D10] px-3 py-2.5 space-y-2">
                    <div className="flex items-center justify-between gap-2 text-[11px]">
                      <span
                        title={probedDeviceFriendlyName}
                        className="text-[#9BA1AE] truncate min-w-0"
                      >
                        {probedDeviceFriendlyName}
                      </span>
                      <span
                        className={`font-mono shrink-0 ${
                          dacCapabilities.exclusiveSupported
                            ? 'text-emerald-300'
                            : 'text-amber-300'
                        }`}
                      >
                        {dacCapabilities.exclusiveSupported ? '支持独占' : '仅共享模式'}
                      </span>
                    </div>

                    <div className="grid grid-cols-5 gap-1">
                      {DAC_PROBE_RATES.map((rate) => {
                        const supported = supportedRatesSet.has(rate.hz);
                        return (
                          <span
                            key={rate.hz}
                            title={`${rate.hz.toLocaleString()} Hz · ${supported ? '支持' : '不支持'}`}
                            className={`py-1 rounded text-center text-[11px] font-mono tabular-nums ${
                              supported
                                ? rate.ultraHigh
                                  ? 'bg-[#161920] text-[#D4A853]'
                                  : 'bg-[#161920] text-emerald-300'
                                : 'text-[#636978]/50'
                            }`}
                          >
                            {rate.label}
                          </span>
                        );
                      })}
                    </div>

                    <div className="pt-1.5 border-t border-white/[0.06] flex items-center justify-between gap-2 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                      <span>
                        {DAC_PROBE_BIT_DEPTHS.filter((b) => supportedBitsSet.has(b))
                          .map((b) => `${b}-bit`)
                          .join(' / ') || 'PCM'}
                        {dacCapabilities.dop64Supported ? ' · DoP64' : ''}
                        {dacCapabilities.dop128Supported ? ' · DoP128' : ''}
                      </span>
                      <span className="text-[#636978]">
                        {dacCapabilities.maxChannels || 2}ch
                      </span>
                    </div>
                  </div>
                ) : (
                  <p className="text-[11px] text-[#636978] leading-snug">
                    点击「检测支持规格」查看当前设备支持的采样率、位深与 DoP 能力。
                  </p>
                )}
              </div>
            )}
          </div>

          {/* Section 3: Output Device Selector */}
          <div className="bg-[#121419] py-1.5">
            <div className="px-4 py-1.5 flex items-center justify-between gap-2">
              <span className="text-[11px] font-medium text-[#636978]">
                输出设备
              </span>
              <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                {refreshingDevices && deviceOptions.length === 0
                  ? '扫描中...'
                  : `${deviceOptions.length} 台设备`}
              </span>
            </div>

            {isSavedDeviceOffline && !hasStandbyDevice && !safeFallbackReason && (
              <div className="mx-4 mb-1.5 px-2.5 py-1.5 rounded-lg bg-[#0C0D10] flex items-center justify-between gap-2 text-[11px] text-[#9BA1AE]">
                <span
                  title={`已绑定设备「${friendlySavedOfflineName}」当前离线`}
                  className="truncate"
                >
                  「{friendlySavedOfflineName}」当前离线
                </span>
                <button
                  type="button"
                  disabled={adoptingDefaultDevice || switchingDeviceId !== null}
                  onClick={() => void handleAdoptSystemDefaultDevice()}
                  className="text-[#D4A853] hover:text-[#DFB968] font-medium shrink-0 transition-colors disabled:opacity-50"
                >
                  设为默认
                </button>
              </div>
            )}

            <div className="divide-y divide-white/[0.06]">
              {/* Follow System Default */}
              <button
                type="button"
                onClick={() => void handleSelectDevice('auto')}
                disabled={switchingDeviceId !== null}
                className={`w-full px-4 py-2 flex items-center justify-between gap-2.5 text-left transition-colors ${
                  configuredDeviceId === 'auto'
                    ? 'bg-[#161920] text-[#D4A853]'
                    : 'text-[#ECEEF2] hover:bg-[#161920]/60'
                }`}
              >
                <div className="min-w-0 flex-1">
                  <p title="跟随系统默认" className="text-[13px] font-medium truncate">
                    跟随系统默认
                  </p>
                  <p
                    title={
                      defaultSystemDeviceName
                        ? `当前默认：${defaultSystemDeviceName}`
                        : '输出至系统默认音频设备'
                    }
                    className="text-[11px] text-[#636978] truncate mt-0.5"
                  >
                    {defaultSystemDeviceName
                      ? `当前默认：${defaultSystemDeviceName}`
                      : '输出至系统默认音频设备'}
                  </p>
                </div>
                {switchingDeviceId === 'auto' ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                ) : configuredDeviceId === 'auto' ? (
                  <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                ) : null}
              </button>

              {deviceOptions.length === 0 ? (
                <div className="px-4 py-4 text-center text-[12px] text-[#636978]">
                  {refreshingDevices
                    ? '正在扫描音频输出设备...'
                    : '未检测到其他独立输出设备'}
                </div>
              ) : (
                deviceOptions.map((dev) => {
                  const isSelected = configuredDeviceId === dev.id;
                  const isSwitching = switchingDeviceId === dev.id;
                  const displayName =
                    formatFriendlyDeviceName(dev.name) ||
                    (dev.isUsbDac
                      ? '外置 USB DAC'
                      : dev.isDefault
                        ? '系统默认设备'
                        : 'WASAPI 输出设备');
                  const metaTags = [
                    dev.isUsbDac ? 'USB DAC' : null,
                    dev.isDefault ? '系统默认' : null,
                  ].filter(Boolean) as string[];

                  return (
                    <button
                      key={dev.id}
                      type="button"
                      onClick={() => void handleSelectDevice(dev.id)}
                      disabled={switchingDeviceId !== null}
                      className={`w-full px-4 py-2 flex items-center justify-between gap-2.5 text-left transition-colors ${
                        isSelected
                          ? 'bg-[#161920] text-[#D4A853]'
                          : 'text-[#ECEEF2] hover:bg-[#161920]/60'
                      }`}
                    >
                      <div className="min-w-0 flex-1">
                        <p
                          title={displayName}
                          className="text-[13px] font-medium truncate"
                        >
                          {displayName}
                        </p>
                        {metaTags.length > 0 && (
                          <p className="text-[11px] font-mono text-[#636978] truncate mt-0.5">
                            {metaTags.join(' · ')}
                          </p>
                        )}
                      </div>
                      {isSwitching ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                      ) : isSelected ? (
                        <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                      ) : null}
                    </button>
                  );
                })
              )}
            </div>
          </div>
        </div>
      </div>
    </>
  );
};

export const UnifiedAudioOutputPopover: React.FC<UnifiedAudioOutputPopoverProps> = ({
  open,
  onClose,
}) => {
  if (!open) return null;
  return <UnifiedAudioOutputPopoverContent onClose={onClose} />;
};
