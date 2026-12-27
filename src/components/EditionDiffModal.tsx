import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  AlertCircle,
  AlertTriangle,
  ArrowLeftRight,
  Check,
  CheckCircle2,
  ChevronDown,
  GitCompare,
  Loader2,
  RefreshCw,
  Search,
  X,
} from 'lucide-react';
import type {
  EditionDiffReport,
  EditionDiffRequest,
  EditionTrackMetrics,
  LocalAlbum,
  LocalTrack,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatDuration,
  parseIpcError,
  tauriApi,
} from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import {
  TOP_MODAL_SELECTOR,
  extractAlbumEditionTag,
  formatRateLabel,
} from '../utils/audioFormat';

const SPECTRUM_SVG_WIDTH = 820;
const SPECTRUM_SVG_HEIGHT = 172;
const SPECTRUM_PLOT_LEFT = 46;
const SPECTRUM_PLOT_RIGHT = 804;
const SPECTRUM_PLOT_TOP = 14;
const SPECTRUM_PLOT_BOTTOM = 146;
const SPECTRUM_PLOT_WIDTH = SPECTRUM_PLOT_RIGHT - SPECTRUM_PLOT_LEFT;
const SPECTRUM_PLOT_HEIGHT = SPECTRUM_PLOT_BOTTOM - SPECTRUM_PLOT_TOP;
const SPECTRUM_MIN_DB = -110;
const SPECTRUM_MAX_DB = 0;
const SPECTRUM_GUIDE_LEVELS = [-30, -60, -90] as const;
const RED_BOOK_NYQUIST_HZ = 22_050;

interface CandidateTrackItem {
  track: LocalTrack;
  album: LocalAlbum | undefined;
  albumTitle: string;
  editionLabel: string;
  specLabel: string;
  normalizedTitle: string;
  searchHaystack: string;
  sameTitleOtherAlbum: boolean;
  sameTitleAny: boolean;
  isSameAsSideA: boolean;
  priority: number;
}

interface FreqTick {
  freqHz: number;
  label: string;
  anchor: 'start' | 'middle' | 'end';
}

function isTopMostModal(selfEl: HTMLElement | null): boolean {
  if (!selfEl) return true;
  const modals = Array.from(document.querySelectorAll<HTMLElement>(TOP_MODAL_SELECTOR));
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
      if (node instanceof HTMLElement && node.matches(TOP_MODAL_SELECTOR)) {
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

function normalizePath(path?: string | null): string {
  if (!path) return '';
  return path.trim().toLowerCase().replace(/\//g, '\\');
}

function extractPathBasename(path?: string | null): string {
  if (!path) return '';
  const trimmed = path.trim().replace(/[\\/]+$/, '');
  if (!trimmed) return '';
  const parts = trimmed.split(/[\\/]+/);
  return parts[parts.length - 1] ?? trimmed;
}

function normalizeComparableTitle(raw?: string | null): string {
  if (!raw) return '';
  return raw
    .trim()
    .toLowerCase()
    .replace(/\.(?:flac|wav|dsf|dff|ape|alac|m4a|aiff|aif|wv|mp3|ogg|opus)$/i, '')
    .replace(/^\d{1,3}\s*[-._)\]]\s*/, '')
    .replace(/[\[(（【][^\]\)）】]{1,48}[\])）】]/g, ' ')
    .replace(/\s*[-–—]\s*(?:\d{4}\s*)?(?:remaster(?:ed)?|master|sacd|xrcd|shm|edition|version|mix).*$/i, '')
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .trim();
}

function hasRequestSide(
  trackId?: string | null,
  filePath?: string | null,
): boolean {
  return Boolean((trackId && trackId.trim()) || (filePath && filePath.trim()));
}

function buildTrackEditionLabel(track: LocalTrack, album?: LocalAlbum): string {
  const editionTag = extractAlbumEditionTag(
    album?.title,
    album?.folderPath,
    album?.formatBadge,
  );
  const spec = formatAudioSpec(track.sampleRate, track.bitDepth, track.format);
  const parts: string[] = [];
  if (editionTag) {
    parts.push(editionTag);
  } else if (album?.title?.trim()) {
    parts.push(album.title.trim());
  }
  if (spec) {
    parts.push(spec);
  }
  return parts.join(' · ') || track.title || '本地音轨';
}

function spectrumDbToY(db: number): number {
  const safeDb = Number.isFinite(db) ? db : SPECTRUM_MIN_DB;
  const clamped = Math.max(SPECTRUM_MIN_DB, Math.min(SPECTRUM_MAX_DB, safeDb));
  const norm = (clamped - SPECTRUM_MIN_DB) / (SPECTRUM_MAX_DB - SPECTRUM_MIN_DB);
  return SPECTRUM_PLOT_BOTTOM - norm * SPECTRUM_PLOT_HEIGHT;
}

function buildFreqTicks(maxFreqHz: number): FreqTick[] {
  const safeMax = maxFreqHz > 0 ? maxFreqHz : RED_BOOK_NYQUIST_HZ;
  const ticks: FreqTick[] = [{ freqHz: 0, label: '0 kHz', anchor: 'start' }];
  const candidates = [6_000, 11_000, 22_050, 32_000, 40_000];
  let lastRatio = 0;

  for (const freqHz of candidates) {
    const ratio = freqHz / safeMax;
    if (ratio >= 0.12 && ratio <= 0.88 && ratio - lastRatio >= 0.14) {
      ticks.push({
        freqHz,
        label:
          freqHz === RED_BOOK_NYQUIST_HZ
            ? '22.05 kHz'
            : `${Math.round(freqHz / 1000)} kHz`,
        anchor: 'middle',
      });
      lastRatio = ratio;
    }
  }

  ticks.push({
    freqHz: safeMax,
    label: `${Number((safeMax / 1000).toFixed(safeMax % 1000 === 0 ? 0 : 1))} kHz`,
    anchor: 'end',
  });
  return ticks;
}

function formatSignedDb(delta?: number | null): string {
  if (delta == null || !Number.isFinite(delta)) return '—';
  const rounded = Math.abs(delta) < 0.05 ? 0 : delta;
  return `${rounded > 0 ? '+' : ''}${rounded.toFixed(1)} dB`;
}

function formatDbfs(val?: number | null): string {
  if (val == null || !Number.isFinite(val)) return '—';
  return `${val.toFixed(2)} dBFS`;
}

function formatCrestDb(val?: number | null): string {
  if (val == null || !Number.isFinite(val)) return '—';
  return `${val.toFixed(1)} dB`;
}

function formatCutoff(track: EditionTrackMetrics): string {
  if (
    track.cutoffFreqHz != null &&
    Number.isFinite(track.cutoffFreqHz) &&
    track.cutoffFreqHz > 0
  ) {
    return `${(track.cutoffFreqHz / 1000).toFixed(1)} kHz`;
  }
  return track.isDsd ? '1-bit DSD' : '—';
}

function formatUltrasonic(track: EditionTrackMetrics): string {
  if (
    track.ultrasonicBandMeanDbfs != null &&
    Number.isFinite(track.ultrasonicBandMeanDbfs)
  ) {
    return `${track.ultrasonicBandMeanDbfs.toFixed(1)} dBFS`;
  }
  return track.isDsd ? '1-bit DSD' : '—';
}

