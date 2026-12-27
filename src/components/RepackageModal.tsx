import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  Check,
  CheckCircle2,
  FolderOpen,
  Loader2,
  RefreshCw,
  Square,
  X,
} from 'lucide-react';
import type { RepackageExecuteResult, RepackagePreview } from '../types/ipc';
import { formatBytes, parseIpcError, tauriApi } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';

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

const MODE_LABELS: Record<string, string> = {
  dffToDsf: 'DFF 转 DSF',
  wavToFlac: 'WAV 转 FLAC',
  flacToWav: 'FLAC 转 WAV',
};

function formatModeLabel(mode: string): string {
  return MODE_LABELS[mode] ?? mode;
}

function formatStageLabel(stage?: string | null): string {
  const raw = (stage || '').trim();
  if (!raw) return '处理中';
  switch (raw.toLowerCase()) {
    case 'preparing':
    case 'reading':
      return '读取源轨';
    case 'converting':
    case 'encoding':
    case 'decoding':
    case 'repackaging':
      return '转换封装';
    case 'verifying':
    case 'hashing':
      return '校验哈希';
    case 'renaming':
    case 'committing':
      return '原子落盘';
    case 'scanning':
    case 'indexing':
      return '更新曲库';
    case 'cancelling':
    case 'cancelled':
      return '正在取消';
    case 'completed':
    case 'done':
      return '已完成';
    default:
      return raw;
  }
}

function formatHashAlgoLabel(algo?: string | null): string {
  const raw = (algo || '').trim();
  if (!raw) return 'SHA-256';
  const upper = raw.toUpperCase();
  if (upper.includes('SHA256') || upper.includes('SHA-256')) return 'SHA-256';
  if (upper.includes('MD5')) return 'PCM MD5';
  return upper;
}

function formatSizeDeltaPercent(before: number, after: number): string | null {
  if (!Number.isFinite(before) || before <= 0 || !Number.isFinite(after) || after < 0) {
    return null;
  }
  const pct = ((after - before) / before) * 100;
  const sign = pct > 0 ? '+' : '';
  return `${sign}${pct.toFixed(1)}%`;
}

function resolveProgressPercent(
  rawProgress: number | undefined,
  tracksDone: number,
  tracksTotal: number,
): number {
  const ratioPct =
    tracksTotal > 0 ? Math.min(100, Math.max(0, (tracksDone / tracksTotal) * 100)) : 0;
  if (typeof rawProgress !== 'number' || !Number.isFinite(rawProgress) || rawProgress < 0) {
    return Math.round(ratioPct);
  }
  if (rawProgress === 0) return Math.round(ratioPct);
  if (rawProgress <= 1) {
    if (tracksTotal > 0 && tracksDone >= tracksTotal) return 100;
    if (
      tracksTotal > 0 &&
      Math.abs(rawProgress * 100 - ratioPct) < Math.abs(rawProgress - ratioPct)
    ) {
      return Math.min(100, Math.max(0, Math.round(rawProgress * 100)));
    }
    if (tracksTotal === 0) {
      return Math.min(100, Math.max(0, Math.round(rawProgress * 100)));
    }
  }
  return Math.min(100, Math.max(0, Math.round(rawProgress)));
}

