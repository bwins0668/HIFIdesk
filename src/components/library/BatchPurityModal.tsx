import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  Download,
  FolderOpen,
  Loader2,
  Play,
  RefreshCw,
  Search,
  Square,
  X,
} from 'lucide-react';
import type { BatchPurityItem, BatchPurityReport } from '../../types/ipc';
import {
  formatAudioSpec,
  parseIpcError,
  pickFolder,
  tauriApi,
} from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';
import { VirtualTable } from '../VirtualList';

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

export interface BatchPurityModalProps {
  open: boolean;
  albumIds?: string[] | null;
  titleHint?: string;
  onClose: () => void;
  onLocateAlbum?: (albumId: string) => void;
}

type PurityFilterTab = 'all' | 'anomalies' | 'upsample' | 'padded' | 'clippedOrCorrupted';

function resolveProgressPct(
  rawProgress: number | undefined,
  done: number,
  total: number,
): number {
  const ratioPct = total > 0 ? Math.min(100, Math.max(0, (done / total) * 100)) : 0;
  if (typeof rawProgress !== 'number' || !Number.isFinite(rawProgress) || rawProgress <= 0) {
    return Math.round(ratioPct);
  }
  if (rawProgress <= 1) {
    if (total > 0 && done >= total) return 100;
    if (total > 0 && Math.abs(rawProgress * 100 - ratioPct) < Math.abs(rawProgress - ratioPct)) {
      return Math.min(100, Math.max(0, Math.round(rawProgress * 100)));
    }
    if (total === 0) {
      return Math.min(100, Math.max(0, Math.round(rawProgress * 100)));
    }
  }
  return Math.min(100, Math.max(0, Math.round(rawProgress)));
}

function formatAuditDateStamp(): string {
  const now = new Date();
  const y = now.getFullYear();
  const m = String(now.getMonth() + 1).padStart(2, '0');
  const d = String(now.getDate()).padStart(2, '0');
  const hh = String(now.getHours()).padStart(2, '0');
  const mm = String(now.getMinutes()).padStart(2, '0');
  return `${y}-${m}-${d}-${hh}${mm}`;
}

function joinExportPath(dir: string, filename: string): string {
  const trimmed = dir.replace(/[\\/]+$/, '');
  const sep = trimmed.includes('\\') ? '\\' : '/';
  return `${trimmed}${sep}${filename}`;
}

function isDsdItem(item: BatchPurityItem): boolean {
  const fmt = (item.format || '').trim().toUpperCase();
  return (
    item.purityVerdict === 'dsd1Bit' ||
    item.spectrumVerdict === 'dsdNative1Bit' ||
    fmt.includes('DSD') ||
    fmt === 'DSF' ||
    fmt === 'DFF'
  );
}

function isSuspectedUpsample(item: BatchPurityItem): boolean {
  return (
    item.anomalyKind === 'suspectedUpsample' ||
    item.spectrumVerdict === 'suspectedUpsample'
  );
}

function isPaddedContainer(item: BatchPurityItem): boolean {
  if (isDsdItem(item)) return false;
  return (
    item.anomalyKind === 'paddedBitDepth' ||
    item.purityVerdict === 'paddedContainer' ||
    (item.containerBitDepth > 0 &&
      item.effectiveBitDepth > 0 &&
      item.effectiveBitDepth < item.containerBitDepth)
  );
}

function isClippedOrCorrupted(item: BatchPurityItem): boolean {
  return (
    item.anomalyKind === 'clipped' ||
    item.anomalyKind === 'corrupted' ||
    item.anomalyKind === 'lossy' ||
    item.purityVerdict === 'corrupted'
  );
}