function resolveContainerBitSummary(track: EditionTrackMetrics): {
  specLine: string;
  bitLine: string;
  bitToneClass: string;
} {
  const fmt = (track.format || 'PCM').trim().toUpperCase();
  const rate = formatRateLabel(track.sampleRate) || '—';
  const ch = track.channels > 0 ? `${track.channels}ch` : '';
  const specLine = [fmt, rate, ch].filter(Boolean).join(' · ');

  if (track.isDsd) {
    return {
      specLine,
      bitLine: '1-bit DSD 原生位流',
      bitToneClass: 'text-emerald-300',
    };
  }
  if (track.isBitPadded) {
    const container = track.containerBitDepth || 24;
    const effective = track.effectiveBitDepth || 16;
    return {
      specLine,
      bitLine: `${container}-bit 容器 / 实测 ${effective}-bit 补零`,
      bitToneClass: 'text-amber-300',
    };
  }
  if (track.effectiveBitDepth > 0 && track.containerBitDepth > 0) {
    return {
      specLine,
      bitLine: `${track.containerBitDepth}-bit 容器 / 实测 ${track.effectiveBitDepth}-bit`,
      bitToneClass: 'text-[#9BA1AE]',
    };
  }
  if (track.containerBitDepth > 0) {
    return {
      specLine,
      bitLine: `${track.containerBitDepth}-bit 容器`,
      bitToneClass: 'text-[#9BA1AE]',
    };
  }
  return {
    specLine,
    bitLine: '—',
    bitToneClass: 'text-[#636978]',
  };
}

function resolveDrToneClass(dr: number | null | undefined): string {
  if (dr == null || !Number.isFinite(dr)) return 'text-[#636978]';
  if (dr >= 12) return 'text-emerald-300';
  if (dr <= 7) return 'text-amber-300';
  return 'text-[#ECEEF2]';
}

function buildCurveGeometry(
  bins: number[],
  validCount: number,
  totalBins: number,
): {
  linePath: string;
  areaPath: string;
  points: Array<{ x: number; y: number; db: number }>;
} {
  const count = Math.max(0, Math.min(bins.length, validCount));
  if (count === 0 || totalBins <= 0) {
    return { linePath: '', areaPath: '', points: [] };
  }

  const points: Array<{ x: number; y: number; db: number }> = [];
  for (let i = 0; i < count; i += 1) {
    const db = Number.isFinite(bins[i]) ? bins[i] : SPECTRUM_MIN_DB;
    const x = SPECTRUM_PLOT_LEFT + ((i + 0.5) / totalBins) * SPECTRUM_PLOT_WIDTH;
    const y = spectrumDbToY(db);
    points.push({ x, y, db });
  }

  if (points.length === 1) {
    return { linePath: '', areaPath: '', points };
  }

  const lineParts = points.map(
    (pt, idx) => `${idx === 0 ? 'M' : 'L'} ${pt.x.toFixed(1)} ${pt.y.toFixed(1)}`,
  );
  const linePath = lineParts.join(' ');
  const first = points[0];
  const last = points[points.length - 1];
  const areaPath = `M ${first.x.toFixed(1)} ${SPECTRUM_PLOT_BOTTOM.toFixed(1)} ${lineParts
    .map((seg, idx) => (idx === 0 ? seg.replace(/^M/, 'L') : seg))
    .join(' ')} L ${last.x.toFixed(1)} ${SPECTRUM_PLOT_BOTTOM.toFixed(1)} Z`;

  return { linePath, areaPath, points };
}

