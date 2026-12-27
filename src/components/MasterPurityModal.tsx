import React, { useEffect, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  FileAudio,
  FileText,
  FolderOpen,
  GitCompare,
  Info,
  Loader2,
  RefreshCw,
  Save,
  X,
} from 'lucide-react';
import type {
  AlbumDrReport,
  AlbumDrTrackEntry,
  AlbumIntegrityReport,
  RipLogItem,
  TrackIntegrityEntry,
} from '../types/ipc';
import { formatBytes, formatDuration, parseIpcError, tauriApi } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import { formatRateLabel } from '../utils/audioFormat';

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

function extractParentFolder(filePath?: string | null): string | null {
  if (!filePath) return null;
  const trimmed = filePath.trim();
  if (!trimmed) return null;
  const lastSep = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'));
  return lastSep > 0 ? trimmed.slice(0, lastSep) : trimmed;
}

type VerdictTone = 'emerald' | 'amber' | 'slate' | 'rose';

interface VerdictVisual {
  tone: VerdictTone;
  containerClass: string;
  iconClass: string;
  fallbackLabel: string;
}

interface UltrasonicSpectrumView {
  binsDbfs: number[];
  maxFreqHz: number;
  nyquistHz: number;
  cutoffFreqHz: number | null;
  audibleBandMeanDbfs: number;
  ultrasonicBandMeanDbfs: number | null;
  verdict: string;
  verdictLabel: string;
}

interface SpectrumVerdictVisual {
  pillClass: string;
  ultrasonicValueClass: string;
  fallbackLabel: string;
}

interface FreqTick {
  freqHz: number;
  label: string;
  anchor: 'start' | 'middle' | 'end';
}

const SPECTRUM_SVG_WIDTH = 480;
const SPECTRUM_SVG_HEIGHT = 112;
const SPECTRUM_PLOT_LEFT = 36;
const SPECTRUM_PLOT_RIGHT = 470;
const SPECTRUM_PLOT_TOP = 10;
const SPECTRUM_PLOT_BOTTOM = 94;
const SPECTRUM_PLOT_WIDTH = SPECTRUM_PLOT_RIGHT - SPECTRUM_PLOT_LEFT;
const SPECTRUM_PLOT_HEIGHT = SPECTRUM_PLOT_BOTTOM - SPECTRUM_PLOT_TOP;
const SPECTRUM_MIN_DB = -110;
const SPECTRUM_MAX_DB = 0;
const SPECTRUM_GUIDE_LEVELS = [-30, -60, -90] as const;
const RED_BOOK_NYQUIST_HZ = 22_050;

function spectrumDbToY(db: number): number {
  const safeDb = Number.isFinite(db) ? db : SPECTRUM_MIN_DB;
  const clamped = Math.max(SPECTRUM_MIN_DB, Math.min(SPECTRUM_MAX_DB, safeDb));
  const norm = (clamped - SPECTRUM_MIN_DB) / (SPECTRUM_MAX_DB - SPECTRUM_MIN_DB);
  return SPECTRUM_PLOT_BOTTOM - norm * SPECTRUM_PLOT_HEIGHT;
}

function buildFreqTicks(maxFreqHz: number): FreqTick[] {
  const safeMax = maxFreqHz > 0 ? maxFreqHz : RED_BOOK_NYQUIST_HZ;
  const ticks: FreqTick[] = [{ freqHz: 0, label: '0 kHz', anchor: 'start' }];
  const candidates = [11_000, 22_000, 36_000];

  for (const freqHz of candidates) {
    const ratio = freqHz / safeMax;
    if (ratio >= 0.14 && ratio <= 0.86) {
      ticks.push({
        freqHz,
        label: `${Math.round(freqHz / 1000)} kHz`,
        anchor: 'middle',
      });
    }
  }

  ticks.push({
    freqHz: safeMax,
    label: `${(safeMax / 1000).toFixed(0)} kHz`,
    anchor: 'end',
  });
  return ticks;
}

function resolveSpectrumVerdictVisual(verdict: string): SpectrumVerdictVisual {
  switch (verdict) {
    case 'nativeHiRes':
      return {
        pillClass: 'bg-emerald-500/10 border-emerald-500/30 text-emerald-300',
        ultrasonicValueClass: 'text-emerald-300',
        fallbackLabel: '高解析频谱',
      };
    case 'dsdNative1Bit':
      return {
        pillClass: 'bg-emerald-500/10 border-emerald-500/30 text-emerald-300',
        ultrasonicValueClass: 'text-emerald-300',
        fallbackLabel: '1-bit DSD 原生位流',
      };
    case 'suspectedUpsample':
      return {
        pillClass: 'bg-amber-500/10 border-amber-500/30 text-amber-300',
        ultrasonicValueClass: 'text-amber-300',
        fallbackLabel: '高频截断（疑似升频）',
      };
    case 'lossyTranscode':
      return {
        pillClass: 'bg-amber-500/10 border-amber-500/30 text-amber-300',
        ultrasonicValueClass: 'text-amber-300',
        fallbackLabel: '高频截断（疑似有损转码）',
      };
    case 'redBook44k':
      return {
        pillClass: 'bg-slate-500/10 border-slate-400/25 text-slate-300',
        ultrasonicValueClass: 'text-[#9BA1AE]',
        fallbackLabel: '44.1 kHz 标准带宽',
      };
    default:
      return {
        pillClass: 'bg-slate-500/10 border-slate-400/25 text-slate-300',
        ultrasonicValueClass: 'text-[#ECEEF2]',
        fallbackLabel: '频谱分布',
      };
  }
}