const RepackageModalContent: React.FC = () => {
  const repackageAlbumId = useAppStore((s) => s.repackageAlbumId);
  const repackageAlbumTitle = useAppStore((s) => s.repackageAlbumTitle);
  const repackageProgress = useAppStore((s) => s.repackageProgress);
  const closeRepackageModal = useAppStore((s) => s.closeRepackageModal);
  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const loadAlbumTracks = useAppStore((s) => s.loadAlbumTracks);
  const refreshAllLocalTracks = useAppStore((s) => s.refreshAllLocalTracks);
  const pushToast = useAppStore((s) => s.pushToast);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);

  const [preview, setPreview] = useState<RepackagePreview | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);

  const [selectedMode, setSelectedMode] = useState<string>('');
  const [selectedTrackIds, setSelectedTrackIds] = useState<Set<string>>(new Set());
  const [replaceSource, setReplaceSource] = useState(false);

  const [executing, setExecuting] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [result, setResult] = useState<RepackageExecuteResult | null>(null);

  const isRunning = executing || Boolean(repackageProgress?.running);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (!isRunning) {
      setCancelling(false);
    }
  }, [isRunning]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isRunning) {
          closeRepackageModal();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [isRunning, closeRepackageModal]);

  useEffect(() => {
    if (!repackageAlbumId) {
      setPreview(null);
      setPreviewLoading(false);
      setPreviewError(null);
      setSelectedMode('');
      setSelectedTrackIds(new Set());
      return;
    }

    let cancelled = false;
    setPreviewLoading(true);
    setPreviewError(null);
    setResult(null);

    void tauriApi
      .libraryPreviewRepackage(repackageAlbumId)
      .then((data) => {
        if (cancelled) return;
        setPreview(data);
        const initialMode = data.defaultMode || data.availableModes[0] || '';
        setSelectedMode(initialMode);
        const initialEligible = data.tracks
          .filter((t) => t.eligible && (!initialMode || t.mode === initialMode))
          .map((t) => t.trackId);
        setSelectedTrackIds(new Set(initialEligible));
        setPreviewLoading(false);
      })
      .catch((err) => {
        if (cancelled) return;
        setPreview(null);
        setPreviewLoading(false);
        setPreviewError(parseIpcError(err).message);
      });

    return () => {
      cancelled = true;
    };
  }, [repackageAlbumId, reloadTick]);

  const handleSelectMode = (mode: string) => {
    if (isRunning || mode === selectedMode) return;
    setSelectedMode(mode);
    if (preview) {
      const matchingIds = preview.tracks
        .filter((t) => t.eligible && t.mode === mode)
        .map((t) => t.trackId);
      setSelectedTrackIds(new Set(matchingIds));
    }
  };

  const visibleTracks = useMemo(() => {
    if (!preview) return [];
    if (!selectedMode) return preview.tracks;
    return preview.tracks.filter((t) => !t.eligible || t.mode === selectedMode);
  }, [preview, selectedMode]);

  const eligibleTracks = useMemo(
    () => visibleTracks.filter((t) => t.eligible),
    [visibleTracks],
  );

  const hasMultiDisc = useMemo(
    () => visibleTracks.some((t) => t.discNo > 1),
    [visibleTracks],
  );

  const selectedEligibleIds = useMemo(
    () => eligibleTracks.filter((t) => selectedTrackIds.has(t.trackId)).map((t) => t.trackId),
    [eligibleTracks, selectedTrackIds],
  );

  const selectedTotalBytes = useMemo(
    () =>
      eligibleTracks
        .filter((t) => selectedTrackIds.has(t.trackId))
        .reduce((sum, t) => sum + (t.sizeBytes || 0), 0),
    [eligibleTracks, selectedTrackIds],
  );

  const allEligibleSelected =
    eligibleTracks.length > 0 && selectedEligibleIds.length === eligibleTracks.length;

  const handleToggleAll = () => {
    if (isRunning || eligibleTracks.length === 0) return;
    if (allEligibleSelected) {
      setSelectedTrackIds(new Set());
    } else {
      setSelectedTrackIds(new Set(eligibleTracks.map((t) => t.trackId)));
    }
  };

  const handleToggleTrack = (trackId: string) => {
    if (isRunning) return;
    setSelectedTrackIds((prev) => {
      const next = new Set(prev);
      if (next.has(trackId)) {
        next.delete(trackId);
      } else {
        next.add(trackId);
      }
      return next;
    });
  };

  const handleExecute = async () => {
    if (!repackageAlbumId || !selectedMode || selectedEligibleIds.length === 0 || isRunning) {
      return;
    }
    setExecuting(true);
    setResult(null);
    try {
      const res = await tauriApi.libraryExecuteRepackage({
        albumId: repackageAlbumId,
        mode: selectedMode,
        trackIds: selectedEligibleIds,
        replaceSource,
      });

      if (res.convertedCount > 0) {
        const refreshOps: Promise<unknown>[] = [
          refreshLibrary(),
          loadAlbumTracks(repackageAlbumId),
        ];
        if (useAppStore.getState().allLocalTracks.length > 0) {
          refreshOps.push(refreshAllLocalTracks());
        }
        await Promise.allSettled(refreshOps);
      }

      useAppStore.setState({ repackageProgress: null });
      if (!mountedRef.current) return;
      setResult(res);
      setExecuting(false);

      pushToast({
        tone: res.cancelled ? 'warning' : 'success',
        title: res.cancelled ? '已停止无损重封装' : '无损重封装完成',
        description:
          res.convertedCount > 0
            ? `已转换 ${res.convertedCount} 轨 · ${formatBytes(res.bytesBefore)} → ${formatBytes(res.bytesAfter)}`
            : undefined,
      });
    } catch (err) {
      useAppStore.setState({ repackageProgress: null });
      if (!mountedRef.current) return;
      setExecuting(false);
      pushToast({
        tone: 'error',
        title: '无损重封装失败',
        description: parseIpcError(err).message,
      });
    }
  };

  const handleCancel = async () => {
    if (cancelling || repackageProgress?.cancelled) return;
    setCancelling(true);
    try {
      await tauriApi.libraryCancelRepackage();
    } catch {
      if (mountedRef.current) setCancelling(false);
    }
  };

  const tracksTotal =
    (repackageProgress?.tracksTotal && repackageProgress.tracksTotal > 0
      ? repackageProgress.tracksTotal
      : selectedEligibleIds.length) || 0;
  const rawTracksDone =
    typeof repackageProgress?.tracksDone === 'number' &&
    Number.isFinite(repackageProgress.tracksDone)
      ? Math.max(0, Math.floor(repackageProgress.tracksDone))
      : 0;
  const tracksDone = tracksTotal > 0 ? Math.min(tracksTotal, rawTracksDone) : rawTracksDone;
  const progressPct = resolveProgressPercent(
    repackageProgress?.progress,
    tracksDone,
    tracksTotal,
  );

  const subtitle =
    repackageAlbumTitle?.trim() || preview?.albumTitle?.trim() || '本地无损专辑';

  const canStart =
    !previewLoading &&
    !isRunning &&
    !result &&
    Boolean(selectedMode) &&
    selectedEligibleIds.length > 0;

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="无损重封装"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isRunning) {
          closeRepackageModal();
        }
      }}
    >
      <div className="w-full max-w-[640px] max-h-[86vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] shadow-popover overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 border-b border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight truncate">
              无损重封装
            </h3>
            <p title={subtitle} className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              {subtitle}
            </p>
          </div>

          <button
            type="button"
            onClick={closeRepackageModal}
            disabled={isRunning}
            aria-label="关闭无损重封装"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="p-4 sm:p-5 flex-1 min-h-0 overflow-y-auto space-y-4">
          {result ? (
            (() => {
              const deltaPct = formatSizeDeltaPercent(result.bytesBefore, result.bytesAfter);
              const sizeShrank = result.bytesAfter < result.bytesBefore;
              return (
                <div className="space-y-3.5">
                  {/* Result Summary Row */}
                  <div className="pb-3 border-b border-white/[0.07] flex flex-wrap items-center justify-between gap-3">
                    <div className="flex items-center gap-2 min-w-0">
                      {result.cancelled ? (
                        <AlertTriangle className="w-4 h-4 text-amber-400 shrink-0" />
                      ) : (
                        <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0" />
                      )}
                      <span className="text-[15px] font-semibold text-[#ECEEF2] tabular-nums">
                        {result.cancelled
                          ? `已取消 · 已转换 ${result.convertedCount} 轨`
                          : `已转换 ${result.convertedCount} 轨`}
                      </span>
                      {result.skippedCount > 0 && (
                        <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                          · 跳过 {result.skippedCount} 轨
                        </span>
                      )}
                    </div>

                    <div className="flex items-center gap-1.5 text-[12px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                      <span>{formatBytes(result.bytesBefore)}</span>
                      <ArrowRight className="w-3 h-3 text-[#636978]" />
                      <span className="text-[#ECEEF2]">{formatBytes(result.bytesAfter)}</span>
                      {deltaPct && (
                        <span
                          className={
                            sizeShrank ? 'text-emerald-400 font-medium' : 'text-[#9BA1AE]'
                          }
                        >
                          ({deltaPct})
                        </span>
                      )}
                    </div>
                  </div>

                  {/* Verified Outcomes Table */}
                  <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-auto max-h-[42vh]">
                    {result.outcomes.length === 0 ? (
                      <div className="py-10 text-center text-[13px] text-[#636978]">
                        本次未转换任何音轨
                      </div>
                    ) : (
                      <table className="w-full border-collapse text-left">
                        <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.07]">
                          <tr className="text-[11px] font-medium text-[#9BA1AE]">
                            <th className="py-2 pl-3 pr-2">曲目</th>
                            <th className="py-2 px-2 w-[78px] whitespace-nowrap">校验</th>
                            <th className="py-2 px-2 w-[136px] whitespace-nowrap">哈希核对</th>
                            <th className="py-2 pl-2 pr-3 w-[150px] text-right whitespace-nowrap">
                              大小变化
                            </th>
                          </tr>
                        </thead>
                        <tbody className="divide-y divide-white/[0.05] text-[12px]">
                          {result.outcomes.map((outcome, idx) => {
                            const hashMatched =
                              Boolean(outcome.verifiedOutputHash) &&
                              outcome.sourceHash.toLowerCase() ===
                                outcome.verifiedOutputHash.toLowerCase();
                            const hashPrefix = (
                              outcome.verifiedOutputHash || outcome.sourceHash || ''
                            ).slice(0, 12);
                            return (
                              <tr
                                key={`${outcome.trackId}-${idx}`}
                                className="hover:bg-white/[0.025] transition-colors"
                              >
                                <td className="py-2 pl-3 pr-2 max-w-[210px]">
                                  <p
                                    title={outcome.outputPath}
                                    className="text-[#ECEEF2] truncate"
                                  >
                                    {outcome.title}
                                  </p>
                                  {outcome.sourceReplaced && (
                                    <p className="text-[11px] text-[#636978] mt-0.5">
                                      已替换源文件
                                    </p>
                                  )}
                                </td>
                                <td className="py-2 px-2 font-mono tabular-nums text-[11px] text-[#9BA1AE] whitespace-nowrap">
                                  {formatHashAlgoLabel(outcome.hashAlgorithm)}
                                </td>
                                <td className="py-2 px-2 font-mono tabular-nums whitespace-nowrap">
                                  <span
                                    title={
                                      outcome.verifiedOutputHash
                                        ? `源哈希: ${outcome.sourceHash}\n输出哈希: ${outcome.verifiedOutputHash}`
                                        : undefined
                                    }
                                    className={`inline-flex items-center gap-1 ${
                                      hashMatched ? 'text-emerald-400' : 'text-amber-300'
                                    }`}
                                  >
                                    {hashMatched && (
                                      <Check className="w-3 h-3 shrink-0" />
                                    )}
                                    <span>{hashPrefix || '—'}</span>
                                  </span>
                                </td>
                                <td className="py-2 pl-2 pr-3 text-right font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
                                  <span>{formatBytes(outcome.bytesBefore)}</span>
                                  <span className="mx-1 text-[#636978]">→</span>
                                  <span className="text-[#ECEEF2]">
                                    {formatBytes(outcome.bytesAfter)}
                                  </span>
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
          ) : isRunning ? (
            <div className="py-8 px-2 space-y-4">
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-2 min-w-0">
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                  <span className="text-[13px] font-medium text-[#ECEEF2] truncate">
                    {formatStageLabel(repackageProgress?.stage)}
                  </span>
                </div>
                <span className="text-[12px] font-mono tabular-nums text-[#D4A853] shrink-0">
                  {tracksDone} / {tracksTotal} 轨 · {progressPct}%
                </span>
              </div>

              <div className="w-full h-1.5 rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full bg-[#D4A853] transition-all duration-200"
                  style={{ width: `${Math.max(4, progressPct)}%` }}
                />
              </div>

              <div className="space-y-1 text-[12px] text-[#9BA1AE]">
                {repackageProgress?.currentTrack && (
                  <p
                    title={repackageProgress.currentTrack}
                    className="font-mono text-[#ECEEF2] truncate"
                  >
                    {repackageProgress.currentTrack}
                  </p>
                )}
                {repackageProgress?.message && (
                  <p className="truncate">{repackageProgress.message}</p>
                )}
              </div>
            </div>
          ) : previewLoading ? (
            <div className="py-12 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
              <p className="text-[13px] text-[#9BA1AE]">正在读取专辑音轨...</p>
            </div>
          ) : previewError ? (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-3 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <div className="min-w-0">
                  <p className="text-[13px] font-medium text-rose-100">读取转换预览失败</p>
                  <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                    {previewError}
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setReloadTick((t) => t + 1)}
                className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
              >
                <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>重试</span>
              </button>
            </div>
          ) : preview ? (
            <>
              {/* Mode Selector Pills */}
              {preview.availableModes.length > 0 ? (
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-1.5">
                    {preview.availableModes.map((mode) => {
                      const active = selectedMode === mode;
                      return (
                        <button
                          key={mode}
                          type="button"
                          onClick={() => handleSelectMode(mode)}
                          className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium transition-colors ${
                            active
                              ? 'bg-[#D4A853]/15 border-[#D4A853]/35 text-[#D4A853]'
                              : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.15]'
                          }`}
                        >
                          {formatModeLabel(mode)}
                        </button>
                      );
                    })}
                  </div>

                  <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                    已选 {selectedEligibleIds.length} / {eligibleTracks.length} 轨
                    {selectedTotalBytes > 0 ? ` · ${formatBytes(selectedTotalBytes)}` : ''}
                  </span>
                </div>
              ) : (
                <div className="rounded-lg bg-[#161920] border border-white/[0.07] px-4 py-3 text-[12px] text-[#9BA1AE]">
                  当前专辑没有可无损重封装的独立 DFF、WAV 或 FLAC 音轨。
                </div>
              )}

              {/* Track Checklist Table */}
              {visibleTracks.length > 0 && (
                <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-auto max-h-[34vh]">
                  <table className="w-full border-collapse text-left">
                    <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.07]">
                      <tr className="text-[11px] font-medium text-[#9BA1AE]">
                        <th
                          className={`py-2 pl-3 pr-2 whitespace-nowrap ${
                            hasMultiDisc ? 'w-[84px]' : 'w-[64px]'
                          }`}
                        >
                          {eligibleTracks.length > 0 ? (
                            <input
                              type="checkbox"
                              checked={allEligibleSelected}
                              onChange={handleToggleAll}
                              aria-label="全选可转换音轨"
                              className="w-3.5 h-3.5 rounded accent-[#D4A853] cursor-pointer align-middle"
                            />
                          ) : (
                            <span className="font-mono">#</span>
                          )}
                        </th>
                        <th className="py-2 px-2">曲目</th>
                        <th className="py-2 px-2 w-[124px] whitespace-nowrap">格式转换</th>
                        <th className="py-2 pl-2 pr-3 w-[86px] text-right whitespace-nowrap">
                          文件大小
                        </th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-white/[0.05] text-[12px]">
                      {visibleTracks.map((track, idx) => {
                        const trackNoText = hasMultiDisc
                          ? `${track.discNo}-${String(track.trackNo).padStart(2, '0')}`
                          : String(track.trackNo).padStart(2, '0');
                        const checked = track.eligible && selectedTrackIds.has(track.trackId);
                        return (
                          <tr
                            key={`${track.trackId}-${idx}`}
                            onClick={() => {
                              if (track.eligible) handleToggleTrack(track.trackId);
                            }}
                            className={`transition-colors ${
                              track.eligible
                                ? 'cursor-pointer hover:bg-white/[0.025]'
                                : 'opacity-55'
                            }`}
                          >
                            <td
                              className="py-2 pl-3 pr-2 font-mono tabular-nums text-[#636978] whitespace-nowrap"
                              onClick={(e) => e.stopPropagation()}
                            >
                              <div className="inline-flex items-center gap-2 whitespace-nowrap">
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  disabled={!track.eligible}
                                  onChange={() => handleToggleTrack(track.trackId)}
                                  aria-label={`选择 ${track.title}`}
                                  className="w-3.5 h-3.5 rounded accent-[#D4A853] cursor-pointer disabled:cursor-not-allowed shrink-0"
                                />
                                <span className="whitespace-nowrap">{trackNoText}</span>
                              </div>
                            </td>
                            <td className="py-2 px-2 max-w-[260px]">
                              <p
                                title={track.sourcePath}
                                className="text-[#ECEEF2] truncate"
                              >
                                {track.title || `Track ${trackNoText}`}
                              </p>
                              {!track.eligible && track.skipReason && (
                                <p className="text-[11px] text-[#636978] truncate mt-0.5">
                                  {track.skipReason}
                                </p>
                              )}
                            </td>
                            <td className="py-2 px-2 font-mono tabular-nums whitespace-nowrap">
                              {track.eligible ? (
                                <span className="inline-flex items-center gap-1 text-[#9BA1AE]">
                                  <span>{track.sourceFormat.toUpperCase()}</span>
                                  <ArrowRight className="w-3 h-3 text-[#636978]" />
                                  <span className="text-[#D4A853] font-medium">
                                    {track.targetFormat.toUpperCase()}
                                  </span>
                                </span>
                              ) : (
                                <span className="text-[#636978]">
                                  {track.sourceFormat.toUpperCase() || '—'}
                                </span>
                              )}
                            </td>
                            <td className="py-2 pl-2 pr-3 text-right font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
                              {track.sizeBytes > 0 ? formatBytes(track.sizeBytes) : '—'}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )}

              {/* Replace Source Checkbox */}
              {preview.availableModes.length > 0 && (
                <label className="flex items-start gap-2.5 rounded-lg bg-[#161920]/70 border border-white/[0.07] px-3.5 py-2.5 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={replaceSource}
                    onChange={(e) => setReplaceSource(e.target.checked)}
                    className="mt-0.5 w-3.5 h-3.5 rounded accent-[#D4A853] cursor-pointer shrink-0"
                  />
                  <div className="min-w-0">
                    <span className="block text-[13px] font-medium text-[#ECEEF2]">
                      校验通过后替换源文件
                    </span>
                    <span className="block text-[12px] text-[#9BA1AE] mt-0.5 leading-snug">
                      默认保留源文件，转换后逐位哈希核对通过才落盘
                    </span>
                  </div>
                </label>
              )}
            </>
          ) : null}
        </div>

        {/* Footer */}
        <div className="px-5 py-3 bg-[#0C0D10]/70 border-t border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0">
            {result && preview?.folderPath && (
              <button
                type="button"
                onClick={() => void tauriApi.systemOpenFolder(preview.folderPath)}
                className="px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors"
              >
                <FolderOpen className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                <span>打开目录</span>
              </button>
            )}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {isRunning ? (
              <button
                type="button"
                disabled={cancelling || Boolean(repackageProgress?.cancelled)}
                onClick={() => void handleCancel()}
                className="px-3.5 py-1.5 rounded-lg bg-rose-500/15 hover:bg-rose-500/25 border border-rose-500/35 text-rose-200 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <Square className="w-3 h-3 shrink-0" />
                <span>{cancelling || repackageProgress?.cancelled ? '正在取消...' : '取消'}</span>
              </button>
            ) : result ? (
              <button
                type="button"
                onClick={closeRepackageModal}
                className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold transition-colors"
              >
                完成
              </button>
            ) : (
              <>
                <button
                  type="button"
                  onClick={closeRepackageModal}
                  className="px-3.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.07] text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={!canStart}
                  onClick={() => void handleExecute()}
                  className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
                >
                  开始转换
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};

export const RepackageModal: React.FC = () => {
  const repackageModalOpen = useAppStore((s) => s.repackageModalOpen);
  if (!repackageModalOpen) return null;
  return <RepackageModalContent />;
};