const DualEditionSpectrumCard: React.FC<{ report: EditionDiffReport }> = ({
  report,
}) => {
  const [hoverBin, setHoverBin] = useState<number | null>(null);

  const safeMaxFreqHz =
    Number.isFinite(report.sharedMaxFreqHz) && report.sharedMaxFreqHz > 0
      ? report.sharedMaxFreqHz
      : RED_BOOK_NYQUIST_HZ;

  const binsA = useMemo(
    () =>
      Array.isArray(report.trackA.alignedBinsDbfs) &&
      report.trackA.alignedBinsDbfs.length > 0
        ? report.trackA.alignedBinsDbfs
        : Array.isArray(report.trackA.spectrumBinsDbfs)
          ? report.trackA.spectrumBinsDbfs
          : [],
    [report.trackA.alignedBinsDbfs, report.trackA.spectrumBinsDbfs],
  );

  const binsB = useMemo(
    () =>
      Array.isArray(report.trackB.alignedBinsDbfs) &&
      report.trackB.alignedBinsDbfs.length > 0
        ? report.trackB.alignedBinsDbfs
        : Array.isArray(report.trackB.spectrumBinsDbfs)
          ? report.trackB.spectrumBinsDbfs
          : [],
    [report.trackB.alignedBinsDbfs, report.trackB.spectrumBinsDbfs],
  );

  const totalBins = Math.max(binsA.length, binsB.length, 48);
  const validCountA = Math.min(
    binsA.length,
    report.trackA.validBinCount > 0 ? report.trackA.validBinCount : binsA.length,
  );
  const validCountB = Math.min(
    binsB.length,
    report.trackB.validBinCount > 0 ? report.trackB.validBinCount : binsB.length,
  );

  const geomA = useMemo(
    () => buildCurveGeometry(binsA, validCountA, totalBins),
    [binsA, validCountA, totalBins],
  );
  const geomB = useMemo(
    () => buildCurveGeometry(binsB, validCountB, totalBins),
    [binsB, validCountB, totalBins],
  );

  const hasAnyCurve = geomA.points.length > 0 || geomB.points.length > 0;
  const showRedBookLine = safeMaxFreqHz > 24_000;
  const freqToX = useCallback(
    (freqHz: number) => {
      const ratio = Math.max(0, Math.min(1, freqHz / safeMaxFreqHz));
      return SPECTRUM_PLOT_LEFT + ratio * SPECTRUM_PLOT_WIDTH;
    },
    [safeMaxFreqHz],
  );
  const redBookX = freqToX(RED_BOOK_NYQUIST_HZ);
  const freqTicks = useMemo(() => buildFreqTicks(safeMaxFreqHz), [safeMaxFreqHz]);

  const handleSvgMouseMove = useCallback(
    (e: React.MouseEvent<SVGSVGElement>) => {
      if (!hasAnyCurve || totalBins <= 0) return;
      const rect = e.currentTarget.getBoundingClientRect();
      if (rect.width <= 0) return;
      const svgX = ((e.clientX - rect.left) / rect.width) * SPECTRUM_SVG_WIDTH;
      if (svgX < SPECTRUM_PLOT_LEFT || svgX > SPECTRUM_PLOT_RIGHT) {
        setHoverBin(null);
        return;
      }
      const norm = (svgX - SPECTRUM_PLOT_LEFT) / SPECTRUM_PLOT_WIDTH;
      const idx = Math.max(0, Math.min(totalBins - 1, Math.floor(norm * totalBins)));
      setHoverBin(idx);
    },
    [hasAnyCurve, totalBins],
  );

  const hoverFreqKhz =
    hoverBin != null ? ((hoverBin + 0.5) / totalBins) * (safeMaxFreqHz / 1000) : null;
  const hoverX =
    hoverBin != null
      ? SPECTRUM_PLOT_LEFT + ((hoverBin + 0.5) / totalBins) * SPECTRUM_PLOT_WIDTH
      : null;
  const hoverDbA =
    hoverBin != null && hoverBin < validCountA && Number.isFinite(binsA[hoverBin])
      ? binsA[hoverBin]
      : null;
  const hoverDbB =
    hoverBin != null && hoverBin < validCountB && Number.isFinite(binsB[hoverBin])
      ? binsB[hoverBin]
      : null;

  return (
    <div className="rounded-lg bg-[#0C0D10] border border-white/[0.08] p-3 space-y-2">
      {/* Header + Crisp Top-Right Legend */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <span className="text-[12px] font-medium text-[#ECEEF2] whitespace-nowrap">
            同轴校准频谱曲线
          </span>
          <span className="text-[11px] font-mono tabular-nums text-[#636978] whitespace-nowrap">
            0 – {Number((safeMaxFreqHz / 1000).toFixed(safeMaxFreqHz % 1000 === 0 ? 0 : 1))} kHz
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-3 shrink-0">
          <span className="inline-flex items-center gap-1.5 text-[11px] text-[#ECEEF2] whitespace-nowrap">
            <span className="w-3 h-[2px] rounded-full bg-[#D4A853] shrink-0" />
            <span>A 版</span>
          </span>
          <span className="inline-flex items-center gap-1.5 text-[11px] text-[#ECEEF2] whitespace-nowrap">
            <span className="w-3 h-[2px] rounded-full bg-[#2DD4BF] shrink-0" />
            <span>B 版</span>
          </span>
          {showRedBookLine && (
            <span className="inline-flex items-center gap-1.5 text-[11px] text-[#9BA1AE] whitespace-nowrap">
              <span className="w-3 border-t border-dashed border-white/45 shrink-0" />
              <span>22.05 kHz 基准线</span>
            </span>
          )}
        </div>
      </div>

      {/* Dual-Curve SVG Overlay */}
      {hasAnyCurve ? (
        <div className="rounded-md bg-[#121419] px-1.5 py-1">
          <svg
            viewBox={`0 0 ${SPECTRUM_SVG_WIDTH} ${SPECTRUM_SVG_HEIGHT}`}
            className="w-full h-[156px] block"
            role="img"
            aria-label="双版本校准频谱叠加图"
            onMouseMove={handleSvgMouseMove}
            onMouseLeave={() => setHoverBin(null)}
          >
            <defs>
              <linearGradient id="edition-diff-fill-a" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="#D4A853" stopOpacity="0.22" />
                <stop offset="100%" stopColor="#D4A853" stopOpacity="0.02" />
              </linearGradient>
              <linearGradient id="edition-diff-fill-b" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="#2DD4BF" stopOpacity="0.20" />
                <stop offset="100%" stopColor="#2DD4BF" stopOpacity="0.02" />
              </linearGradient>
            </defs>

            {/* Top 0 dBFS boundary */}
            <line
              x1={SPECTRUM_PLOT_LEFT}
              y1={SPECTRUM_PLOT_TOP}
              x2={SPECTRUM_PLOT_RIGHT}
              y2={SPECTRUM_PLOT_TOP}
              stroke="rgba(255,255,255,0.04)"
              strokeWidth={1}
            />

            {/* Horizontal dBFS Guide Lines (-30 / -60 / -90 dBFS) */}
            {SPECTRUM_GUIDE_LEVELS.map((level) => {
              const y = spectrumDbToY(level);
              return (
                <g key={level}>
                  <line
                    x1={SPECTRUM_PLOT_LEFT}
                    y1={y}
                    x2={SPECTRUM_PLOT_RIGHT}
                    y2={y}
                    stroke="rgba(255,255,255,0.07)"
                    strokeWidth={1}
                  />
                  <text
                    x={SPECTRUM_PLOT_LEFT - 6}
                    y={y + 3}
                    textAnchor="end"
                    fill="#636978"
                    fontSize={10}
                    className="font-mono tabular-nums select-none"
                  >
                    {level} dB
                  </text>
                </g>
              );
            })}

            {/* Bottom Baseline Axis */}
            <line
              x1={SPECTRUM_PLOT_LEFT}
              y1={SPECTRUM_PLOT_BOTTOM}
              x2={SPECTRUM_PLOT_RIGHT}
              y2={SPECTRUM_PLOT_BOTTOM}
              stroke="rgba(255,255,255,0.14)"
              strokeWidth={1}
            />

            {/* 22.05 kHz Vertical Dashed Reference Line */}
            {showRedBookLine && (
              <g>
                <line
                  x1={redBookX}
                  y1={SPECTRUM_PLOT_TOP}
                  x2={redBookX}
                  y2={SPECTRUM_PLOT_BOTTOM}
                  stroke="rgba(255,255,255,0.34)"
                  strokeWidth={1}
                  strokeDasharray="4 3"
                />
                <rect
                  x={redBookX + 4}
                  y={SPECTRUM_PLOT_TOP}
                  width={54}
                  height={14}
                  rx={3}
                  fill="#0C0D10"
                  fillOpacity={0.85}
                />
                <text
                  x={redBookX + 8}
                  y={SPECTRUM_PLOT_TOP + 10}
                  textAnchor="start"
                  fill="rgba(236,238,242,0.78)"
                  fontSize={9}
                  className="font-mono tabular-nums select-none"
                >
                  22.05 kHz
                </text>
              </g>
            )}

            {/* Version B Area & Stroke (#2DD4BF) */}
            {geomB.areaPath && (
              <path d={geomB.areaPath} fill="url(#edition-diff-fill-b)" />
            )}
            {geomB.linePath ? (
              <path
                d={geomB.linePath}
                fill="none"
                stroke="#2DD4BF"
                strokeWidth={2}
                strokeLinejoin="round"
                strokeLinecap="round"
              />
            ) : geomB.points.length === 1 ? (
              <circle
                cx={geomB.points[0].x}
                cy={geomB.points[0].y}
                r={3}
                fill="#2DD4BF"
              />
            ) : null}

            {/* Version A Area & Stroke (#D4A853) */}
            {geomA.areaPath && (
              <path d={geomA.areaPath} fill="url(#edition-diff-fill-a)" />
            )}
            {geomA.linePath ? (
              <path
                d={geomA.linePath}
                fill="none"
                stroke="#D4A853"
                strokeWidth={2}
                strokeLinejoin="round"
                strokeLinecap="round"
              />
            ) : geomA.points.length === 1 ? (
              <circle
                cx={geomA.points[0].x}
                cy={geomA.points[0].y}
                r={3}
                fill="#D4A853"
              />
            ) : null}

            {/* Interactive Cursor Crosshair */}
            {hoverX != null && (
              <g pointerEvents="none">
                <line
                  x1={hoverX}
                  y1={SPECTRUM_PLOT_TOP}
                  x2={hoverX}
                  y2={SPECTRUM_PLOT_BOTTOM}
                  stroke="rgba(255,255,255,0.22)"
                  strokeWidth={1}
                />
                {hoverDbB != null && (
                  <circle
                    cx={hoverX}
                    cy={spectrumDbToY(hoverDbB)}
                    r={3.5}
                    fill="#2DD4BF"
                    stroke="#0C0D10"
                    strokeWidth={1.5}
                  />
                )}
                {hoverDbA != null && (
                  <circle
                    cx={hoverX}
                    cy={spectrumDbToY(hoverDbA)}
                    r={3.5}
                    fill="#D4A853"
                    stroke="#0C0D10"
                    strokeWidth={1.5}
                  />
                )}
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
                    y2={SPECTRUM_PLOT_BOTTOM + 4}
                    stroke="rgba(255,255,255,0.18)"
                    strokeWidth={1}
                  />
                  <text
                    x={x}
                    y={SPECTRUM_PLOT_BOTTOM + 16}
                    textAnchor={tick.anchor}
                    fill="#9BA1AE"
                    fontSize={10}
                    className="font-mono tabular-nums select-none"
                  >
                    {tick.label}
                  </text>
                </g>
              );
            })}
          </svg>
        </div>
      ) : (
        <div className="rounded-md bg-[#121419] px-3 py-4 text-center text-[12px] text-[#9BA1AE]">
          当前对比曲目为原生 1-bit 位流或暂未提取 PCM 频谱曲线
        </div>
      )}

      {/* Compact Footer Readout (Hover Probe OR Verdict Summary) */}
      <div className="pt-1.5 border-t border-white/[0.06] flex flex-wrap items-center justify-between gap-2 text-[11px] font-mono tabular-nums">
        {hoverFreqKhz != null ? (
          <>
            <span className="text-[#ECEEF2] whitespace-nowrap">
              频点 {hoverFreqKhz.toFixed(1)} kHz
            </span>
            <div className="flex items-center gap-3 whitespace-nowrap">
              <span className="text-[#D4A853]">
                A: {hoverDbA != null ? `${hoverDbA.toFixed(1)} dBFS` : '超出带宽'}
              </span>
              <span className="text-[#2DD4BF]">
                B: {hoverDbB != null ? `${hoverDbB.toFixed(1)} dBFS` : '超出带宽'}
              </span>
              {hoverDbA != null && hoverDbB != null && (
                <span className="text-[#9BA1AE]">
                  差值 {formatSignedDb(hoverDbA - hoverDbB)}
                </span>
              )}
            </div>
          </>
        ) : (
          <>
            <span
              title={report.trackA.spectrumVerdictLabel || ''}
              className="text-[#9BA1AE] truncate max-w-[46%]"
            >
              <span className="text-[#D4A853]">A</span>{' '}
              {report.trackA.spectrumVerdictLabel || '频谱已采样'}
              {report.trackA.validBinCount > 0
                ? ` · ${report.trackA.validBinCount}/${totalBins} 有效频段`
                : ''}
            </span>
            <span
              title={report.trackB.spectrumVerdictLabel || ''}
              className="text-[#9BA1AE] truncate max-w-[46%] text-right"
            >
              <span className="text-[#2DD4BF]">B</span>{' '}
              {report.trackB.spectrumVerdictLabel || '频谱已采样'}
              {report.trackB.validBinCount > 0
                ? ` · ${report.trackB.validBinCount}/${totalBins} 有效频段`
                : ''}
            </span>
          </>
        )}
      </div>
    </div>
  );
};