function resolveVerdictBadge(item: BatchPurityItem): {
  label: string;
  pillClass: string;
} {
  const custom = (item.summaryLabel || '').trim();
  if (item.anomalyKind === 'corrupted' || item.purityVerdict === 'corrupted') {
    return {
      label: custom || '数据流损坏',
      pillClass: 'bg-rose-500/12 border-rose-500/30 text-rose-300',
    };
  }
  if (item.anomalyKind === 'clipped') {
    return {
      label: custom || `削波 ${item.clippedSamples.toLocaleString()} 采样`,
      pillClass: 'bg-rose-500/12 border-rose-500/30 text-rose-300',
    };
  }
  if (item.anomalyKind === 'lossy') {
    return {
      label: custom || '疑似有损转码',
      pillClass: 'bg-amber-500/12 border-amber-500/30 text-amber-300',
    };
  }
  if (isSuspectedUpsample(item)) {
    return {
      label: custom || '疑似升频',
      pillClass: 'bg-amber-500/12 border-amber-500/30 text-amber-300',
    };
  }
  if (isPaddedContainer(item)) {
    const zeroBits =
      item.containerBitDepth > 0 &&
      item.effectiveBitDepth > 0 &&
      item.effectiveBitDepth < item.containerBitDepth
        ? item.containerBitDepth - item.effectiveBitDepth
        : 0;
    return {
      label: zeroBits > 0 ? `低 ${zeroBits} 位补零` : custom || '低位补零',
      pillClass: 'bg-amber-500/12 border-amber-500/30 text-amber-300',
    };
  }
  if (isDsdItem(item)) {
    return {
      label: custom || '1-bit DSD 原生',
      pillClass: 'bg-emerald-500/10 border-emerald-500/25 text-emerald-300',
    };
  }
  return {
    label: custom || '无损正常',
    pillClass: 'bg-emerald-500/10 border-emerald-500/25 text-emerald-300',
  };
}