const UltrasonicSpectrumCard: React.FC<{
  spectrum: UltrasonicSpectrumView;
  isDsdOverride?: boolean;
}> = ({ spectrum, isDsdOverride }) => {
  const verdictVisual = resolveSpectrumVerdictVisual(spectrum.verdict);
  const verdictLabel =
    (spectrum.verdictLabel && spectrum.verdictLabel.trim()) || verdictVisual.fallbackLabel;

  const bins = Array.isArray(spectrum.binsDbfs) ? spectrum.binsDbfs : [];
  const hasBins = bins.length > 0;
  const isDsd = Boolean(isDsdOverride) || spectrum.verdict === 'dsdNative1Bit';

  const safeMaxFreqHz =
    Number.isFinite(spectrum.maxFreqHz) && spectrum.maxFreqHz > 0
      ? spectrum.maxFreqHz
      : Number.isFinite(spectrum.nyquistHz) && spectrum.nyquistHz > 0
        ? Math.min(spectrum.nyquistHz, 48_000)
        : RED_BOOK_NYQUIST_HZ;

  const freqToX = (freqHz: number): number => {
    const ratio = Math.max(0, Math.min(1, freqHz / safeMaxFreqHz));
    return SPECTRUM_PLOT_LEFT + ratio * SPECTRUM_PLOT_WIDTH;
  };

  const cutoffDisplay =
    spectrum.cutoffFreqHz != null &&
    Number.isFinite(spectrum.cutoffFreqHz) &&
    spectrum.cutoffFreqHz > 0
      ? `${(spectrum.cutoffFreqHz / 1000).toFixed(1)} kHz`
      : isDsd
        ? '1-bit DSD'
        : '—';

  const hasAudibleMean =
    Number.isFinite(spectrum.audibleBandMeanDbfs) &&
    !(isDsd && !hasBins && spectrum.audibleBandMeanDbfs === 0);
  const audibleMeanDisplay = hasAudibleMean
    ? `${spectrum.audibleBandMeanDbfs.toFixed(1)} dBFS`
    : '—';

  const ultrasonicMeanValue =
    spectrum.ultrasonicBandMeanDbfs != null &&
    Number.isFinite(spectrum.ultrasonicBandMeanDbfs)
      ? spectrum.ultrasonicBandMeanDbfs
      : null;
  const ultrasonicMeanDisplay = isDsd
    ? ultrasonicMeanValue != null
      ? `${ultrasonicMeanValue.toFixed(1)} dBFS · 1-bit DSD`
      : '1-bit DSD 原生'
    : ultrasonicMeanValue != null
      ? `${ultrasonicMeanValue.toFixed(1)} dBFS`
      : '—';
  const ultrasonicMeanClass = isDsd
    ? 'text-emerald-300 font-mono tabular-nums font-medium'
    : ultrasonicMeanValue != null
      ? verdictVisual.ultrasonicValueClass
      : 'text-[#636978]';

  const showRedBookLine = safeMaxFreqHz > 24_000;
  const redBookX = freqToX(RED_BOOK_NYQUIST_HZ);
  const freqTicks = buildFreqTicks(safeMaxFreqHz);

  const slotWidth = hasBins ? SPECTRUM_PLOT_WIDTH / bins.length : 0;
  const barGap = Math.min(2, slotWidth * 0.25);
  const barWidth = Math.max(1.5, slotWidth - barGap);

  return (
    <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] p-3.5 space-y-2.5">
      {/* Header Row */}
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <span className="text-[12px] font-medium text-[#ECEEF2] shrink-0">
            频谱分布
          </span>
          <span
            title={verdictLabel}
            className={`px-2 py-0.5 rounded border text-[11px] font-medium tabular-nums leading-tight shrink-0 ${verdictVisual.pillClass}`}
          >
            {verdictLabel}
          </span>
        </div>

        <div className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
          <span>截断频率 </span>
          <span className="text-[#ECEEF2] font-medium">{cutoffDisplay}</span>
        </div>
      </div>

      {/* Inline Responsive Spectrum Chart */}
      {hasBins ? (
        <div className="rounded-md bg-[#121419] px-1.5 py-1">
          <svg
            viewBox={`0 0 ${SPECTRUM_SVG_WIDTH} ${SPECTRUM_SVG_HEIGHT}`}
            className="w-full h-[112px] block"
            role="img"
            aria-label="频谱分布图"
          >
            {/* Horizontal dBFS Guide Lines */}
            {SPECTRUM_GUIDE_LEVELS.map((level) => {
              const y = spectrumDbToY(level);
              return (
                <g key={level}>
                  <line
                    x1={SPECTRUM_PLOT_LEFT}
                    y1={y}
                    x2={SPECTRUM_PLOT_RIGHT}
                    y2={y}
                    stroke="rgba(255,255,255,0.06)"
                    strokeWidth={1}
                  />
                  <text
                    x={SPECTRUM_PLOT_LEFT - 5}
                    y={y + 2.8}
                    textAnchor="end"
                    fill="#636978"
                    fontSize={8}
                    className="font-mono tabular-nums select-none"
                  >
                    {level} dB
                  </text>
                </g>
              );
            })}

            {/* Baseline Axis */}
            <line
              x1={SPECTRUM_PLOT_LEFT}
              y1={SPECTRUM_PLOT_BOTTOM}
              x2={SPECTRUM_PLOT_RIGHT}
              y2={SPECTRUM_PLOT_BOTTOM}
              stroke="rgba(255,255,255,0.12)"
              strokeWidth={1}
            />

            {/* Vertical Spectrum Bars */}
            {bins.map((rawDb, index) => {
              const safeDb = Number.isFinite(rawDb) ? rawDb : SPECTRUM_MIN_DB;
              const binCenterFreqHz = ((index + 0.5) / bins.length) * safeMaxFreqHz;
              const isUltrasonic = binCenterFreqHz > RED_BOOK_NYQUIST_HZ;
              const barFill = !isUltrasonic
                ? '#D4A853'
                : spectrum.verdict === 'nativeHiRes' || spectrum.verdict === 'dsdNative1Bit'
                  ? '#34D399'
                  : spectrum.verdict === 'suspectedUpsample' ||
                      spectrum.verdict === 'lossyTranscode'
                    ? '#F59E0B'
                    : '#94A3B8';
              const barOpacity = !isUltrasonic ? 0.82 : 0.85;

              const y = spectrumDbToY(safeDb);
              const barHeight = Math.max(1, SPECTRUM_PLOT_BOTTOM - y);
              const barY = SPECTRUM_PLOT_BOTTOM - barHeight;
              const barX = SPECTRUM_PLOT_LEFT + index * slotWidth + barGap / 2;

              return (
                <rect
                  key={index}
                  x={barX}
                  y={barY}
                  width={barWidth}
                  height={barHeight}
                  rx={1}
                  fill={barFill}
                  fillOpacity={barOpacity}
                >
                  <title>{`${(binCenterFreqHz / 1000).toFixed(1)} kHz: ${safeDb.toFixed(1)} dBFS`}</title>
                </rect>
              );
            })}

            {/* 22.05 kHz Red Book CD Nyquist Reference Line */}
            {showRedBookLine && (
              <g>
                <line
                  x1={redBookX}
                  y1={SPECTRUM_PLOT_TOP}
                  x2={redBookX}
                  y2={SPECTRUM_PLOT_BOTTOM}
                  stroke="rgba(255,255,255,0.28)"
                  strokeWidth={1}
                  strokeDasharray="3 3"
                />
                <rect
                  x={redBookX + 2.5}
                  y={SPECTRUM_PLOT_TOP - 1}
                  width={31}
                  height={11}
                  rx={2}
                  fill="#0C0D10"
                  fillOpacity={0.82}
                />
                <text
                  x={redBookX + 4.5}
                  y={SPECTRUM_PLOT_TOP + 7}
                  textAnchor="start"
                  fill="rgba(236,238,242,0.75)"
                  fontSize={8}
                  className="font-mono tabular-nums select-none"
                >
                  22.05k
                </text>
              </g>
            )}

            {/* Bottom X-Axis Frequency Ticks */}
            {freqTicks.map((tick) => {
              const x = freqToX(tick.freqHz);
              return (
                <g key={`${tick.freqHz}-${tick.anchor}`}>
                  <line
                    x1={x}
                    y1={SPECTRUM_PLOT_BOTTOM}
                    x2={x}
                    y2={SPECTRUM_PLOT_BOTTOM + 3}
                    stroke="rgba(255,255,255,0.16)"
                    strokeWidth={1}
                  />
                  <text
                    x={x}
                    y={SPECTRUM_PLOT_BOTTOM + 13}
                    textAnchor={tick.anchor}
                    fill="#9BA1AE"
                    fontSize={9}
                    className="font-mono tabular-nums select-none"
                  >
                    {tick.label}
                  </text>
                </g>
              );
            })}
          </svg>
        </div>
      ) : isDsd ? (
        <div className="rounded-md bg-[#121419] px-3 py-2 text-[12px] text-[#9BA1AE] leading-relaxed">
          1-bit DSD 原生位流
        </div>
      ) : null}

      {/* Compact 2-Column Footer Row */}
      <div className="pt-2 border-t border-white/[0.06] grid grid-cols-1 sm:grid-cols-2 gap-1.5 text-[11px] font-mono tabular-nums">
        <div className="flex items-center justify-between sm:justify-start sm:gap-1.5 min-w-0">
          <span className="font-sans text-[#9BA1AE] shrink-0">1–18 kHz 均值</span>
          <span className={hasAudibleMean ? 'text-[#ECEEF2]' : 'text-[#636978]'}>
            {audibleMeanDisplay}
          </span>
        </div>
        <div className="flex items-center justify-between sm:justify-end sm:gap-1.5 min-w-0">
          <span className="font-sans text-[#9BA1AE] shrink-0">&gt;23 kHz 均值</span>
          <span className={ultrasonicMeanClass}>{ultrasonicMeanDisplay}</span>
        </div>
      </div>
    </div>
  );
};

function extractFileBasename(filePath?: string | null): string | null {
  if (!filePath) return null;
  const trimmed = filePath.trim();
  if (!trimmed) return null;
  const segments = trimmed.split(/[\\/]+/).filter(Boolean);
  return segments.length > 0 ? segments[segments.length - 1] : trimmed;
}