const EditionDiffModalContent: React.FC = () => {
  // Strictly atomic store selectors (NEVER whole `s.playback`)
  const editionDiffInitialReq = useAppStore((s) => s.editionDiffInitialReq);
  const closeEditionDiffModal = useAppStore((s) => s.closeEditionDiffModal);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const storeAllLocalTracks = useAppStore((s) => s.allLocalTracks);
  const albumTracksById = useAppStore((s) => s.albumTracksById);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const pickerContainerRef = useRef<HTMLDivElement | null>(null);
  const pickerInputRef = useRef<HTMLInputElement | null>(null);
  const compareReqSeqRef = useRef(0);

  const [req, setReq] = useState<EditionDiffRequest>(
    () => editionDiffInitialReq ?? {},
  );
  const [report, setReport] = useState<EditionDiffReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const [fetchedTracks, setFetchedTracks] = useState<LocalTrack[]>([]);
  const [tracksLoading, setTracksLoading] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickerQuery, setPickerQuery] = useState('');
  const prevInitialReqRef = useRef<EditionDiffRequest | null | undefined>(
    editionDiffInitialReq,
  );

  // Sync if caller re-seeds `editionDiffInitialReq` while modal is mounted
  useEffect(() => {
    if (prevInitialReqRef.current === editionDiffInitialReq) return;
    prevInitialReqRef.current = editionDiffInitialReq;
    setReq(editionDiffInitialReq ?? {});
    setReport(null);
    setError(null);
    setPickerOpen(false);
    setPickerQuery('');
  }, [editionDiffInitialReq]);

  // Lazily fetch all tracks via IPC when store has not populated `allLocalTracks`
  useEffect(() => {
    if (storeAllLocalTracks.length > 0) return;
    let cancelled = false;
    setTracksLoading(true);
    void tauriApi
      .libraryListAllTracks(null, 5000)
      .then((list) => {
        if (cancelled) return;
        setFetchedTracks(Array.isArray(list) ? list : []);
      })
      .catch(() => {
        if (!cancelled) setFetchedTracks([]);
      })
      .finally(() => {
        if (!cancelled) setTracksLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [storeAllLocalTracks.length]);

  // Top-most Esc dismiss (close inline dropdown first, then modal)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (!isTopMostModal(modalRef.current)) return;
      e.preventDefault();
      e.stopPropagation();
      if (pickerOpen) {
        setPickerOpen(false);
        return;
      }
      closeEditionDiffModal();
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [pickerOpen, closeEditionDiffModal]);

  // Close floating dropdown when clicking outside
  useEffect(() => {
    if (!pickerOpen) return;
    const onMouseDown = (e: MouseEvent) => {
      if (
        pickerContainerRef.current &&
        e.target instanceof Node &&
        !pickerContainerRef.current.contains(e.target)
      ) {
        setPickerOpen(false);
      }
    };
    document.addEventListener('mousedown', onMouseDown);
    return () => document.removeEventListener('mousedown', onMouseDown);
  }, [pickerOpen]);

  // Focus search box when dropdown opens
  useEffect(() => {
    if (!pickerOpen) return;
    const rafId = window.requestAnimationFrame(() => {
      pickerInputRef.current?.focus();
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [pickerOpen]);

  const hasSideA = hasRequestSide(req.trackAId, req.fileAPath);
  const hasSideB = hasRequestSide(req.trackBId, req.fileBPath);
  const canCompare = hasSideA && hasSideB;

  // Automatically execute acoustic comparison whenever BOTH A and B are set
  useEffect(() => {
    if (!canCompare) {
      compareReqSeqRef.current += 1;
      setLoading(false);
      setError(null);
      setReport(null);
      return;
    }

    const seq = ++compareReqSeqRef.current;
    setLoading(true);
    setError(null);

    void tauriApi
      .libraryCompareEditions(req)
      .then((res) => {
        if (compareReqSeqRef.current !== seq) return;
        setReport(res);
        setLoading(false);
        setError(null);
      })
      .catch((err) => {
        if (compareReqSeqRef.current !== seq) return;
        setReport(null);
        setLoading(false);
        setError(parseIpcError(err).message);
      });
  }, [canCompare, req, reloadTick]);

  const albumById = useMemo(() => {
    const map = new Map<string, LocalAlbum>();
    for (const album of localAlbums) {
      map.set(album.id, album);
    }
    return map;
  }, [localAlbums]);

  const allCandidateTracks = useMemo<LocalTrack[]>(() => {
    if (storeAllLocalTracks.length > 0) return storeAllLocalTracks;
    if (fetchedTracks.length > 0) return fetchedTracks;
    const flattened: LocalTrack[] = [];
    const seen = new Set<string>();
    for (const tracks of Object.values(albumTracksById)) {
      for (const track of tracks) {
        if (!seen.has(track.id)) {
          seen.add(track.id);
          flattened.push(track);
        }
      }
    }
    return flattened;
  }, [storeAllLocalTracks, fetchedTracks, albumTracksById]);

  // Resolve Side A metadata from report or candidate catalog to prioritize matching titles
  const resolvedTrackA = useMemo(() => {
    const reqPathNorm = normalizePath(req.fileAPath);
    if (req.trackAId) {
      const byId = allCandidateTracks.find((t) => t.id === req.trackAId);
      if (byId) return byId;
    }
    if (reqPathNorm) {
      const byPath = allCandidateTracks.find(
        (t) => normalizePath(t.filePath) === reqPathNorm,
      );
      if (byPath) return byPath;
    }
    return null;
  }, [allCandidateTracks, req.trackAId, req.fileAPath]);

  const sideATitleNorm = useMemo(() => {
    const raw =
      report?.trackA.title ||
      resolvedTrackA?.title ||
      req.labelA ||
      extractPathBasename(req.fileAPath);
    return normalizeComparableTitle(raw);
  }, [report?.trackA.title, resolvedTrackA?.title, req.labelA, req.fileAPath]);

  const sideAArtistNorm = useMemo(
    () => (report?.trackA.artist || resolvedTrackA?.artist || '').trim().toLowerCase(),
    [report?.trackA.artist, resolvedTrackA?.artist],
  );

  const sideAAlbumId = resolvedTrackA?.albumId ?? null;
  const sideAPathNorm = normalizePath(report?.trackA.filePath || req.fileAPath);
  const sideATrackId = report?.trackA.trackId || req.trackAId || null;

  const sideBTrackId = report?.trackB.trackId || req.trackBId || null;
  const sideBPathNorm = normalizePath(report?.trackB.filePath || req.fileBPath);

  // Build prioritized candidate list (same-title tracks from a different album/edition ranked first!)
  const prioritizedCandidates = useMemo<CandidateTrackItem[]>(() => {
    const items: CandidateTrackItem[] = [];
    for (const track of allCandidateTracks) {
      if (!track.filePath || track.id.startsWith('dap::')) continue;
      const album = albumById.get(track.albumId);
      const albumTitle = album?.title?.trim() || '';
      const editionLabel = buildTrackEditionLabel(track, album);
      const specLabel = formatAudioSpec(track.sampleRate, track.bitDepth, track.format);
      const normalizedTitle = normalizeComparableTitle(track.title);
      const trackPathNorm = normalizePath(track.filePath);

      const isSameAsSideA = Boolean(
        (sideATrackId && track.id === sideATrackId) ||
          (sideAPathNorm &&
            trackPathNorm === sideAPathNorm &&
            (!resolvedTrackA ||
              Math.abs((track.startSecs || 0) - (resolvedTrackA.startSecs || 0)) < 0.1)),
      );

      const exactTitleMatch = Boolean(
        sideATitleNorm &&
          normalizedTitle &&
          (normalizedTitle === sideATitleNorm ||
            (sideATitleNorm.length >= 3 &&
              normalizedTitle.length >= 3 &&
              (normalizedTitle.includes(sideATitleNorm) ||
                sideATitleNorm.includes(normalizedTitle)))),
      );
      const isDifferentAlbum = Boolean(
        !sideAAlbumId || track.albumId !== sideAAlbumId,
      );
      const sameTitleOtherAlbum =
        !isSameAsSideA && exactTitleMatch && isDifferentAlbum;
      const sameTitleAny = !isSameAsSideA && exactTitleMatch;
      const sameArtistOtherAlbum = Boolean(
        !isSameAsSideA &&
          sideAArtistNorm &&
          track.artist.trim().toLowerCase() === sideAArtistNorm &&
          isDifferentAlbum,
      );

      let priority = 3;
      if (isSameAsSideA) priority = 99;
      else if (sameTitleOtherAlbum) priority = 0;
      else if (sameTitleAny) priority = 1;
      else if (sameArtistOtherAlbum) priority = 2;

      items.push({
        track,
        album,
        albumTitle,
        editionLabel,
        specLabel,
        normalizedTitle,
        searchHaystack: `${track.title} ${track.artist} ${albumTitle} ${editionLabel} ${specLabel} ${track.filePath}`.toLowerCase(),
        sameTitleOtherAlbum,
        sameTitleAny,
        isSameAsSideA,
        priority,
      });
    }

    items.sort((a, b) => {
      if (a.priority !== b.priority) return a.priority - b.priority;
      if (a.track.sampleRate !== b.track.sampleRate) {
        return b.track.sampleRate - a.track.sampleRate;
      }
      return a.track.title.localeCompare(b.track.title, 'zh-Hans-CN');
    });
    return items;
  }, [
    allCandidateTracks,
    albumById,
    sideATrackId,
    sideAPathNorm,
    resolvedTrackA,
    sideATitleNorm,
    sideAAlbumId,
    sideAArtistNorm,
  ]);

  const filteredCandidates = useMemo(() => {
    const q = pickerQuery.trim().toLowerCase();
    const tokens = q ? q.split(/\s+/).filter(Boolean) : [];
    const results: CandidateTrackItem[] = [];
    for (const item of prioritizedCandidates) {
      if (item.isSameAsSideA) continue;
      if (tokens.length > 0 && !tokens.every((tok) => item.searchHaystack.includes(tok))) {
        continue;
      }
      results.push(item);
      if (results.length >= 60) break;
    }
    return results;
  }, [prioritizedCandidates, pickerQuery]);

  const sameTitleCandidateCount = useMemo(
    () =>
      prioritizedCandidates.filter((item) => item.sameTitleOtherAlbum).length,
    [prioritizedCandidates],
  );

  const handleSelectCandidate = useCallback(
    (item: CandidateTrackItem) => {
      setReq((prev) => {
        if (!hasRequestSide(prev.trackAId, prev.fileAPath)) {
          return {
            ...prev,
            trackAId: item.track.id,
            fileAPath: item.track.filePath,
            labelA: item.editionLabel,
          };
        }
        return {
          ...prev,
          trackBId: item.track.id,
          fileBPath: item.track.filePath,
          labelB: item.editionLabel,
        };
      });
      setPickerOpen(false);
      setPickerQuery('');
    },
    [],
  );

  const handleSwapSides = useCallback(() => {
    if (loading || (!hasSideA && !hasSideB)) return;
    setReq((prev) => ({
      trackAId: prev.trackBId ?? null,
      fileAPath: prev.fileBPath ?? null,
      labelA: prev.labelB ?? null,
      trackBId: prev.trackAId ?? null,
      fileBPath: prev.fileAPath ?? null,
      labelB: prev.labelA ?? null,
    }));
  }, [loading, hasSideA, hasSideB]);

  const sideADisplayTitle =
    report?.trackA.title ||
    resolvedTrackA?.title ||
    req.labelA ||
    extractPathBasename(req.fileAPath) ||
    '未选择 A 版';
  const sideADisplaySub =
    report?.trackA.editionLabel ||
    (resolvedTrackA
      ? buildTrackEditionLabel(resolvedTrackA, albumById.get(resolvedTrackA.albumId))
      : req.labelA && req.labelA !== sideADisplayTitle
        ? req.labelA
        : '');

  const sideBDisplayTitle =
    report?.trackB.title ||
    req.labelB ||
    extractPathBasename(req.fileBPath) ||
    '点击选择对比版本 B';
  const sideBDisplaySub =
    report?.trackB.editionLabel ||
    (req.labelB && req.labelB !== sideBDisplayTitle ? req.labelB : '');

  const renderCandidateRows = (maxHeightClass: string) => (
    <div className={`${maxHeightClass} overflow-y-auto divide-y divide-white/[0.05]`}>
      {tracksLoading && filteredCandidates.length === 0 ? (
        <div className="py-6 flex items-center justify-center gap-2 text-[12px] text-[#9BA1AE]">
          <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
          <span>正在加载本地曲库候选项...</span>
        </div>
      ) : filteredCandidates.length === 0 ? (
        <div className="py-6 px-4 text-center text-[12px] text-[#636978]">
          {pickerQuery.trim()
            ? '未匹配到符合条件的本地音轨'
            : '曲库内暂无可供对比的其他本地音轨'}
        </div>
      ) : (
        filteredCandidates.map((item) => {
          const isSelectedB = Boolean(
            (sideBTrackId && item.track.id === sideBTrackId) ||
              (sideBPathNorm && normalizePath(item.track.filePath) === sideBPathNorm),
          );
          return (
            <button
              key={item.track.id}
              type="button"
              onClick={() => handleSelectCandidate(item)}
              className={`w-full px-3 py-2 text-left flex items-center justify-between gap-3 transition-colors ${
                isSelectedB
                  ? 'bg-[#2DD4BF]/12 text-[#ECEEF2]'
                  : 'hover:bg-white/[0.04] text-[#ECEEF2]'
              }`}
            >
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2 min-w-0">
                  <span
                    title={item.track.title}
                    className="text-[12px] font-medium truncate"
                  >
                    {item.track.title}
                  </span>
                  {item.sameTitleOtherAlbum && (
                    <span className="px-1.5 py-0.5 rounded bg-[#2DD4BF]/12 border border-[#2DD4BF]/30 text-[11px] font-medium text-[#2DD4BF] leading-none shrink-0 whitespace-nowrap">
                      同曲异版
                    </span>
                  )}
                  {isSelectedB && (
                    <Check className="w-3.5 h-3.5 text-[#2DD4BF] shrink-0" />
                  )}
                </div>
                <p
                  title={`${item.track.artist}${item.albumTitle ? ` · ${item.albumTitle}` : ''}`}
                  className="text-[11px] text-[#9BA1AE] truncate mt-0.5"
                >
                  {item.track.artist}
                  {item.albumTitle ? ` · ${item.albumTitle}` : ''}
                </p>
              </div>
              <div className="text-right shrink-0 font-mono tabular-nums">
                <span className="block text-[11px] text-[#ECEEF2] whitespace-nowrap">
                  {item.specLabel || item.track.format}
                </span>
                <span className="block text-[11px] text-[#636978] whitespace-nowrap">
                  {formatDuration(item.track.durationSecs)}
                </span>
              </div>
            </button>
          );
        })
      )}
    </div>
  );

  return createPortal(
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="版本声学对比"
      className="fixed inset-0 z-[65] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget) closeEditionDiffModal();
      }}
    >
      <div className="w-full max-w-[900px] max-h-[86vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.08] shadow-popover">
        {/* Header */}
        <div className="px-5 py-3 rounded-t-xl border-b border-white/[0.08] flex items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <GitCompare className="w-4 h-4 text-[#D4A853] shrink-0" />
            <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight truncate">
              版本声学对比
            </h3>
            <span className="hidden sm:inline text-[11px] font-mono tabular-nums text-[#636978] whitespace-nowrap">
              双版本动态范围 · 有效位深 · 同轴频谱
            </span>
          </div>

          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              disabled={loading || (!hasSideA && !hasSideB)}
              onClick={handleSwapSides}
              title="交换 A 版与 B 版位置"
              className="h-7 px-2.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:pointer-events-none"
            >
              <ArrowLeftRight className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
              <span>交换 A/B</span>
            </button>

            <button
              type="button"
              onClick={closeEditionDiffModal}
              aria-label="关闭版本声学对比"
              title="关闭 (Esc)"
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors shrink-0"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* Compact A/B Slot & Inline Version B Selector Bar */}
        <div className="px-5 py-2.5 bg-[#0C0D10]/70 border-b border-white/[0.08] flex items-center gap-2.5 shrink-0">
          {/* Version A Chip */}
          <div className="flex-1 min-w-0 h-9 px-2.5 rounded-lg bg-[#161920] border border-[#D4A853]/30 flex items-center gap-2">
            <span className="inline-flex items-center justify-center w-5 h-5 rounded bg-[#D4A853] text-[#111215] text-[11px] font-mono font-semibold shrink-0">
              A
            </span>
            <div className="min-w-0 flex-1 leading-tight">
              <p
                title={sideADisplayTitle}
                className="text-[12px] font-medium text-[#ECEEF2] truncate"
              >
                {sideADisplayTitle}
              </p>
              {sideADisplaySub && (
                <p
                  title={sideADisplaySub}
                  className="text-[11px] font-mono tabular-nums text-[#9BA1AE] truncate"
                >
                  {sideADisplaySub}
                </p>
              )}
            </div>
          </div>

          <span className="text-[11px] font-mono text-[#636978] shrink-0">VS</span>

          {/* Version B Interactive Selector Dropdown */}
          <div ref={pickerContainerRef} className="relative flex-1 min-w-0">
            <button
              type="button"
              onClick={() => setPickerOpen((prev) => !prev)}
              aria-expanded={pickerOpen}
              aria-label="版本 B 选择器"
              className={`w-full h-9 px-2.5 rounded-lg border flex items-center gap-2 text-left transition-colors ${
                pickerOpen
                  ? 'bg-[#161920] border-[#2DD4BF]/55'
                  : hasSideB
                    ? 'bg-[#161920] border-[#2DD4BF]/30 hover:border-[#2DD4BF]/50'
                    : 'bg-[#161920] border-dashed border-[#2DD4BF]/40 hover:border-[#2DD4BF]/65'
              }`}
            >
              <span className="inline-flex items-center justify-center w-5 h-5 rounded bg-[#2DD4BF] text-[#0C0D10] text-[11px] font-mono font-semibold shrink-0">
                B
              </span>
              <div className="min-w-0 flex-1 leading-tight">
                <p
                  title={sideBDisplayTitle}
                  className={`text-[12px] font-medium truncate ${
                    hasSideB ? 'text-[#ECEEF2]' : 'text-[#2DD4BF]'
                  }`}
                >
                  {sideBDisplayTitle}
                </p>
                {sideBDisplaySub && (
                  <p
                    title={sideBDisplaySub}
                    className="text-[11px] font-mono tabular-nums text-[#9BA1AE] truncate"
                  >
                    {sideBDisplaySub}
                  </p>
                )}
              </div>
              <ChevronDown
                className={`w-3.5 h-3.5 text-[#9BA1AE] shrink-0 transition-transform ${
                  pickerOpen ? 'rotate-180' : ''
                }`}
              />
            </button>

            {pickerOpen && (
              <div className="absolute right-0 left-0 top-[calc(100%+6px)] z-30 rounded-lg bg-[#161920] border border-white/[0.12] shadow-popover overflow-hidden">
                <div className="p-2 border-b border-white/[0.08] flex items-center gap-2 bg-[#0C0D10]">
                  <Search className="w-3.5 h-3.5 text-[#636978] shrink-0" />
                  <input
                    ref={pickerInputRef}
                    type="text"
                    value={pickerQuery}
                    onChange={(e) => setPickerQuery(e.target.value)}
                    placeholder="搜索曲目、专辑、版次或格式..."
                    className="flex-1 min-w-0 bg-transparent text-[12px] text-[#ECEEF2] placeholder:text-[#636978] focus:outline-none"
                  />
                  {pickerQuery && (
                    <button
                      type="button"
                      onClick={() => setPickerQuery('')}
                      aria-label="清空搜索"
                      className="p-0.5 rounded text-[#636978] hover:text-[#ECEEF2]"
                    >
                      <X className="w-3 h-3" />
                    </button>
                  )}
                </div>
                {renderCandidateRows('max-h-[260px]')}
              </div>
            )}
          </div>
        </div>

        {/* Scrollable Content Body */}
        <div className="p-4 sm:p-5 flex-1 min-h-0 overflow-y-auto rounded-b-xl space-y-3.5">
          {!canCompare ? (
            /* Immediate 1-Click Candidate Strip when Side B (or Side A) is not yet chosen */
            <div className="rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-hidden">
              <div className="px-3.5 py-2.5 border-b border-white/[0.08] flex flex-wrap items-center justify-between gap-2 bg-[#161920]/70">
                <div className="min-w-0">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">
                    {hasSideA ? '选择对比版本 B' : '选择对比曲目'}
                  </p>
                  <p className="text-[11px] text-[#9BA1AE] mt-0.5">
                    {sameTitleCandidateCount > 0
                      ? `已优先置顶 ${sameTitleCandidateCount} 首不同专辑/版次的同名音轨，点击即可对比`
                      : '从本地曲库点击任意音轨，立即进行双版本动态范围、位深与频谱对比'}
                  </p>
                </div>

                <div className="w-full sm:w-[240px] h-8 px-2.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] flex items-center gap-2 shrink-0">
                  <Search className="w-3.5 h-3.5 text-[#636978] shrink-0" />
                  <input
                    type="text"
                    value={pickerQuery}
                    onChange={(e) => setPickerQuery(e.target.value)}
                    placeholder="筛选曲目 / 专辑 / 格式..."
                    className="flex-1 min-w-0 bg-transparent text-[12px] text-[#ECEEF2] placeholder:text-[#636978] focus:outline-none"
                  />
                  {pickerQuery && (
                    <button
                      type="button"
                      onClick={() => setPickerQuery('')}
                      aria-label="清空筛选"
                      className="text-[#636978] hover:text-[#ECEEF2]"
                    >
                      <X className="w-3 h-3" />
                    </button>
                  )}
                </div>
              </div>

              {renderCandidateRows('max-h-[340px]')}
            </div>
          ) : loading ? (
            <div className="py-14 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
              <p className="text-[13px] text-[#ECEEF2] font-medium">
                正在并行分析双版本声学指标...
              </p>
              <p className="text-[12px] text-[#9BA1AE]">
                同步测量动态范围、有效位深、削波采样点与同轴频谱分布
              </p>
            </div>
          ) : error ? (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-2.5 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <div className="min-w-0">
                  <p className="text-[13px] font-medium text-rose-100">
                    版本声学对比失败
                  </p>
                  <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                    {error}
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setReloadTick((t) => t + 1)}
                className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0 whitespace-nowrap"
              >
                <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>重试</span>
              </button>
            </div>
          ) : report ? (
            (() => {
              const { trackA, trackB } = report;
              const hasWarning = Boolean(
                report.loudnessWarWarning || report.fakeHiresWarning,
              );
              const bitA = resolveContainerBitSummary(trackA);
              const bitB = resolveContainerBitSummary(trackB);

              const crestDelta =
                trackA.crestFactorDb != null &&
                trackB.crestFactorDb != null &&
                Number.isFinite(trackA.crestFactorDb) &&
                Number.isFinite(trackB.crestFactorDb)
                  ? trackA.crestFactorDb - trackB.crestFactorDb
                  : null;

              const durDelta =
                Number.isFinite(trackA.durationSecs) &&
                Number.isFinite(trackB.durationSecs) &&
                trackA.durationSecs > 0 &&
                trackB.durationSecs > 0
                  ? trackA.durationSecs - trackB.durationSecs
                  : null;
              const durDeltaText =
                durDelta == null
                  ? '—'
                  : Math.abs(durDelta) < 0.5
                    ? '时长一致'
                    : `${durDelta > 0 ? '+' : ''}${durDelta.toFixed(1)} s`;

              let bitDeltaText = '一致';
              let bitDeltaClass = 'text-[#9BA1AE]';
              if (trackA.isBitPadded && !trackB.isBitPadded) {
                bitDeltaText = 'A 存在补零';
                bitDeltaClass = 'text-amber-300';
              } else if (!trackA.isBitPadded && trackB.isBitPadded) {
                bitDeltaText = 'B 存在补零';
                bitDeltaClass = 'text-amber-300';
              } else if (trackA.isBitPadded && trackB.isBitPadded) {
                bitDeltaText = '双方均有补零';
                bitDeltaClass = 'text-amber-300';
              } else if (trackA.isDsd !== trackB.isDsd) {
                bitDeltaText = trackA.isDsd ? 'DSD vs PCM' : 'PCM vs DSD';
                bitDeltaClass = 'text-[#ECEEF2]';
              } else if (
                trackA.effectiveBitDepth > 0 &&
                trackB.effectiveBitDepth > 0 &&
                trackA.effectiveBitDepth !== trackB.effectiveBitDepth
              ) {
                const diffBits = trackA.effectiveBitDepth - trackB.effectiveBitDepth;
                bitDeltaText = `${diffBits > 0 ? '+' : ''}${diffBits} bit`;
                bitDeltaClass = diffBits > 0 ? 'text-[#D4A853]' : 'text-[#2DD4BF]';
              } else if (trackA.sampleRate !== trackB.sampleRate) {
                const diffKhz = (trackA.sampleRate - trackB.sampleRate) / 1000;
                bitDeltaText = `${diffKhz > 0 ? '+' : ''}${Number(diffKhz.toFixed(1))} kHz`;
                bitDeltaClass = 'text-[#ECEEF2]';
              }

              const drDeltaText =
                report.drDelta != null && Number.isFinite(report.drDelta)
                  ? `${report.drDelta > 0 ? '+' : ''}${report.drDelta} DR`
                  : '—';
              const drDeltaClass =
                report.drDelta == null || report.drDelta === 0
                  ? 'text-[#9BA1AE]'
                  : report.drDelta > 0
                    ? 'text-[#D4A853]'
                    : 'text-[#2DD4BF]';

              const clippedDeltaText =
                report.clippedDelta === 0
                  ? '0'
                  : `${report.clippedDelta > 0 ? '+' : ''}${report.clippedDelta.toLocaleString()}`;
              const clippedDeltaClass =
                report.clippedDelta === 0 ? 'text-[#9BA1AE]' : 'text-amber-300';

              const ultrasonicDeltaText = formatSignedDb(report.ultrasonicDeltaDb);
              const ultrasonicDeltaClass =
                report.ultrasonicDeltaDb == null ||
                Math.abs(report.ultrasonicDeltaDb) < 0.5
                  ? 'text-[#9BA1AE]'
                  : report.ultrasonicDeltaDb > 0
                    ? 'text-[#D4A853]'
                    : 'text-[#2DD4BF]';

              return (
                <>
                  {/* Objective Summary Strip */}
                  <div
                    className={`rounded-lg border px-3.5 py-2.5 flex items-start justify-between gap-3 ${
                      hasWarning
                        ? 'bg-amber-500/10 border-amber-500/25 text-amber-200'
                        : 'bg-emerald-500/10 border-emerald-500/25 text-emerald-200'
                    }`}
                  >
                    <div className="flex items-start gap-2.5 min-w-0">
                      {hasWarning ? (
                        <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0 mt-0.5" />
                      ) : (
                        <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0 mt-0.5" />
                      )}
                      <p className="text-[12px] leading-relaxed tabular-nums break-words">
                        {report.summaryVerdict || '双版本声学指标对比完成'}
                      </p>
                    </div>

                    {hasWarning && (
                      <div className="flex items-center gap-2 shrink-0 text-[11px] font-medium whitespace-nowrap">
                        {report.loudnessWarWarning && (
                          <span className="text-amber-300">响度压缩差异</span>
                        )}
                        {report.fakeHiresWarning && (
                          <span className="text-amber-300">补零/高频截断提示</span>
                        )}
                      </div>
                    )}
                  </div>

                  {/* Side-by-Side Acoustic Comparison Table */}
                  <div className="rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-x-auto">
                    <table className="w-full border-collapse text-left">
                      <thead className="bg-[#161920] border-b border-white/[0.08]">
                        <tr className="text-[11px] font-medium">
                          <th className="py-2 pl-3.5 pr-2 w-[136px] text-[#9BA1AE] whitespace-nowrap">
                            声学指标
                          </th>
                          <th className="py-2 px-2.5 text-[#D4A853] whitespace-nowrap">
                            Version A
                          </th>
                          <th className="py-2 px-2.5 text-[#2DD4BF] whitespace-nowrap">
                            Version B
                          </th>
                          <th className="py-2 pl-2.5 pr-3.5 w-[164px] text-right text-[#9BA1AE] whitespace-nowrap">
                            差值 (A − B)
                          </th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-white/[0.06] text-[12px] font-mono tabular-nums">
                        {/* Row 1: Track & Edition */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap align-top">
                            曲目与版次
                          </td>
                          <td className="py-2 px-2.5 max-w-[260px] align-top">
                            <p
                              title={trackA.title}
                              className="font-sans text-[#ECEEF2] font-medium truncate"
                            >
                              {trackA.title || '—'}
                            </p>
                            <p
                              title={trackA.editionLabel || trackA.albumTitle}
                              className="text-[11px] text-[#D4A853]/90 truncate mt-0.5"
                            >
                              {trackA.editionLabel || trackA.albumTitle || '—'}
                            </p>
                          </td>
                          <td className="py-2 px-2.5 max-w-[260px] align-top">
                            <p
                              title={trackB.title}
                              className="font-sans text-[#ECEEF2] font-medium truncate"
                            >
                              {trackB.title || '—'}
                            </p>
                            <p
                              title={trackB.editionLabel || trackB.albumTitle}
                              className="text-[11px] text-[#2DD4BF]/90 truncate mt-0.5"
                            >
                              {trackB.editionLabel || trackB.albumTitle || '—'}
                            </p>
                          </td>
                          <td className="py-2 pl-2.5 pr-3.5 text-right text-[#9BA1AE] whitespace-nowrap align-top">
                            {durDeltaText}
                          </td>
                        </tr>

                        {/* Row 2: Container Spec vs Measured Effective Bit Depth */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap align-top">
                            容器与有效位深
                          </td>
                          <td className="py-2 px-2.5 align-top">
                            <p className="text-[#ECEEF2] whitespace-nowrap">
                              {bitA.specLine}
                            </p>
                            <p className={`text-[11px] mt-0.5 ${bitA.bitToneClass}`}>
                              {bitA.bitLine}
                            </p>
                          </td>
                          <td className="py-2 px-2.5 align-top">
                            <p className="text-[#ECEEF2] whitespace-nowrap">
                              {bitB.specLine}
                            </p>
                            <p className={`text-[11px] mt-0.5 ${bitB.bitToneClass}`}>
                              {bitB.bitLine}
                            </p>
                          </td>
                          <td
                            className={`py-2 pl-2.5 pr-3.5 text-right font-medium whitespace-nowrap align-top ${bitDeltaClass}`}
                          >
                            {bitDeltaText}
                          </td>
                        </tr>

                        {/* Row 3: Dynamic Range (DR) */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap">
                            动态范围
                          </td>
                          <td
                            className={`py-2 px-2.5 font-semibold whitespace-nowrap ${resolveDrToneClass(
                              trackA.dynamicRangeDr,
                            )}`}
                          >
                            {trackA.dynamicRangeDr != null
                              ? `DR${trackA.dynamicRangeDr}`
                              : '—'}
                          </td>
                          <td
                            className={`py-2 px-2.5 font-semibold whitespace-nowrap ${resolveDrToneClass(
                              trackB.dynamicRangeDr,
                            )}`}
                          >
                            {trackB.dynamicRangeDr != null
                              ? `DR${trackB.dynamicRangeDr}`
                              : '—'}
                          </td>
                          <td
                            className={`py-2 pl-2.5 pr-3.5 text-right font-semibold whitespace-nowrap ${drDeltaClass}`}
                          >
                            {drDeltaText}
                          </td>
                        </tr>

                        {/* Row 4: Peak dBFS / RMS dBFS / Crest dB */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap align-top">
                            峰值 / 响度 / 余量
                          </td>
                          <td className="py-2 px-2.5 align-top whitespace-nowrap">
                            <p className="text-[#ECEEF2]">
                              Peak{' '}
                              {trackA.peakDbfs != null && Number.isFinite(trackA.peakDbfs)
                                ? trackA.peakDbfs.toFixed(2)
                                : '—'}{' '}
                              · RMS {formatDbfs(trackA.rmsDbfs)}
                            </p>
                            <p className="text-[11px] text-[#9BA1AE] mt-0.5">
                              Crest {formatCrestDb(trackA.crestFactorDb)}
                            </p>
                          </td>
                          <td className="py-2 px-2.5 align-top whitespace-nowrap">
                            <p className="text-[#ECEEF2]">
                              Peak{' '}
                              {trackB.peakDbfs != null && Number.isFinite(trackB.peakDbfs)
                                ? trackB.peakDbfs.toFixed(2)
                                : '—'}{' '}
                              · RMS {formatDbfs(trackB.rmsDbfs)}
                            </p>
                            <p className="text-[11px] text-[#9BA1AE] mt-0.5">
                              Crest {formatCrestDb(trackB.crestFactorDb)}
                            </p>
                          </td>
                          <td className="py-2 pl-2.5 pr-3.5 text-right align-top whitespace-nowrap">
                            <p className="text-[#ECEEF2]">
                              RMS {formatSignedDb(report.rmsDeltaDb)}
                            </p>
                            <p className="text-[11px] text-[#9BA1AE] mt-0.5">
                              Peak{' '}
                              {report.peakDeltaDb != null &&
                              Number.isFinite(report.peakDeltaDb)
                                ? `${report.peakDeltaDb > 0 ? '+' : ''}${report.peakDeltaDb.toFixed(1)}`
                                : '—'}{' '}
                              · Crest {formatSignedDb(crestDelta)}
                            </p>
                          </td>
                        </tr>

                        {/* Row 5: 0 dBFS Clipped Samples */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap">
                            0 dBFS 削波采样点
                          </td>
                          <td
                            className={`py-2 px-2.5 font-medium whitespace-nowrap ${
                              trackA.clippedSamples > 0
                                ? 'text-amber-300'
                                : 'text-emerald-300'
                            }`}
                          >
                            {trackA.clippedSamples.toLocaleString()}
                          </td>
                          <td
                            className={`py-2 px-2.5 font-medium whitespace-nowrap ${
                              trackB.clippedSamples > 0
                                ? 'text-amber-300'
                                : 'text-emerald-300'
                            }`}
                          >
                            {trackB.clippedSamples.toLocaleString()}
                          </td>
                          <td
                            className={`py-2 pl-2.5 pr-3.5 text-right font-medium whitespace-nowrap ${clippedDeltaClass}`}
                          >
                            {clippedDeltaText}
                          </td>
                        </tr>

                        {/* Row 6: Cutoff Freq / Ultrasonic Band (>22 kHz) */}
                        <tr>
                          <td className="py-2 pl-3.5 pr-2 font-sans text-[#9BA1AE] whitespace-nowrap">
                            高频截止 / 超声均值
                          </td>
                          <td className="py-2 px-2.5 whitespace-nowrap">
                            <span className="text-[#ECEEF2]">
                              {formatCutoff(trackA)}
                            </span>
                            <span className="text-[#636978]"> · </span>
                            <span className="text-[#9BA1AE]">
                              {formatUltrasonic(trackA)}
                            </span>
                          </td>
                          <td className="py-2 px-2.5 whitespace-nowrap">
                            <span className="text-[#ECEEF2]">
                              {formatCutoff(trackB)}
                            </span>
                            <span className="text-[#636978]"> · </span>
                            <span className="text-[#9BA1AE]">
                              {formatUltrasonic(trackB)}
                            </span>
                          </td>
                          <td
                            title="A 版与 B 版 >22 kHz 超声频段均值差"
                            className={`py-2 pl-2.5 pr-3.5 text-right font-medium whitespace-nowrap ${ultrasonicDeltaClass}`}
                          >
                            {ultrasonicDeltaText}
                          </td>
                        </tr>
                      </tbody>
                    </table>
                  </div>

                  {/* Calibrated Dual-Curve 48-Bin Spectrum Overlay SVG */}
                  <DualEditionSpectrumCard report={report} />
                </>
              );
            })()
          ) : null}
        </div>
      </div>
    </div>,
    document.body,
  );
};

export const EditionDiffModal: React.FC = () => {
  const editionDiffModalOpen = useAppStore((s) => s.editionDiffModalOpen);
  if (!editionDiffModalOpen) return null;
  return <EditionDiffModalContent />;
};

export default EditionDiffModal;