export const BatchPurityModal: React.FC<BatchPurityModalProps> = ({
  open,
  albumIds,
  titleHint,
  onClose,
  onLocateAlbum,
}) => {
  const batchPurityProgress = useAppStore((s) => s.batchPurityProgress);
  const singlePurityModalOpen = useAppStore((s) => s.purityModalOpen);
  const inspectTrackPurity = useAppStore((s) => s.inspectTrackPurity);
  const setFocusLibraryAlbumId = useAppStore((s) => s.setFocusLibraryAlbumId);
  const pushToast = useAppStore((s) => s.pushToast);

  const [samplePerAlbum, setSamplePerAlbum] = useState(true);
  const [runningLocal, setRunningLocal] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [exportingCsv, setExportingCsv] = useState(false);
  const [lastExportedPath, setLastExportedPath] = useState<string | null>(null);
  const [report, setReport] = useState<BatchPurityReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [filterTab, setFilterTab] = useState<PurityFilterTab>('all');
  const [searchQuery, setSearchQuery] = useState('');

  const mountedRef = useRef(true);
  const modalRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const scopedAlbumIds = useMemo(
    () => (albumIds && albumIds.length > 0 ? [...albumIds] : null),
    [albumIds],
  );
  const scopeKey = useMemo(
    () => (scopedAlbumIds ? scopedAlbumIds.join('|') : '__ALL__'),
    [scopedAlbumIds],
  );

  const isScanning = runningLocal || Boolean(batchPurityProgress?.running);

  useEffect(() => {
    if (!isScanning) {
      setCancelling(false);
    }
  }, [isScanning]);

  useEffect(() => {
    if (!open) return;
    setError(null);
    setLastExportedPath(null);
  }, [open, scopeKey]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current) || singlePurityModalOpen) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isScanning) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, isScanning, singlePurityModalOpen, onClose]);

  const handleStartAudit = useCallback(async () => {
    if (isScanning) return;
    setRunningLocal(true);
    setCancelling(false);
    setError(null);
    setLastExportedPath(null);
    try {
      const res = await tauriApi.libraryRunBatchPurity(scopedAlbumIds, samplePerAlbum);
      if (!mountedRef.current) return;
      setReport(res);
      const totalAnomalies =
        res.upsampleCount + res.paddedCount + res.clippedCount + res.corruptedCount;
      setFilterTab(totalAnomalies > 0 ? 'anomalies' : 'all');
      pushToast({
        tone: res.cancelled ? 'info' : totalAnomalies > 0 ? 'warning' : 'success',
        title: res.cancelled ? '批量音源检测已停止' : '批量音源检测完成',
        description: `已检测 ${res.scannedTracks} 首 · 正常 ${res.cleanCount} 首 · 疑似升频 ${res.upsampleCount} · 低位补零 ${res.paddedCount} · 削波/损坏 ${res.clippedCount + res.corruptedCount}`,
      });
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      setError(parsed.message);
      pushToast({
        tone: 'error',
        title: '批量音源检测失败',
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setRunningLocal(false);
      }
    }
  }, [isScanning, pushToast, samplePerAlbum, scopedAlbumIds]);

  const handleCancelAudit = async () => {
    if (!isScanning || cancelling) return;
    setCancelling(true);
    try {
      await tauriApi.libraryCancelBatchPurity();
    } catch {
      if (mountedRef.current) {
        setCancelling(false);
      }
    }
  };

  const handleExportCsv = async () => {
    if (exportingCsv || isScanning || !report || report.items.length === 0) return;
    setExportingCsv(true);
    try {
      const dir = await pickFolder('选择 CSV 报告导出目录');
      if (!dir || !dir.trim()) return;
      const filename = `HiResDesk-Audio-Check-${formatAuditDateStamp()}.csv`;
      const targetPath = joinExportPath(dir.trim(), filename);
      const savedPath = await tauriApi.libraryExportBatchPurityCsv(report.items, targetPath);
      if (!mountedRef.current) return;
      const finalPath = savedPath || targetPath;
      setLastExportedPath(finalPath);
      pushToast({
        tone: 'success',
        title: '已导出音源检测 CSV 报告',
        description: finalPath,
      });
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      pushToast({
        tone: 'error',
        title: '导出 CSV 报告失败',
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setExportingCsv(false);
      }
    }
  };

  const handleLocateAlbum = (albumId: string) => {
    if (onLocateAlbum) {
      onLocateAlbum(albumId);
    } else {
      setFocusLibraryAlbumId(albumId);
    }
    if (!isScanning) {
      onClose();
    }
  };

  const allItems = report?.items ?? [];

  const tabCounts = useMemo(() => {
    let anomalies = 0;
    let upsample = 0;
    let padded = 0;
    let clippedOrCorrupted = 0;
    for (const item of allItems) {
      if (item.anomalyKind !== 'clean') anomalies += 1;
      if (isSuspectedUpsample(item)) upsample += 1;
      if (isPaddedContainer(item)) padded += 1;
      if (isClippedOrCorrupted(item)) clippedOrCorrupted += 1;
    }
    return {
      all: allItems.length,
      anomalies,
      upsample,
      padded,
      clippedOrCorrupted,
    };
  }, [allItems]);

  const filteredItems = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return allItems.filter((item) => {
      if (filterTab === 'anomalies' && item.anomalyKind === 'clean') return false;
      if (filterTab === 'upsample' && !isSuspectedUpsample(item)) return false;
      if (filterTab === 'padded' && !isPaddedContainer(item)) return false;
      if (filterTab === 'clippedOrCorrupted' && !isClippedOrCorrupted(item)) return false;
      if (q) {
        const hay =
          `${item.albumTitle} ${item.artist} ${item.trackTitle} ${item.format} ${item.summaryLabel}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [allItems, filterTab, searchQuery]);

  const progressDone = batchPurityProgress?.done ?? 0;
  const progressTotal = batchPurityProgress?.total ?? 0;
  const progressAnomalies = batchPurityProgress?.anomaliesFound ?? 0;
  const progressPct = resolveProgressPct(
    batchPurityProgress?.progress,
    progressDone,
    progressTotal,
  );

  const clippedAndCorruptedTotal = report
    ? report.clippedCount + report.corruptedCount
    : 0;

  if (!open) return null;

  const filterTabs: ReadonlyArray<{
    key: PurityFilterTab;
    label: string;
    count: number;
  }> = [
    { key: 'all', label: '全部', count: tabCounts.all },
    { key: 'anomalies', label: '仅异常', count: tabCounts.anomalies },
    { key: 'upsample', label: '疑似升频', count: tabCounts.upsample },
    { key: 'padded', label: '低位补零', count: tabCounts.padded },
    { key: 'clippedOrCorrupted', label: '削波或损坏', count: tabCounts.clippedOrCorrupted },
  ];

  const subtitleText = titleHint?.trim()
    ? `${titleHint.trim()} · 检测频谱截止频率、有效位深与数据流完整性`
    : '检测频谱截止频率、有效位深、动态范围与峰值电平';

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="批量音源检测"
      className="fixed inset-0 z-[55] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isScanning) {
          onClose();
        }
      }}
    >
      <div className="w-full max-w-[1060px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-popover flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-b border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2.5">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight">
                批量音源检测
              </h3>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                {scopedAlbumIds ? `已选 ${scopedAlbumIds.length} 张专辑` : '全库范围'}
              </span>
            </div>
            <p title={subtitleText} className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              {subtitleText}
            </p>
          </div>

          {/* Right Header Controls */}
          <div className="flex flex-wrap items-center gap-2 shrink-0">
            <div className="inline-flex rounded-lg bg-[#121419] border border-white/[0.08] p-0.5">
              <button
                type="button"
                disabled={isScanning}
                onClick={() => setSamplePerAlbum(true)}
                title="每张专辑抽取至多 2 首曲目进行抽样检测"
                className={`px-2.5 py-1 rounded-md text-[12px] font-medium transition-colors disabled:opacity-50 ${
                  samplePerAlbum
                    ? 'bg-[#D4A853]/18 text-[#D4A853] border border-[#D4A853]/30'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] border border-transparent'
                }`}
              >
                按专辑抽检
              </button>
              <button
                type="button"
                disabled={isScanning}
                onClick={() => setSamplePerAlbum(false)}
                title="检测范围内全部独立音频文件"
                className={`px-2.5 py-1 rounded-md text-[12px] font-medium transition-colors disabled:opacity-50 ${
                  !samplePerAlbum
                    ? 'bg-[#D4A853]/18 text-[#D4A853] border border-[#D4A853]/30'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2] border border-transparent'
                }`}
              >
                全曲逐轨检测
              </button>
            </div>

            {isScanning ? (
              <button
                type="button"
                disabled={cancelling}
                onClick={() => void handleCancelAudit()}
                className="px-3.5 py-1.5 rounded-lg bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
              >
                <Square className="w-3.5 h-3.5 fill-current" />
                <span>{cancelling ? '正在停止...' : '停止检测'}</span>
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void handleStartAudit()}
                className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors"
              >
                <Play className="w-3.5 h-3.5 fill-current" />
                <span>开始检测</span>
              </button>
            )}

            <button
              type="button"
              disabled={isScanning || exportingCsv || allItems.length === 0}
              onClick={() => void handleExportCsv()}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              {exportingCsv ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
              ) : (
                <Download className="w-3.5 h-3.5 text-[#D4A853]" />
              )}
              <span>导出 CSV</span>
            </button>

            <button
              type="button"
              onClick={onClose}
              disabled={isScanning}
              aria-label="关闭批量音源检测"
              className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="flex-1 min-h-0 flex flex-col p-4 sm:p-5 gap-3 overflow-y-auto">
          {/* Live Scan Progress Bar */}
          {isScanning && (
            <div className="rounded-lg bg-[#161920] border border-[#D4A853]/30 px-4 py-3 space-y-2 shrink-0">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 min-w-0 flex-1">
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                  <span
                    title={batchPurityProgress?.currentTitle || undefined}
                    className="text-[13px] font-medium text-[#ECEEF2] truncate"
                  >
                    {batchPurityProgress?.currentTitle?.trim()
                      ? `正在检测：${batchPurityProgress.currentTitle}`
                      : '正在分析频谱与有效位深...'}
                  </span>
                </div>

                <div className="flex items-center gap-2.5 font-mono tabular-nums text-[12px] shrink-0">
                  <span className="text-[#ECEEF2]">
                    {progressDone} / {progressTotal || '—'} ·{' '}
                    <span
                      className={
                        progressAnomalies > 0 ? 'text-amber-300 font-semibold' : 'text-emerald-300'
                      }
                    >
                      {progressAnomalies} 项异常
                    </span>
                  </span>
                  <span className="text-[#D4A853] font-semibold w-10 text-right">
                    {progressPct}%
                  </span>
                </div>
              </div>

              <div className="h-1.5 w-full rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full rounded-full bg-[#D4A853] transition-all duration-150"
                  style={{ width: `${progressPct}%` }}
                />
              </div>
            </div>
          )}

          {/* Error Banner */}
          {error && (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-2.5 flex items-start justify-between gap-3 text-rose-200 shrink-0">
              <div className="flex items-start gap-2.5 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <p className="text-[12px] leading-relaxed break-words">{error}</p>
              </div>
              {!isScanning && (
                <button
                  type="button"
                  onClick={() => void handleStartAudit()}
                  className="px-2.5 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              )}
            </div>
          )}

          {/* Flattened Summary Stat Strip */}
          <div className="grid grid-cols-2 sm:grid-cols-5 divide-y sm:divide-y-0 sm:divide-x divide-white/[0.06] rounded-lg bg-[#0C0D10]/70 border border-white/[0.06] font-mono tabular-nums shrink-0">
            <div className="px-4 py-2.5">
              <p className="text-[11px] font-sans text-[#9BA1AE]">已检音轨</p>
              <p className="mt-1 text-[18px] font-semibold text-[#ECEEF2]">
                {report ? report.scannedTracks : isScanning ? progressDone : 0}
              </p>
            </div>

            <div className="px-4 py-2.5">
              <p className="text-[11px] font-sans text-[#9BA1AE]">无损正常</p>
              <p className="mt-1 text-[18px] font-semibold text-emerald-300">
                {report ? report.cleanCount : 0}
              </p>
            </div>

            <div className="px-4 py-2.5">
              <p className="text-[11px] font-sans text-[#9BA1AE]">疑似升频</p>
              <p
                className={`mt-1 text-[18px] font-semibold ${
                  (report?.upsampleCount ?? 0) > 0 ? 'text-amber-300' : 'text-[#636978]'
                }`}
              >
                {report ? report.upsampleCount : 0}
              </p>
            </div>

            <div className="px-4 py-2.5">
              <p className="text-[11px] font-sans text-[#9BA1AE]">低位补零</p>
              <p
                className={`mt-1 text-[18px] font-semibold ${
                  (report?.paddedCount ?? 0) > 0 ? 'text-amber-300' : 'text-[#636978]'
                }`}
              >
                {report ? report.paddedCount : 0}
              </p>
            </div>

            <div className="px-4 py-2.5">
              <div className="flex items-center justify-between gap-1">
                <p className="text-[11px] font-sans text-[#9BA1AE]">削波 / 损坏</p>
                {report && clippedAndCorruptedTotal > 0 && (
                  <span className="text-[11px] text-rose-300/80">
                    {report.clippedCount} / {report.corruptedCount}
                  </span>
                )}
              </div>
              <p
                className={`mt-1 text-[18px] font-semibold ${
                  clippedAndCorruptedTotal > 0 ? 'text-rose-300' : 'text-[#636978]'
                }`}
              >
                {clippedAndCorruptedTotal}
              </p>
            </div>
          </div>

          {/* Filter Tabs & Search Strip */}
          <div className="flex flex-wrap items-center justify-between gap-2.5 shrink-0">
            <div className="flex flex-wrap items-center gap-1.5">
              {filterTabs.map((tabItem) => {
                const active = filterTab === tabItem.key;
                return (
                  <button
                    key={tabItem.key}
                    type="button"
                    onClick={() => setFilterTab(tabItem.key)}
                    className={`px-2.5 py-1 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                      active
                        ? 'bg-[#D4A853]/15 border-[#D4A853]/40 text-[#D4A853]'
                        : 'bg-[#161920] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2]'
                    }`}
                  >
                    <span>{tabItem.label}</span>
                    <span className="text-[11px] font-mono tabular-nums opacity-80">
                      {tabItem.count}
                    </span>
                  </button>
                );
              })}
            </div>

            <div className="relative w-full sm:w-[240px]">
              <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
              <input
                type="text"
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="筛选专辑、艺人或曲目..."
                className="w-full rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 pl-8 pr-7 py-1.5 text-[12px] text-[#ECEEF2] placeholder-[#636978] focus:outline-none transition-colors"
              />
              {searchQuery && (
                <button
                  type="button"
                  onClick={() => setSearchQuery('')}
                  aria-label="清空筛选词"
                  className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              )}
            </div>
          </div>

          {/* Virtualized Result Table */}
          <div className="flex-1 min-h-[170px] rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-hidden flex flex-col">
            {!report && !isScanning ? (
              <div className="flex-1 py-12 px-6 flex flex-col items-center justify-center text-center gap-1.5">
                <p className="text-[13px] font-medium text-[#ECEEF2]">
                  点击右上角「开始检测」分析曲库音源规格
                </p>
                <p className="text-[12px] text-[#9BA1AE] max-w-[420px] leading-relaxed">
                  检测音频有效位深、动态范围、峰值电平与高频截止频率。
                </p>
              </div>
            ) : !report && isScanning ? (
              <div className="flex-1 py-12 px-6 flex flex-col items-center justify-center text-center gap-2.5">
                <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                <p className="text-[13px] text-[#ECEEF2]">
                  正在解码音频并分析频谱与有效位深...
                </p>
              </div>
            ) : (
              <VirtualTable<BatchPurityItem>
                items={filteredItems}
                rowHeight={54}
                colSpan={7}
                resetScrollKey={`${filterTab}:${searchQuery}`}
                className="flex-1 min-h-[170px] overflow-auto"
                theadClassName="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.08]"
                emptyState={
                  <div className="py-10 px-4 flex flex-col items-center justify-center gap-2 text-center">
                    <CheckCircle2 className="w-5 h-5 text-emerald-400" />
                    <p className="text-[12px] text-[#9BA1AE]">
                      当前筛选条件下没有匹配的记录
                    </p>
                  </div>
                }
                header={
                  <tr className="text-[11px] font-medium text-[#9BA1AE]">
                    <th className="py-2.5 pl-3.5 pr-2 text-left">曲目 / 专辑</th>
                    <th className="py-2.5 px-2 whitespace-nowrap w-[138px] text-left">文件规格</th>
                    <th className="py-2.5 px-2 whitespace-nowrap w-[172px] text-left">位深</th>
                    <th className="py-2.5 px-2 whitespace-nowrap w-[72px] text-center">动态范围</th>
                    <th className="py-2.5 px-2 whitespace-nowrap w-[88px] text-right">
                      高频截止
                    </th>
                    <th className="py-2.5 px-2 whitespace-nowrap w-[140px] text-left">检测结果</th>
                    <th className="py-2.5 pl-2 pr-3.5 whitespace-nowrap w-[144px] text-right">
                      操作
                    </th>
                  </tr>
                }
                renderRow={(item) => {
                  const specLabel = formatAudioSpec(
                    item.sampleRate,
                    item.containerBitDepth,
                    item.format,
                  );
                  const isDsd = isDsdItem(item);
                  const paddedBits =
                    !isDsd &&
                    item.containerBitDepth > 0 &&
                    item.effectiveBitDepth > 0 &&
                    item.effectiveBitDepth < item.containerBitDepth;
                  const paddedZeroBits = paddedBits
                    ? item.containerBitDepth - item.effectiveBitDepth
                    : 0;
                  const paddingDiag = paddedBits
                    ? `容器 ${item.containerBitDepth}-bit / 实测有效 ${item.effectiveBitDepth}-bit（低 ${paddedZeroBits} 位补零）`
                    : null;
                  const bitDepthText = isDsd
                    ? '1-bit DSD'
                    : paddedBits
                      ? `容器 ${item.containerBitDepth}-bit / 有效 ${item.effectiveBitDepth}-bit`
                      : item.containerBitDepth > 0
                        ? `${item.containerBitDepth}-bit`
                        : item.effectiveBitDepth > 0
                          ? `${item.effectiveBitDepth}-bit`
                          : '—';

                  const drText =
                    item.dynamicRangeDr != null && Number.isFinite(item.dynamicRangeDr)
                      ? `DR${item.dynamicRangeDr}`
                      : '—';
                  const drClass =
                    item.dynamicRangeDr == null
                      ? 'text-[#636978]'
                      : item.dynamicRangeDr >= 11
                        ? 'text-emerald-300'
                        : item.dynamicRangeDr <= 7
                          ? 'text-amber-300'
                          : 'text-[#9BA1AE]';

                  const cutoffText =
                    item.cutoffFreqHz != null && item.cutoffFreqHz > 0
                      ? `${(item.cutoffFreqHz / 1000).toFixed(1)} kHz`
                      : isDsd
                        ? '1-bit DSD'
                        : '—';

                  const verdict = resolveVerdictBadge(item);
                  const isAnomalyRow = item.anomalyKind !== 'clean' || paddedBits;
                  const verdictTooltip = paddingDiag
                    ? paddingDiag
                    : item.clippedSamples > 0
                      ? `峰值电平削波采样：${item.clippedSamples.toLocaleString()}`
                      : verdict.label;

                  return (
                    <tr
                      key={`${item.trackId}-${item.filePath}`}
                      style={{ height: 54 }}
                      className={`border-b border-white/[0.05] transition-colors ${
                        isAnomalyRow
                          ? 'bg-amber-500/[0.025] hover:bg-white/[0.04]'
                          : 'hover:bg-white/[0.03]'
                      }`}
                    >
                      {/* Track + Album */}
                      <td className="py-1.5 pl-3.5 pr-2 max-w-[240px]">
                        <p
                          title={item.trackTitle || item.filePath}
                          className="text-[13px] font-medium text-[#ECEEF2] truncate leading-tight"
                        >
                          {item.trackTitle || '未命名音轨'}
                        </p>
                        <p
                          title={`${item.artist || '未知艺人'} · ${item.albumTitle || '未知专辑'} (${item.filePath})`}
                          className="text-[11px] text-[#9BA1AE] truncate mt-0.5 leading-tight"
                        >
                          {item.artist || '未知艺人'} · {item.albumTitle || '未知专辑'}
                        </p>
                      </td>

                      {/* Read-only Audio Spec (plain mono text, no pill border) */}
                      <td
                        title={specLabel}
                        className="py-1.5 px-2 whitespace-nowrap font-mono tabular-nums text-[11px] text-[#9BA1AE]"
                      >
                        {specLabel}
                      </td>

                      {/* Container / Effective Bit Depth */}
                      <td
                        title={paddingDiag || bitDepthText}
                        className={`py-1.5 px-2 whitespace-nowrap font-mono tabular-nums text-[11px] ${
                          paddedBits
                            ? 'text-amber-300 font-medium'
                            : 'text-[#9BA1AE]'
                        }`}
                      >
                        {bitDepthText}
                      </td>

                      {/* Dynamic Range */}
                      <td
                        title={
                          item.dynamicRangeDr != null
                            ? `动态范围 DR${item.dynamicRangeDr}`
                            : undefined
                        }
                        className={`py-1.5 px-2 whitespace-nowrap text-center font-mono tabular-nums text-[11px] ${drClass}`}
                      >
                        {drText}
                      </td>

                      {/* Cutoff Frequency */}
                      <td
                        className={`py-1.5 px-2 whitespace-nowrap text-right font-mono tabular-nums text-[11px] ${
                          isSuspectedUpsample(item)
                            ? 'text-amber-300 font-medium'
                            : 'text-[#9BA1AE]'
                        }`}
                      >
                        {cutoffText}
                      </td>

                      {/* Single Verdict Status Badge */}
                      <td className="py-1.5 px-2 whitespace-nowrap">
                        <span
                          title={verdictTooltip}
                          className={`inline-flex items-center px-2 py-0.5 rounded border text-[11px] font-medium tabular-nums max-w-[136px] truncate ${verdict.pillClass}`}
                        >
                          <span className="truncate">{verdict.label}</span>
                        </span>
                      </td>

                      {/* Actions */}
                      <td className="py-1.5 pl-2 pr-3.5 whitespace-nowrap text-right">
                        <div className="inline-flex items-center justify-end gap-1.5">
                          <button
                            type="button"
                            onClick={() =>
                              void inspectTrackPurity(item.filePath, item.trackTitle)
                            }
                            title="查看单曲频谱、有效位深与峰值电平"
                            className="px-2 py-1 rounded bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[11px] text-[#ECEEF2] transition-colors"
                          >
                            频谱详情
                          </button>

                          <button
                            type="button"
                            onClick={() => handleLocateAlbum(item.albumId)}
                            title="在本地曲库中定位该专辑"
                            className="px-2 py-1 rounded bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors"
                          >
                            定位专辑
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                }}
              />
            )}
          </div>
        </div>

        {/* Footer */}
        <div className="px-5 py-3 bg-[#0C0D10] border-t border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0 text-[12px] text-[#9BA1AE] font-mono tabular-nums">
            {lastExportedPath ? (
              <div className="flex items-center gap-2 min-w-0">
                <span className="text-emerald-300 font-sans">CSV 已导出：</span>
                <span title={lastExportedPath} className="truncate max-w-[440px] text-[#ECEEF2]">
                  {lastExportedPath}
                </span>
                <button
                  type="button"
                  onClick={() => {
                    const lastSep = Math.max(
                      lastExportedPath.lastIndexOf('\\'),
                      lastExportedPath.lastIndexOf('/'),
                    );
                    const folder =
                      lastSep > 0 ? lastExportedPath.slice(0, lastSep) : lastExportedPath;
                    void tauriApi.systemOpenFolder(folder);
                  }}
                  className="px-2 py-0.5 rounded bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[11px] font-sans text-[#D4A853] inline-flex items-center gap-1 shrink-0"
                >
                  <FolderOpen className="w-3 h-3" />
                  <span>打开目录</span>
                </button>
              </div>
            ) : report ? (
              <span>
                显示 {filteredItems.length} / {allItems.length} 条记录
                {report.cancelled ? '（已停止）' : ''}
              </span>
            ) : (
              <span className="font-sans text-[#636978]">
                {scopedAlbumIds ? `当前范围：已选 ${scopedAlbumIds.length} 张专辑` : '当前范围：全库专辑'}
              </span>
            )}
          </div>

          <button
            type="button"
            disabled={isScanning}
            onClick={onClose}
            className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            关闭
          </button>
        </div>
      </div>
    </div>
  );
};

export default BatchPurityModal;