function resolveVerdictVisual(verdict: string): VerdictVisual {
  switch (verdict) {
    case 'trueMaster':
      return {
        tone: 'emerald',
        containerClass: 'bg-emerald-500/10 border-emerald-500/25 text-emerald-200',
        iconClass: 'text-emerald-400',
        fallbackLabel: '高解析无损音源',
      };
    case 'dsd1Bit':
      return {
        tone: 'emerald',
        containerClass: 'bg-emerald-500/10 border-emerald-500/25 text-emerald-200',
        iconClass: 'text-emerald-400',
        fallbackLabel: '1-bit DSD 原生位流',
      };
    case 'standardLossless':
      return {
        tone: 'emerald',
        containerClass: 'bg-emerald-500/10 border-emerald-500/25 text-emerald-200',
        iconClass: 'text-emerald-400',
        fallbackLabel: '标准无损音源',
      };
    case 'paddedContainer':
      return {
        tone: 'amber',
        containerClass: 'bg-amber-500/10 border-amber-500/30 text-amber-200',
        iconClass: 'text-amber-400',
        fallbackLabel: '低位补零封装',
      };
    case 'lossy':
      return {
        tone: 'slate',
        containerClass: 'bg-slate-500/10 border-slate-400/25 text-slate-200',
        iconClass: 'text-slate-400',
        fallbackLabel: '有损压缩音频',
      };
    case 'corrupted':
      return {
        tone: 'rose',
        containerClass: 'bg-rose-500/10 border-rose-500/30 text-rose-200',
        iconClass: 'text-rose-400',
        fallbackLabel: '音频流异常或已损坏',
      };
    default:
      return {
        tone: 'slate',
        containerClass: 'bg-slate-500/10 border-slate-400/25 text-slate-200',
        iconClass: 'text-slate-400',
        fallbackLabel: '检测完成',
      };
  }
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

function looksLikeAudioFilePath(path?: string | null): boolean {
  if (!path) return false;
  return /\.(?:flac|wav|dsf|dff|ape|alac|m4a|aiff|aif|wv|mp3|ogg|opus)$/i.test(path.trim());
}

function resolveAlbumDrTextClass(dr: number | null | undefined): string {
  if (dr == null || !Number.isFinite(dr)) return 'text-[#636978]';
  if (dr >= 12) return 'text-emerald-400';
  if (dr >= 8) return 'text-[#D4A853]';
  return 'text-rose-400';
}

function isDsdAlbumTrack(track: AlbumDrTrackEntry): boolean {
  const fmt = (track.format || '').trim().toUpperCase();
  return (
    fmt.includes('DSD') ||
    fmt === 'DSF' ||
    fmt === 'DFF' ||
    track.sampleRate >= 2_800_000
  );
}

function resolveIntegrityStatusVisual(status: string): {
  textClass: string;
  fallbackLabel: string;
  failed: boolean;
} {
  switch (status) {
    case 'md5Matched':
      return {
        textClass: 'text-emerald-300',
        fallbackLabel: 'MD5 校验一致',
        failed: false,
      };
    case 'containerVerified':
      return {
        textClass: 'text-emerald-300',
        fallbackLabel: '流解码完整',
        failed: false,
      };
    case 'decodedNoEmbeddedMd5':
      return {
        textClass: 'text-sky-300',
        fallbackLabel: '无内嵌 MD5 · 解码完整',
        failed: false,
      };
    case 'corrupted':
      return {
        textClass: 'text-rose-400',
        fallbackLabel: '帧损坏或校验不匹配',
        failed: true,
      };
    default:
      return {
        textClass: 'text-[#9BA1AE]',
        fallbackLabel: '已校验',
        failed: false,
      };
  }
}

function formatTrackMd5FramesTooltip(track: TrackIntegrityEntry): string {
  const parts: string[] = [];
  if (track.computedMd5) parts.push(`实测 PCM MD5: ${track.computedMd5}`);
  if (track.embeddedMd5) parts.push(`内嵌 STREAMINFO MD5: ${track.embeddedMd5}`);
  if (track.decodedFrames > 0 || track.expectedFrames > 0) {
    const frames =
      track.expectedFrames > 0
        ? `${track.decodedFrames.toLocaleString()} / ${track.expectedFrames.toLocaleString()} 帧`
        : `${track.decodedFrames.toLocaleString()} 帧`;
    parts.push(`解码帧数: ${frames}`);
  }
  if (track.detail) parts.push(track.detail);
  return parts.join('\n');
}

let pendingIntegrityCancel: Promise<unknown> | null = null;

function cancelIntegrityVerifySerialized(): void {
  const promise = tauriApi
    .libraryCancelIntegrityVerify()
    .catch(() => {})
    .finally(() => {
      if (pendingIntegrityCancel === promise) {
        pendingIntegrityCancel = null;
      }
    });
  pendingIntegrityCancel = promise;
}

const MasterPurityModalContent: React.FC = () => {
  const purityModalTab = useAppStore((s) => s.purityModalTab);
  const purityAlbumId = useAppStore((s) => s.purityAlbumId);
  const purityTargetPath = useAppStore((s) => s.purityTargetPath);
  const purityLoading = useAppStore((s) => s.purityLoading);
  const purityReport = useAppStore((s) => s.purityReport);
  const purityError = useAppStore((s) => s.purityError);
  const purityTrackTitle = useAppStore((s) => s.purityTrackTitle);
  const integrityProgress = useAppStore((s) => s.integrityProgress);
  const setPurityModalTab = useAppStore((s) => s.setPurityModalTab);
  const closePurityModal = useAppStore((s) => s.closePurityModal);
  const openEditionDiffModal = useAppStore((s) => s.openEditionDiffModal);
  const inspectTrackPurity = useAppStore((s) => s.inspectTrackPurity);
  const updateLocalAlbumOfficialDr = useAppStore((s) => s.updateLocalAlbumOfficialDr);
  const pushToast = useAppStore((s) => s.pushToast);
  const currentTrackFilePath = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.filePath ?? null),
  );
  const currentTrackTitle = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.title ?? null),
  );

  const modalRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const drCopyTimerRef = useRef<number | null>(null);

  const [ripLogs, setRipLogs] = useState<RipLogItem[]>([]);
  const [ripLogsLoading, setRipLogsLoading] = useState(false);
  const [ripLogsError, setRipLogsError] = useState<string | null>(null);
  const [ripLogsLoadedPath, setRipLogsLoadedPath] = useState<string | null>(null);
  const [ripLogsReloadTick, setRipLogsReloadTick] = useState(0);
  const [selectedLogIndex, setSelectedLogIndex] = useState(0);
  const [copiedLog, setCopiedLog] = useState(false);

  const [albumDrReport, setAlbumDrReport] = useState<AlbumDrReport | null>(null);
  const [albumDrLoading, setAlbumDrLoading] = useState(false);
  const [albumDrError, setAlbumDrError] = useState<string | null>(null);
  const [albumDrLoadedKey, setAlbumDrLoadedKey] = useState<string | null>(null);
  const [albumDrReloadTick, setAlbumDrReloadTick] = useState(0);
  const [copiedDrReport, setCopiedDrReport] = useState(false);
  const [savingDrReport, setSavingDrReport] = useState(false);

  const [integrityReport, setIntegrityReport] = useState<AlbumIntegrityReport | null>(null);
  const [integrityLoading, setIntegrityLoading] = useState(false);
  const [integrityError, setIntegrityError] = useState<string | null>(null);
  const [integrityLoadedKey, setIntegrityLoadedKey] = useState<string | null>(null);
  const [integrityReloadTick, setIntegrityReloadTick] = useState(0);
  const [integrityCancelling, setIntegrityCancelling] = useState(false);

  const integrityRunningRef = useRef(false);
  integrityRunningRef.current = integrityLoading;

  const showAlbumDrTab = Boolean(purityAlbumId) || purityModalTab === 'albumDr';
  const showIntegrityTab = Boolean(purityAlbumId) || purityModalTab === 'integrity';

  const resolvedRipTargetPath =
    (purityTargetPath && purityTargetPath.trim()) ||
    (purityReport?.filePath && purityReport.filePath.trim()) ||
    (albumDrReport?.folderPath && albumDrReport.folderPath.trim()) ||
    (integrityReport?.folderPath && integrityReport.folderPath.trim()) ||
    null;

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      if (drCopyTimerRef.current !== null) {
        window.clearTimeout(drCopyTimerRef.current);
      }
      if (integrityRunningRef.current) {
        integrityRunningRef.current = false;
        cancelIntegrityVerifySerialized();
      }
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        closePurityModal();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [closePurityModal]);

  useEffect(() => {
    if (purityModalTab !== 'riplog') return;
    if (!resolvedRipTargetPath) {
      setRipLogs([]);
      setRipLogsLoading(false);
      setRipLogsError(null);
      setRipLogsLoadedPath(null);
      return;
    }
    const cacheKey = `${resolvedRipTargetPath}::${ripLogsReloadTick}`;
    if (ripLogsLoadedPath === cacheKey) return;

    let cancelled = false;
    setRipLogsLoading(true);
    setRipLogsError(null);
    setSelectedLogIndex(0);
    setCopiedLog(false);

    void tauriApi
      .libraryReadRipLogs(resolvedRipTargetPath)
      .then((items) => {
        if (cancelled) return;
        setRipLogs(Array.isArray(items) ? items : []);
        setRipLogsLoading(false);
        setRipLogsError(null);
        setRipLogsLoadedPath(cacheKey);
      })
      .catch((err) => {
        if (cancelled) return;
        setRipLogs([]);
        setRipLogsLoading(false);
        setRipLogsError(parseIpcError(err).message);
      });

    return () => {
      cancelled = true;
    };
  }, [purityModalTab, resolvedRipTargetPath, ripLogsLoadedPath, ripLogsReloadTick]);

  useEffect(() => {
    if (purityModalTab !== 'albumDr') return;
    if (!purityAlbumId) {
      setAlbumDrReport(null);
      setAlbumDrLoading(false);
      setAlbumDrError(null);
      setAlbumDrLoadedKey(null);
      return;
    }
    const cacheKey = `${purityAlbumId}::${albumDrReloadTick}`;
    if (albumDrLoadedKey === cacheKey) return;

    let cancelled = false;
    setAlbumDrLoading(true);
    setAlbumDrError(null);
    setCopiedDrReport(false);

    void tauriApi
      .libraryMeasureAlbumDr(purityAlbumId)
      .then((report) => {
        if (cancelled) return;
        setAlbumDrReport(report);
        setAlbumDrLoading(false);
        setAlbumDrError(null);
        setAlbumDrLoadedKey(cacheKey);
        if (report.officialDr != null) {
          updateLocalAlbumOfficialDr(purityAlbumId, report.officialDr);
        }
      })
      .catch((err) => {
        if (cancelled) return;
        setAlbumDrReport(null);
        setAlbumDrLoading(false);
        setAlbumDrError(parseIpcError(err).message);
      });

    return () => {
      cancelled = true;
    };
  }, [
    purityModalTab,
    purityAlbumId,
    albumDrLoadedKey,
    albumDrReloadTick,
    updateLocalAlbumOfficialDr,
  ]);

  useEffect(() => {
    if (purityModalTab !== 'integrity') {
      setIntegrityLoading(false);
      setIntegrityCancelling(false);
      return;
    }
    if (!purityAlbumId) {
      setIntegrityReport(null);
      setIntegrityLoading(false);
      setIntegrityError(null);
      setIntegrityLoadedKey(null);
      setIntegrityCancelling(false);
      return;
    }
    const cacheKey = `${purityAlbumId}::${integrityReloadTick}`;
    if (integrityLoadedKey === cacheKey) return;

    let cancelled = false;
    integrityRunningRef.current = true;
    setIntegrityLoading(true);
    setIntegrityError(null);
    setIntegrityCancelling(false);

    const run = async () => {
      const pendingCancel = pendingIntegrityCancel;
      if (pendingCancel) {
        await pendingCancel;
      }
      if (cancelled) return;
      const report = await tauriApi.libraryVerifyAlbumIntegrity(purityAlbumId);
      if (cancelled) return;
      integrityRunningRef.current = false;
      setIntegrityReport(report);
      setIntegrityLoading(false);
      setIntegrityError(null);
      setIntegrityLoadedKey(cacheKey);
      setIntegrityCancelling(false);
    };

    void run().catch((err) => {
      if (cancelled) return;
      integrityRunningRef.current = false;
      setIntegrityReport(null);
      setIntegrityLoading(false);
      setIntegrityError(parseIpcError(err).message);
      setIntegrityCancelling(false);
    });

    return () => {
      cancelled = true;
      if (integrityRunningRef.current) {
        integrityRunningRef.current = false;
        cancelIntegrityVerifySerialized();
      }
    };
  }, [purityModalTab, purityAlbumId, integrityLoadedKey, integrityReloadTick]);

  const subtitle =
    (purityTrackTitle && purityTrackTitle.trim()) ||
    (albumDrReport?.albumTitle && albumDrReport.albumTitle.trim()) ||
    (integrityReport?.albumTitle && integrityReport.albumTitle.trim()) ||
    extractFileBasename(purityReport?.filePath || purityTargetPath) ||
    '本地音频轨';

  const retryFilePath =
    purityReport?.filePath ||
    (looksLikeAudioFilePath(purityTargetPath) ? purityTargetPath : null) ||
    (currentTrackFilePath &&
    (!purityTrackTitle || !currentTrackTitle || currentTrackTitle.trim() === purityTrackTitle.trim())
      ? currentTrackFilePath
      : null);

  const safeLogIndex =
    ripLogs.length > 0 ? Math.min(Math.max(0, selectedLogIndex), ripLogs.length - 1) : 0;
  const activeRipLog = ripLogs[safeLogIndex] ?? null;

  const handleCopyRipLog = async () => {
    if (!activeRipLog?.content) return;
    try {
      await navigator.clipboard.writeText(activeRipLog.content);
      setCopiedLog(true);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedLog(false);
        copyTimerRef.current = null;
      }, 1800);
    } catch {
      pushToast({
        tone: 'error',
        title: '复制日志失败',
        description: '无法写入系统剪贴板',
      });
    }
  };

  const handleCopyDrReport = async () => {
    if (!albumDrReport?.reportText) return;
    try {
      await navigator.clipboard.writeText(albumDrReport.reportText);
      setCopiedDrReport(true);
      if (drCopyTimerRef.current !== null) {
        window.clearTimeout(drCopyTimerRef.current);
      }
      drCopyTimerRef.current = window.setTimeout(() => {
        setCopiedDrReport(false);
        drCopyTimerRef.current = null;
      }, 1800);
    } catch {
      pushToast({
        tone: 'error',
        title: '复制 DR 报告失败',
        description: '无法写入系统剪贴板',
      });
    }
  };

  const handleSaveDrReport = async () => {
    if (!albumDrReport?.albumId || savingDrReport) return;
    setSavingDrReport(true);
    try {
      const savedPath = await tauriApi.librarySaveAlbumDrReport(albumDrReport.albumId);
      pushToast({
        tone: 'success',
        title: '已保存 DR_Report.txt',
        description: savedPath,
      });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '保存 DR_Report.txt 失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setSavingDrReport(false);
    }
  };

  const handleCancelIntegrityVerify = async () => {
    if (integrityCancelling) return;
    setIntegrityCancelling(true);
    try {
      await tauriApi.libraryCancelIntegrityVerify();
    } catch {
      setIntegrityCancelling(false);
    }
  };

  const activeIntegrityProgress =
    integrityProgress &&
    (!purityAlbumId || !integrityProgress.albumId || integrityProgress.albumId === purityAlbumId)
      ? integrityProgress
      : null;
  const integrityPct = activeIntegrityProgress
    ? Math.min(100, Math.max(0, Math.round(activeIntegrityProgress.progress)))
    : 0;

  const renderVerdictIcon = (_verdict: string, tone: VerdictTone, iconClass: string) => {
    if (tone === 'amber') {
      return <AlertTriangle className={`w-4 h-4 shrink-0 mt-0.5 ${iconClass}`} />;
    }
    if (tone === 'rose') {
      return <AlertCircle className={`w-4 h-4 shrink-0 mt-0.5 ${iconClass}`} />;
    }
    if (tone === 'slate') {
      return <Info className={`w-4 h-4 shrink-0 mt-0.5 ${iconClass}`} />;
    }
    return <CheckCircle2 className={`w-4 h-4 shrink-0 mt-0.5 ${iconClass}`} />;
  };

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="音源检测"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget) closePurityModal();
      }}
    >
      <div className="w-full max-w-[780px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] shadow-popover overflow-hidden">
        {/* Header + Tab Switcher */}
        <div className="px-5 py-3.5 border-b border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3
              title="音源检测"
              className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight truncate"
            >
              音源检测
            </h3>
            <p title={subtitle} className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              {subtitle}
            </p>
          </div>

          <div
            role="tablist"
            aria-label="音源检测视图切换"
            className="inline-flex items-center gap-1 p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.07] shrink-0"
          >
            <button
              type="button"
              role="tab"
              aria-selected={purityModalTab === 'analysis'}
              onClick={() => setPurityModalTab('analysis')}
              className={`px-2.5 py-1 rounded-md text-[12px] font-medium border transition-colors ${
                purityModalTab === 'analysis'
                  ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/30'
                  : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
              }`}
            >
              音源分析
            </button>
            {showAlbumDrTab && (
              <button
                type="button"
                role="tab"
                aria-selected={purityModalTab === 'albumDr'}
                onClick={() => setPurityModalTab('albumDr')}
                className={`px-2.5 py-1 rounded-md text-[12px] font-medium border whitespace-nowrap transition-colors ${
                  purityModalTab === 'albumDr'
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/30'
                    : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
                }`}
              >
                整专 DR
              </button>
            )}
            {showIntegrityTab && (
              <button
                type="button"
                role="tab"
                aria-selected={purityModalTab === 'integrity'}
                onClick={() => setPurityModalTab('integrity')}
                className={`px-2.5 py-1 rounded-md text-[12px] font-medium border whitespace-nowrap transition-colors ${
                  purityModalTab === 'integrity'
                    ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/30'
                    : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
                }`}
              >
                完整性校验
              </button>
            )}
            <button
              type="button"
              role="tab"
              aria-selected={purityModalTab === 'riplog'}
              onClick={() => setPurityModalTab('riplog')}
              className={`px-2.5 py-1 rounded-md text-[12px] font-medium border whitespace-nowrap transition-colors ${
                purityModalTab === 'riplog'
                  ? 'bg-[#D4A853]/15 text-[#D4A853] border-[#D4A853]/30'
                  : 'bg-transparent text-[#9BA1AE] hover:text-[#ECEEF2] border-transparent'
              }`}
            >
              抓轨日志
            </button>
          </div>

          {purityReport?.filePath && (
            <button
              type="button"
              onClick={() =>
                openEditionDiffModal({
                  fileAPath: purityReport.filePath,
                  labelA: purityTrackTitle || undefined,
                })
              }
              title="以当前音轨为 A 版，与其他版本进行声学指标对比"
              className="px-2.5 py-1.5 rounded-lg bg-[#161920] hover:bg-[#2DD4BF]/12 border border-white/[0.08] hover:border-[#2DD4BF]/40 text-[12px] font-medium text-[#ECEEF2] hover:text-[#2DD4BF] inline-flex items-center gap-1.5 whitespace-nowrap transition-colors shrink-0"
            >
              <GitCompare className="w-3.5 h-3.5 text-[#2DD4BF] shrink-0" />
              <span>版本对比</span>
            </button>
          )}

          <button
            type="button"
            onClick={closePurityModal}
            aria-label="关闭音源检测"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="p-4 sm:p-5 flex-1 min-h-0 overflow-y-auto">
          {purityModalTab === 'albumDr' ? (
            albumDrLoading ? (
              <div className="py-12 px-4 flex flex-col items-center justify-center gap-3 text-center">
                <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
                <p className="text-[13px] text-[#9BA1AE]">正在测量整专动态范围...</p>
              </div>
            ) : albumDrError ? (
              <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
                <div className="flex items-start gap-3 min-w-0">
                  <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                  <div className="min-w-0">
                    <p className="text-[13px] font-medium text-rose-100">测量整专动态范围失败</p>
                    <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                      {albumDrError}
                    </p>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setAlbumDrReloadTick((t) => t + 1)}
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              </div>
            ) : albumDrReport ? (
              (() => {
                const hasMultiDisc = albumDrReport.tracks.some((t) => t.discNo > 1);
                return (
                  <div className="space-y-3.5">
                    {/* Clean Typographic Header Summary Bar */}
                    <div className="pb-3 border-b border-white/[0.07] flex flex-wrap items-center justify-between gap-3">
                      <div className="flex items-baseline gap-3 min-w-0">
                        <span
                          className={`font-mono tabular-nums text-[20px] font-semibold leading-none shrink-0 ${resolveAlbumDrTextClass(
                            albumDrReport.officialDr,
                          )}`}
                        >
                          {albumDrReport.officialDr != null
                            ? `DR${albumDrReport.officialDr}`
                            : 'DR—'}
                        </span>
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 min-w-0 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                          {albumDrReport.formatSummary && (
                            <>
                              <span
                                title={albumDrReport.formatSummary}
                                className="text-[#ECEEF2] truncate max-w-[260px]"
                              >
                                {albumDrReport.formatSummary}
                              </span>
                              <span className="text-[#636978]">·</span>
                            </>
                          )}
                          <span className="shrink-0">
                            {albumDrReport.measuredTracks} / {albumDrReport.trackCount} 轨
                          </span>
                        </div>
                      </div>

                      <div className="flex items-center gap-1.5 shrink-0">
                        <button
                          type="button"
                          disabled={!albumDrReport.reportText}
                          onClick={() => void handleCopyDrReport()}
                          className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 shrink-0"
                        >
                          {copiedDrReport ? (
                            <Check className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                          ) : (
                            <Copy className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                          )}
                          <span>{copiedDrReport ? '已复制' : '复制报告'}</span>
                        </button>
                        <button
                          type="button"
                          disabled={savingDrReport}
                          onClick={() => void handleSaveDrReport()}
                          className="px-2.5 py-1 rounded-lg bg-[#D4A853]/15 hover:bg-[#D4A853]/25 border border-[#D4A853]/30 text-[12px] font-medium text-[#D4A853] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 shrink-0"
                        >
                          {savingDrReport ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                          ) : (
                            <Save className="w-3.5 h-3.5 shrink-0" />
                          )}
                          <span>保存 DR_Report.txt</span>
                        </button>
                      </div>
                    </div>

                    {/* Compact Per-Track Acoustic Table */}
                    <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-auto max-h-[46vh]">
                      {albumDrReport.tracks.length === 0 ? (
                        <div className="py-10 text-center text-[13px] text-[#636978]">
                          当前专辑暂无可测量音轨
                        </div>
                      ) : (
                        <table className="w-full border-collapse text-left">
                          <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.07]">
                            <tr className="text-[11px] font-medium text-[#9BA1AE]">
                              <th
                                className={`py-2 pl-3 pr-2 text-center font-mono whitespace-nowrap ${
                                  hasMultiDisc ? 'w-16' : 'w-11'
                                }`}
                              >
                                #
                              </th>
                              <th className="py-2 px-2">曲目</th>
                              <th className="py-2 px-2 w-[54px] text-right font-mono">DR</th>
                              <th className="py-2 px-2 w-[84px] text-right whitespace-nowrap">
                                峰值电平
                              </th>
                              <th className="py-2 px-2 w-[84px] text-right whitespace-nowrap">
                                平均响度
                              </th>
                              <th className="py-2 px-2 w-[78px] text-right whitespace-nowrap">
                                有效位深
                              </th>
                              <th className="py-2 pl-2 pr-3 w-[60px] text-right whitespace-nowrap">
                                时长
                              </th>
                            </tr>
                          </thead>
                          <tbody className="divide-y divide-white/[0.05] text-[12px]">
                            {albumDrReport.tracks.map((track, idx) => {
                              const trackNoText = hasMultiDisc
                                ? `${track.discNo}-${String(track.trackNo).padStart(2, '0')}`
                                : String(track.trackNo).padStart(2, '0');
                              const dsd = isDsdAlbumTrack(track);
                              const isPadded =
                                !dsd &&
                                track.containerBitDepth > 0 &&
                                track.effectiveBitDepth > 0 &&
                                track.effectiveBitDepth < track.containerBitDepth;
                              const bitDepthText = dsd
                                ? '1-bit'
                                : isPadded
                                  ? `${track.effectiveBitDepth}/${track.containerBitDepth}-bit`
                                  : track.effectiveBitDepth > 0
                                    ? `${track.effectiveBitDepth}-bit`
                                    : track.containerBitDepth > 0
                                      ? `${track.containerBitDepth}-bit`
                                      : '—';
                              const peakText =
                                track.peakDbfs != null && Number.isFinite(track.peakDbfs)
                                  ? `${track.peakDbfs.toFixed(2)} dB`
                                  : '—';
                              const rmsText =
                                track.rmsDbfs != null && Number.isFinite(track.rmsDbfs)
                                  ? `${track.rmsDbfs.toFixed(2)} dB`
                                  : '—';
                              const hasClips = track.clippedSamples > 0;

                              return (
                                <tr
                                  key={`${track.trackId}-${idx}`}
                                  className="hover:bg-white/[0.025] transition-colors"
                                >
                                  <td className="py-2 pl-3 pr-2 text-center font-mono tabular-nums text-[#636978] whitespace-nowrap">
                                    {trackNoText}
                                  </td>
                                  <td className="py-2 px-2 max-w-[240px]">
                                    <p
                                      title={track.title}
                                      className="text-[#ECEEF2] truncate"
                                    >
                                      {track.title || `Track ${trackNoText}`}
                                    </p>
                                  </td>
                                  <td
                                    className={`py-2 px-2 text-right font-mono tabular-nums font-semibold whitespace-nowrap ${resolveAlbumDrTextClass(
                                      track.dynamicRangeDr,
                                    )}`}
                                  >
                                    {track.dynamicRangeDr != null
                                      ? `DR${track.dynamicRangeDr}`
                                      : '—'}
                                  </td>
                                  <td
                                    title={
                                      hasClips
                                        ? `削波采样 ${track.clippedSamples.toLocaleString()}`
                                        : undefined
                                    }
                                    className={`py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap ${
                                      hasClips
                                        ? 'text-amber-300'
                                        : peakText !== '—'
                                          ? 'text-[#ECEEF2]'
                                          : 'text-[#636978]'
                                    }`}
                                  >
                                    {peakText}
                                  </td>
                                  <td
                                    className={`py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap ${
                                      rmsText !== '—' ? 'text-[#9BA1AE]' : 'text-[#636978]'
                                    }`}
                                  >
                                    {rmsText}
                                  </td>
                                  <td
                                    title={
                                      dsd
                                        ? '1-bit DSD 原生位流'
                                        : isPadded
                                          ? `容器 ${track.containerBitDepth}-bit / 实测有效 ${track.effectiveBitDepth}-bit`
                                          : undefined
                                    }
                                    className={`py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap ${
                                      dsd
                                        ? 'text-emerald-300'
                                        : isPadded
                                          ? 'text-amber-300'
                                          : 'text-[#9BA1AE]'
                                    }`}
                                  >
                                    {bitDepthText}
                                  </td>
                                  <td className="py-2 pl-2 pr-3 text-right font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
                                    {formatDuration(track.durationSecs)}
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      )}
                    </div>
                  </div>
                );
              })()
            ) : (
              <div className="py-12 px-6 flex flex-col items-center justify-center text-center">
                <p className="text-[13px] text-[#9BA1AE]">
                  请在专辑菜单中选择「整专声学测量」查看动态范围报告
                </p>
              </div>
            )
          ) : purityModalTab === 'integrity' ? (
            integrityLoading ? (
              <div className="py-10 px-4 flex flex-col items-center justify-center gap-3.5 text-center">
                <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
                <div className="w-full max-w-[440px] space-y-2">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">
                    {integrityCancelling
                      ? '正在取消完整性校验...'
                      : '正在校验无损音频流完整性...'}
                  </p>
                  <div className="w-full h-1.5 rounded-full bg-white/[0.08] overflow-hidden">
                    <div
                      className="h-full bg-[#D4A853] transition-all duration-200"
                      style={{ width: `${Math.max(4, integrityPct)}%` }}
                    />
                  </div>
                  <div className="flex items-center justify-between gap-3 text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                    <span
                      title={
                        activeIntegrityProgress?.currentTrack ||
                        activeIntegrityProgress?.message ||
                        '正在解码音频流...'
                      }
                      className="truncate"
                    >
                      {activeIntegrityProgress?.currentTrack ||
                        activeIntegrityProgress?.message ||
                        '正在解码音频流...'}
                    </span>
                    <span className="text-[#D4A853] shrink-0">
                      {activeIntegrityProgress && activeIntegrityProgress.tracksTotal > 0
                        ? `${activeIntegrityProgress.tracksDone} / ${activeIntegrityProgress.tracksTotal} 轨 · ${integrityPct}%`
                        : `${integrityPct}%`}
                    </span>
                  </div>
                </div>
                <button
                  type="button"
                  disabled={integrityCancelling}
                  onClick={() => void handleCancelIntegrityVerify()}
                  className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] transition-colors disabled:opacity-50"
                >
                  {integrityCancelling ? '正在取消...' : '取消'}
                </button>
              </div>
            ) : integrityError ? (
              <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
                <div className="flex items-start gap-3 min-w-0">
                  <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                  <div className="min-w-0">
                    <p className="text-[13px] font-medium text-rose-100">完整性校验失败</p>
                    <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                      {integrityError}
                    </p>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setIntegrityReloadTick((t) => t + 1)}
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>重新校验</span>
                </button>
              </div>
            ) : integrityReport ? (
              (() => {
                const hasMultiDisc = integrityReport.tracks.some((t) => t.discNo > 1);
                const allPassed =
                  integrityReport.failedTracks === 0 &&
                  !integrityReport.cancelled &&
                  integrityReport.totalTracks > 0;
                return (
                  <div className="space-y-3.5">
                    {/* Top Summary Strip */}
                    <div className="pb-3 border-b border-white/[0.07] flex flex-wrap items-center justify-between gap-3">
                      <div className="min-w-0 space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          {integrityReport.failedTracks > 0 ? (
                            <AlertCircle className="w-4 h-4 text-rose-400 shrink-0" />
                          ) : integrityReport.cancelled ? (
                            <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0" />
                          ) : (
                            <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0" />
                          )}
                          <span
                            className={`text-[15px] font-semibold font-mono tabular-nums leading-none ${
                              integrityReport.failedTracks > 0
                                ? 'text-rose-300'
                                : allPassed
                                  ? 'text-emerald-300'
                                  : 'text-[#ECEEF2]'
                            }`}
                          >
                            通过 {integrityReport.passedTracks} / {integrityReport.totalTracks} 轨
                          </span>
                          {integrityReport.failedTracks > 0 && (
                            <span className="px-2 py-0.5 rounded border bg-rose-500/12 border-rose-500/30 text-rose-300 text-[11px] font-mono tabular-nums font-medium leading-tight">
                              异常 {integrityReport.failedTracks} 轨
                            </span>
                          )}
                          {integrityReport.cancelled && (
                            <span className="px-2 py-0.5 rounded border bg-amber-500/10 border-amber-500/30 text-amber-300 text-[11px] font-medium leading-tight">
                              已取消
                            </span>
                          )}
                        </div>

                        {integrityReport.ripLogFound && (
                          <div className="flex flex-wrap items-center gap-1.5 text-[12px] font-mono tabular-nums">
                            <FileText className="w-3.5 h-3.5 text-[#9BA1AE] shrink-0" />
                            <span
                              title={integrityReport.ripLogName || '抓轨日志'}
                              className="text-[#9BA1AE] truncate max-w-[260px]"
                            >
                              {integrityReport.ripLogName || '抓轨日志'}
                            </span>
                            <span className="text-[#636978]">·</span>
                            <span
                              className={
                                integrityReport.logMatchedTracks > 0
                                  ? 'text-emerald-300'
                                  : 'text-[#9BA1AE]'
                              }
                            >
                              CRC 吻合 {integrityReport.logMatchedTracks}
                            </span>
                            {integrityReport.logMismatchedTracks > 0 && (
                              <>
                                <span className="text-[#636978]">·</span>
                                <span className="text-amber-300 font-medium">
                                  CRC 不一致 {integrityReport.logMismatchedTracks}
                                </span>
                              </>
                            )}
                          </div>
                        )}
                      </div>

                      <button
                        type="button"
                        onClick={() => setIntegrityReloadTick((t) => t + 1)}
                        className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                      >
                        <RefreshCw className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                        <span>重新校验</span>
                      </button>
                    </div>

                    {/* Per-Track Integrity Verification Table */}
                    <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-auto max-h-[46vh]">
                      {integrityReport.tracks.length === 0 ? (
                        <div className="py-10 text-center text-[13px] text-[#636978]">
                          当前专辑暂无可校验音轨
                        </div>
                      ) : (
                        <table className="w-full border-collapse text-left">
                          <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.07]">
                            <tr className="text-[11px] font-medium text-[#9BA1AE]">
                              <th
                                className={`py-2 pl-3 pr-2 text-center font-mono whitespace-nowrap ${
                                  hasMultiDisc ? 'w-16' : 'w-11'
                                }`}
                              >
                                #
                              </th>
                              <th className="py-2 px-2">曲目</th>
                              <th className="py-2 px-2 whitespace-nowrap">校验结果</th>
                              <th className="py-2 px-2 whitespace-nowrap">PCM MD5 / 帧数</th>
                              <th className="py-2 px-2 text-right font-mono whitespace-nowrap">
                                实测 CRC32
                              </th>
                              <th className="py-2 pl-2 pr-3 text-right whitespace-nowrap">
                                日志对账
                              </th>
                            </tr>
                          </thead>
                          <tbody className="divide-y divide-white/[0.05] text-[12px]">
                            {integrityReport.tracks.map((track, idx) => {
                              const trackNoText = hasMultiDisc
                                ? `${track.discNo}-${String(track.trackNo).padStart(2, '0')}`
                                : String(track.trackNo).padStart(2, '0');
                              const statusVis = resolveIntegrityStatusVisual(track.status);
                              const statusText =
                                (track.statusLabel && track.statusLabel.trim()) ||
                                statusVis.fallbackLabel;
                              const md5Short = track.computedMd5
                                ? track.computedMd5.slice(0, 8).toUpperCase()
                                : null;
                              const frameMismatch =
                                track.expectedFrames > 0 &&
                                track.decodedFrames !== track.expectedFrames;
                              const framesText =
                                track.decodedFrames > 0
                                  ? frameMismatch
                                    ? `${track.decodedFrames.toLocaleString()}/${track.expectedFrames.toLocaleString()} 帧`
                                    : `${track.decodedFrames.toLocaleString()} 帧`
                                  : '';
                              const md5Tooltip = formatTrackMd5FramesTooltip(track);
                              const crcDisplay = track.crc32Hex
                                ? track.crc32Hex.toUpperCase()
                                : '—';
                              const crcTooltip = track.crc32SkipNullHex
                                ? `Full CRC32: ${crcDisplay}\nSkip-Null CRC32: ${track.crc32SkipNullHex.toUpperCase()}`
                                : track.crc32Hex
                                  ? `CRC32: ${crcDisplay}`
                                  : undefined;

                              return (
                                <tr
                                  key={`${track.trackId}-${idx}`}
                                  className={`hover:bg-white/[0.025] transition-colors ${
                                    statusVis.failed ? 'bg-rose-500/[0.04]' : ''
                                  }`}
                                >
                                  <td className="py-2 pl-3 pr-2 text-center font-mono tabular-nums text-[#636978] whitespace-nowrap align-top">
                                    {trackNoText}
                                  </td>
                                  <td className="py-2 px-2 max-w-[190px] align-top">
                                    <p
                                      title={track.title}
                                      className="text-[#ECEEF2] truncate"
                                    >
                                      {track.title || `Track ${trackNoText}`}
                                    </p>
                                    {statusVis.failed && track.detail && (
                                      <p
                                        title={track.detail}
                                        className="text-[11px] text-rose-300/90 truncate mt-0.5"
                                      >
                                        {track.detail}
                                      </p>
                                    )}
                                  </td>
                                  <td
                                    title={track.detail || statusText}
                                    className={`py-2 px-2 whitespace-nowrap font-medium align-top ${statusVis.textClass}`}
                                  >
                                    {statusText}
                                  </td>
                                  <td
                                    title={md5Tooltip || undefined}
                                    className="py-2 px-2 font-mono tabular-nums whitespace-nowrap align-top"
                                  >
                                    {md5Short ? (
                                      <div className="leading-tight">
                                        <span className="text-[#ECEEF2]">{md5Short}</span>
                                        {framesText && (
                                          <span
                                            className={`block text-[11px] mt-0.5 ${
                                              frameMismatch
                                                ? 'text-rose-400'
                                                : 'text-[#636978]'
                                            }`}
                                          >
                                            {framesText}
                                          </span>
                                        )}
                                      </div>
                                    ) : framesText ? (
                                      <span
                                        className={
                                          frameMismatch ? 'text-rose-400' : 'text-[#9BA1AE]'
                                        }
                                      >
                                        {framesText}
                                      </span>
                                    ) : (
                                      <span className="text-[#636978]">—</span>
                                    )}
                                  </td>
                                  <td
                                    title={crcTooltip}
                                    className={`py-2 px-2 text-right font-mono tabular-nums whitespace-nowrap align-top ${
                                      track.crc32Hex ? 'text-[#ECEEF2]' : 'text-[#636978]'
                                    }`}
                                  >
                                    {crcDisplay}
                                  </td>
                                  <td
                                    title={
                                      track.logCrcHex
                                        ? `日志 CRC: ${track.logCrcHex.toUpperCase()}`
                                        : undefined
                                    }
                                    className="py-2 pl-2 pr-3 text-right whitespace-nowrap align-top"
                                  >
                                    {track.logCrcStatus === 'matched' ? (
                                      <span className="text-emerald-300 font-medium">
                                        {track.logCrcLabel || 'CRC 吻合'}
                                      </span>
                                    ) : track.logCrcStatus === 'mismatch' ? (
                                      <span className="text-rose-400 font-medium">
                                        {track.logCrcLabel || 'CRC 不一致'}
                                      </span>
                                    ) : (
                                      <span className="text-[#636978]">—</span>
                                    )}
                                  </td>
                                </tr>
                              );
                            })}
                          </tbody>
                        </table>
                      )}
                    </div>
                  </div>
                );
              })()
            ) : (
              <div className="py-12 px-6 flex flex-col items-center justify-center text-center">
                <p className="text-[13px] text-[#9BA1AE]">
                  请在专辑菜单中选择「无损完整性校验」验证音轨数据完整性
                </p>
              </div>
            )
          ) : purityModalTab === 'riplog' ? (
            ripLogsLoading ? (
              <div className="py-12 px-4 flex flex-col items-center justify-center gap-3 text-center">
                <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
                <p className="text-[13px] text-[#9BA1AE]">正在读取抓轨日志...</p>
              </div>
            ) : ripLogsError ? (
              <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
                <div className="flex items-start gap-3 min-w-0">
                  <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                  <div className="min-w-0">
                    <p className="text-[13px] font-medium text-rose-100">读取抓轨日志失败</p>
                    <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                      {ripLogsError}
                    </p>
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setRipLogsReloadTick((t) => t + 1)}
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              </div>
            ) : activeRipLog ? (
              <div className="space-y-3">
                {/* Multi-log File Selector Pills */}
                {ripLogs.length > 1 && (
                  <div className="flex items-center gap-1.5 flex-wrap">
                    {ripLogs.map((log, idx) => {
                      const active = idx === safeLogIndex;
                      return (
                        <button
                          key={log.path}
                          type="button"
                          onClick={() => {
                            setSelectedLogIndex(idx);
                            setCopiedLog(false);
                          }}
                          title={log.fileName}
                          className={`px-2.5 py-1 rounded-lg border text-[12px] font-mono inline-flex items-center gap-1.5 max-w-full transition-colors ${
                            active
                              ? 'bg-[#D4A853]/15 border-[#D4A853]/35 text-[#D4A853]'
                              : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.15]'
                          }`}
                        >
                          <FileText className="w-3 h-3 shrink-0" />
                          <span className="truncate max-w-[260px]">{log.fileName}</span>
                        </button>
                      );
                    })}
                  </div>
                )}

                {/* Factual Metadata Row + Copy / Open Folder */}
                <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                  <div className="flex flex-wrap items-center gap-2 min-w-0 font-mono tabular-nums text-[#9BA1AE]">
                    <span className="text-[#ECEEF2] font-medium">
                      {activeRipLog.toolHint || 'Rip Log'}
                    </span>
                    <span className="text-[#636978]">·</span>
                    <span>{activeRipLog.encoding || 'UTF-8'}</span>
                    <span className="text-[#636978]">·</span>
                    <span>{formatBytes(activeRipLog.sizeBytes)}</span>
                    {ripLogs.length === 1 && activeRipLog.fileName && (
                      <>
                        <span className="text-[#636978]">·</span>
                        <span
                          title={activeRipLog.fileName}
                          className="text-[#636978] truncate max-w-[200px]"
                        >
                          {activeRipLog.fileName}
                        </span>
                      </>
                    )}
                    {activeRipLog.summaryBadge && activeRipLog.summaryBadge.trim() && (
                      <span
                        className={`px-2 py-0.5 rounded border font-sans text-[11px] font-medium ${resolveRipLogBadgeClass(
                          activeRipLog.summaryBadge.trim(),
                        )}`}
                      >
                        {activeRipLog.summaryBadge.trim()}
                      </span>
                    )}
                  </div>

                  <div className="flex items-center gap-1.5 shrink-0">
                    <button
                      type="button"
                      onClick={() => void handleCopyRipLog()}
                      className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
                    >
                      {copiedLog ? (
                        <Check className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                      ) : (
                        <Copy className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                      )}
                      <span>{copiedLog ? '已复制' : '复制日志'}</span>
                    </button>
                    {extractParentFolder(activeRipLog.path) && (
                      <button
                        type="button"
                        onClick={() => {
                          const folder = extractParentFolder(activeRipLog.path);
                          if (folder) void tauriApi.systemOpenFolder(folder);
                        }}
                        className="px-2.5 py-1 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
                      >
                        <FolderOpen className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                        <span>打开目录</span>
                      </button>
                    )}
                  </div>
                </div>

                {/* Full Decoded Rip Log Content */}
                <pre className="font-mono text-[12px] leading-relaxed text-[#D0D5DF] bg-[#0C0D10] border border-white/[0.07] rounded-lg p-3.5 overflow-auto max-h-[52vh] whitespace-pre-wrap break-words">
                  {activeRipLog.content}
                </pre>
              </div>
            ) : (
              <div className="py-12 px-6 flex flex-col items-center justify-center text-center">
                <div className="w-10 h-10 rounded-xl bg-[#161920] border border-white/[0.07] flex items-center justify-center text-[#636978] mb-3">
                  <FileText className="w-4 h-4" />
                </div>
                <p className="text-[13px] font-medium text-[#ECEEF2]">
                  目录内未发现抓轨日志
                </p>
                <p className="text-[12px] text-[#636978] mt-1.5 max-w-[380px] leading-relaxed">
                  仅在包含 EAC / XLD / CUETools .log 的专辑目录中显示
                </p>
              </div>
            )
          ) : purityLoading ? (
            <div className="py-12 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
              <p className="text-[13px] text-[#9BA1AE]">
                正在分析音源...
              </p>
            </div>
          ) : purityError ? (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-3 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <div className="min-w-0">
                  <p className="text-[13px] font-medium text-rose-100">音源检测失败</p>
                  <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                    {purityError}
                  </p>
                </div>
              </div>
              {retryFilePath && (
                <button
                  type="button"
                  onClick={() =>
                    void inspectTrackPurity(retryFilePath, purityTrackTitle ?? undefined)
                  }
                  className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              )}
            </div>
          ) : purityReport ? (
            (() => {
              const spectrum =
                (purityReport as unknown as { spectrum?: UltrasonicSpectrumView | null })
                  .spectrum ?? null;

              const formatTag =
                purityReport.format && purityReport.format.trim()
                  ? purityReport.format.trim().toUpperCase()
                  : null;

              const isDsdTrack =
                purityReport.purityVerdict === 'dsd1Bit' ||
                spectrum?.verdict === 'dsdNative1Bit' ||
                Boolean(
                  formatTag &&
                    (formatTag.includes('DSD') || formatTag === 'DSF' || formatTag === 'DFF'),
                );

              const hasBitDepth =
                isDsdTrack ||
                purityReport.containerBitDepth > 0 ||
                purityReport.effectiveBitDepth > 0;
              const hasPositiveBitPair =
                purityReport.containerBitDepth > 0 && purityReport.effectiveBitDepth > 0;
              const isPaddedBitDepth =
                !isDsdTrack &&
                (purityReport.purityVerdict === 'paddedContainer' ||
                  (hasPositiveBitPair &&
                    purityReport.effectiveBitDepth < purityReport.containerBitDepth));
              const paddedZeroBits =
                hasPositiveBitPair &&
                purityReport.containerBitDepth > purityReport.effectiveBitDepth
                  ? purityReport.containerBitDepth - purityReport.effectiveBitDepth
                  : 0;
              const bitPaddingDiagnosis = isPaddedBitDepth
                ? paddedZeroBits > 0
                  ? `容器 ${purityReport.containerBitDepth}-bit / 实测有效 ${purityReport.effectiveBitDepth}-bit（低 ${paddedZeroBits} 位补零）`
                  : `容器 ${purityReport.containerBitDepth || 24}-bit（检测到低位补零）`
                : null;

              const verdictVisual = resolveVerdictVisual(
                isPaddedBitDepth && purityReport.purityVerdict === 'trueMaster'
                  ? 'paddedContainer'
                  : purityReport.purityVerdict,
              );
              const verdictLabel =
                (purityReport.purityLabel && purityReport.purityLabel.trim()) ||
                verdictVisual.fallbackLabel;

              const bitDepthDisplay = isDsdTrack
                ? '1-bit DSD 原生'
                : hasBitDepth
                  ? `${purityReport.containerBitDepth}-bit / ${purityReport.effectiveBitDepth}-bit`
                  : '—';

              const rateText = formatRateLabel(purityReport.sampleRate) || '—';
              const channelsText =
                purityReport.channels > 0 ? `${purityReport.channels} ch` : '—';
              const rateAndChannelsDisplay = `${rateText} · ${channelsText}`;

              const drValue =
                purityReport.dynamicRangeDr != null &&
                Number.isFinite(purityReport.dynamicRangeDr)
                  ? purityReport.dynamicRangeDr
                  : null;
              const drDisplay = drValue != null ? `DR${drValue}` : '—';
              const drColorClass =
                drValue == null
                  ? 'text-[#636978]'
                  : drValue >= 11
                    ? 'text-emerald-300'
                    : drValue <= 7
                      ? 'text-amber-300'
                      : 'text-[#ECEEF2]';

              const peakDisplay =
                purityReport.peakDbfs != null && Number.isFinite(purityReport.peakDbfs)
                  ? `${purityReport.peakDbfs.toFixed(2)} dBFS`
                  : '—';
              const rmsDisplay =
                purityReport.rmsDbfs != null && Number.isFinite(purityReport.rmsDbfs)
                  ? `${purityReport.rmsDbfs.toFixed(2)} dBFS`
                  : '—';

              const clippedCount =
                typeof purityReport.clippedSamples === 'number' &&
                Number.isFinite(purityReport.clippedSamples) &&
                purityReport.clippedSamples > 0
                  ? purityReport.clippedSamples
                  : 0;
              const clippingDisplay = `${clippedCount.toLocaleString()} 采样`;
              const clippingColorClass =
                clippedCount === 0 ? 'text-emerald-300' : 'text-amber-300';

              const framesText =
                purityReport.totalFrames > 0
                  ? `${purityReport.totalFrames.toLocaleString()} 帧`
                  : '';

              const parentFolder = extractParentFolder(purityReport.filePath);

              const trimmedVerdict = verdictLabel.trim();
              const showBitPaddingSubtitle =
                Boolean(bitPaddingDiagnosis && bitPaddingDiagnosis.trim()) &&
                bitPaddingDiagnosis!.trim() !== trimmedVerdict &&
                !trimmedVerdict.includes('补零');
              const dsdSubtitle = '1-bit DSD 原生位流';
              const showDsdSubtitle =
                !showBitPaddingSubtitle &&
                isDsdTrack &&
                trimmedVerdict !== dsdSubtitle &&
                !trimmedVerdict.includes('1-bit DSD');

              return (
                <div className="space-y-4">
                  {/* Verdict Banner */}
                  <div
                    className={`rounded-lg border px-4 py-3 flex items-start justify-between gap-3 ${verdictVisual.containerClass}`}
                  >
                    <div className="flex items-start gap-2.5 min-w-0">
                      {renderVerdictIcon(
                        purityReport.purityVerdict,
                        verdictVisual.tone,
                        verdictVisual.iconClass,
                      )}
                      <div className="min-w-0">
                        <p className="text-[13px] font-semibold leading-snug tabular-nums">
                          {verdictLabel}
                        </p>
                        {showBitPaddingSubtitle ? (
                          <p className="mt-1 text-[12px] font-mono tabular-nums text-amber-200 leading-relaxed break-words">
                            {bitPaddingDiagnosis}
                          </p>
                        ) : showDsdSubtitle ? (
                          <p className="mt-1 text-[12px] font-mono tabular-nums text-emerald-200/85 leading-relaxed">
                            {dsdSubtitle}
                          </p>
                        ) : null}
                      </div>
                    </div>

                    {formatTag && (
                      <span className="text-[11px] font-mono tabular-nums font-medium tracking-wide shrink-0 opacity-90">
                        {formatTag}
                      </span>
                    )}
                  </div>

                  {/* Section: Bit Depth & Audio Metrics Strip (Flat, Zero Nested Card Borders) */}
                  <div className="space-y-2">
                    <h4 className="text-[12px] font-medium text-[#9BA1AE]">频谱与有效位深</h4>

                    <div className="rounded-lg bg-[#121419] border border-white/[0.06] divide-y divide-white/[0.06] font-mono tabular-nums">
                      <div className="grid grid-cols-2 divide-x divide-white/[0.06]">
                        <div className="px-3.5 py-2.5 min-w-0">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">
                            容器位深 / 有效位深
                          </p>
                          <p
                            title={bitPaddingDiagnosis || bitDepthDisplay}
                            className={`mt-1 text-[15px] font-semibold truncate ${
                              isPaddedBitDepth
                                ? 'text-amber-300'
                                : isDsdTrack
                                  ? 'text-emerald-300'
                                  : hasBitDepth
                                    ? 'text-[#ECEEF2]'
                                    : 'text-[#636978]'
                            }`}
                          >
                            {bitDepthDisplay}
                          </p>
                        </div>

                        <div className="px-3.5 py-2.5 min-w-0">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">采样率与声道</p>
                          <p
                            title={rateAndChannelsDisplay}
                            className="mt-1 text-[15px] font-semibold text-[#ECEEF2] truncate"
                          >
                            {rateAndChannelsDisplay}
                          </p>
                        </div>
                      </div>

                      <div className="grid grid-cols-2 sm:grid-cols-4 divide-x divide-white/[0.06]">
                        <div className="px-3.5 py-2.5 min-w-0">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">动态范围</p>
                          <p className={`mt-1 text-[15px] font-semibold ${drColorClass}`}>
                            {drDisplay}
                          </p>
                        </div>

                        <div className="px-3.5 py-2.5 min-w-0">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">峰值电平</p>
                          <p
                            className={`mt-1 text-[15px] font-semibold ${
                              peakDisplay !== '—' ? 'text-[#ECEEF2]' : 'text-[#636978]'
                            }`}
                          >
                            {peakDisplay}
                          </p>
                        </div>

                        <div className="px-3.5 py-2.5 min-w-0 border-t sm:border-t-0 border-white/[0.06]">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">平均响度</p>
                          <p
                            className={`mt-1 text-[15px] font-semibold ${
                              rmsDisplay !== '—' ? 'text-[#ECEEF2]' : 'text-[#636978]'
                            }`}
                          >
                            {rmsDisplay}
                          </p>
                        </div>

                        <div className="px-3.5 py-2.5 min-w-0 border-t sm:border-t-0 border-white/[0.06]">
                          <p className="text-[11px] font-sans text-[#9BA1AE]">削波采样</p>
                          <p className={`mt-1 text-[15px] font-semibold ${clippingColorClass}`}>
                            {clippingDisplay}
                          </p>
                        </div>
                      </div>
                    </div>
                  </div>

                  {/* Spectrum Distribution */}
                  {spectrum ? (
                    <UltrasonicSpectrumCard
                      spectrum={spectrum}
                      isDsdOverride={isDsdTrack}
                    />
                  ) : null}

                  {/* Stream Integrity Strip */}
                  <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] px-3.5 py-3 space-y-2">
                    <div className="flex items-start justify-between gap-3">
                      <div className="flex items-start gap-2 min-w-0">
                        {purityReport.integrityOk ? (
                          <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0 mt-0.5" />
                        ) : (
                          <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                        )}
                        <span
                          className={`text-[12px] leading-snug break-words tabular-nums ${
                            purityReport.integrityOk ? 'text-[#ECEEF2]' : 'text-rose-200'
                          }`}
                        >
                          {purityReport.integrityDetail ||
                            (purityReport.integrityOk
                              ? '音频流结构完整性校验通过'
                              : '检测到音频流结构异常')}
                        </span>
                      </div>

                      {framesText && (
                        <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                          {framesText}
                        </span>
                      )}
                    </div>

                    {purityReport.filePath && (
                      <div className="pt-2 border-t border-white/[0.06] flex items-center justify-between gap-2.5 min-w-0">
                        <div className="flex items-center gap-2 min-w-0 flex-1">
                          <FileAudio className="w-3.5 h-3.5 text-[#636978] shrink-0" />
                          <p
                            title={purityReport.filePath}
                            className="text-[11px] font-mono text-[#636978] truncate"
                          >
                            {purityReport.filePath}
                          </p>
                        </div>
                        {parentFolder && (
                          <button
                            type="button"
                            onClick={() => void tauriApi.systemOpenFolder(parentFolder)}
                            className="px-2 py-0.5 rounded bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors shrink-0"
                          >
                            <FolderOpen className="w-3 h-3 text-[#D4A853]" />
                            <span>打开目录</span>
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                </div>
              );
            })()
          ) : (
            <div className="py-10 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <p className="text-[13px] text-[#9BA1AE]">
                {looksLikeAudioFilePath(purityTargetPath)
                  ? '尚未分析当前音轨'
                  : '请在单曲菜单中选择「音源检测」查看频谱与有效位深'}
              </p>
              {looksLikeAudioFilePath(purityTargetPath) && purityTargetPath && (
                <button
                  type="button"
                  onClick={() =>
                    void inspectTrackPurity(purityTargetPath, purityTrackTitle ?? undefined)
                  }
                  className="px-3 py-1.5 rounded-lg bg-[#D4A853]/15 hover:bg-[#D4A853]/25 border border-[#D4A853]/35 text-[12px] font-medium text-[#ECEEF2] transition-colors"
                >
                  分析当前音轨
                </button>
              )}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3 bg-[#0C0D10]/70 border-t border-white/[0.07] flex items-center justify-end shrink-0">
          <button
            type="button"
            onClick={closePurityModal}
            className="px-3.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors shrink-0"
          >
            关闭
          </button>
        </div>
      </div>
    </div>
  );
};

export const MasterPurityModal: React.FC = () => {
  const purityModalOpen = useAppStore((s) => s.purityModalOpen);
  if (!purityModalOpen) return null;
  return <MasterPurityModalContent />;
};
