import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  Check,
  FileAudio,
  FolderOpen,
  Loader2,
  Scissors,
  Square,
  X,
} from 'lucide-react';
import { formatDuration, pickFolder, tauriApi } from '../api/tauri';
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

function extractBasename(filePath?: string | null): string | null {
  if (!filePath) return null;
  const trimmed = filePath.trim();
  if (!trimmed) return null;
  const segments = trimmed.split(/[\\/]+/).filter(Boolean);
  return segments.length > 0 ? segments[segments.length - 1] : trimmed;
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

const CueSplitModalContent: React.FC = () => {
  const cueSplitPreview = useAppStore((s) => s.cueSplitPreview);
  const cueSplitLoading = useAppStore((s) => s.cueSplitLoading);
  const cueSplitRunning = useAppStore((s) => s.cueSplitRunning);
  const cueSplitProgress = useAppStore((s) => s.cueSplitProgress);
  const closeCueSplitModal = useAppStore((s) => s.closeCueSplitModal);
  const executeCueSplit = useAppStore((s) => s.executeCueSplit);
  const cancelCueSplit = useAppStore((s) => s.cancelCueSplit);

  const [customOutputDir, setCustomOutputDir] = useState<string | null>(null);
  const [autoImport, setAutoImport] = useState(true);
  const [pickingFolder, setPickingFolder] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const modalRef = useRef<HTMLDivElement | null>(null);

  const isSplitting = cueSplitRunning || Boolean(cueSplitProgress?.running);

  // Reset custom output directory when switching to a different CUE sheet
  useEffect(() => {
    setCustomOutputDir(null);
  }, [cueSplitPreview?.cuePath]);

  // Clear local cancelling state once active split ends
  useEffect(() => {
    if (!isSplitting) {
      setCancelling(false);
    }
  }, [isSplitting]);

  // Escape key intercepts in capture phase; closes modal only when idle and top-most
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isSplitting) {
          closeCueSplitModal();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [isSplitting, closeCueSplitModal]);

  const totalDurationSecs = useMemo(() => {
    if (!cueSplitPreview?.tracks?.length) return 0;
    return cueSplitPreview.tracks.reduce(
      (sum, track) =>
        sum +
        (Number.isFinite(track.durationSecs) && track.durationSecs > 0 ? track.durationSecs : 0),
      0,
    );
  }, [cueSplitPreview]);

  const subtitle = useMemo(() => {
    if (cueSplitPreview) {
      const album = cueSplitPreview.albumTitle?.trim();
      const artist = cueSplitPreview.artist?.trim();
      if (album && artist) return `${album} · ${artist}`;
      if (album) return album;
      if (artist) return artist;
      return extractBasename(cueSplitPreview.cuePath) || '整轨 CUE 镜像';
    }
    if (cueSplitLoading) {
      return '正在解析 CUE 分轨...';
    }
    return 'CUE 分轨';
  }, [cueSplitLoading, cueSplitPreview]);

  const effectiveOutputDir = customOutputDir || cueSplitPreview?.defaultOutputDir || '';

  const tracksTotal =
    (cueSplitProgress?.tracksTotal && cueSplitProgress.tracksTotal > 0
      ? cueSplitProgress.tracksTotal
      : cueSplitPreview?.tracks.length) || 0;
  const rawTracksDone =
    typeof cueSplitProgress?.tracksDone === 'number' && Number.isFinite(cueSplitProgress.tracksDone)
      ? Math.max(0, Math.floor(cueSplitProgress.tracksDone))
      : 0;
  const tracksDone = tracksTotal > 0 ? Math.min(tracksTotal, rawTracksDone) : rawTracksDone;
  const progressPct = resolveProgressPercent(cueSplitProgress?.progress, tracksDone, tracksTotal);

  const sourceFormatLabel =
    cueSplitPreview?.sourceFormat?.trim().toUpperCase() || '—';
  const rateLabel = formatRateLabel(cueSplitPreview?.sampleRate) || '—';
  const bitDepthLabel =
    cueSplitPreview && cueSplitPreview.bitDepth > 0 ? `${cueSplitPreview.bitDepth}-bit` : '—';
  const channelsLabel =
    cueSplitPreview && cueSplitPreview.channels > 0 ? `${cueSplitPreview.channels} ch` : '—';
  const sourceAudioName = extractBasename(cueSplitPreview?.audioPath);

  const handlePickOutputDir = async () => {
    if (pickingFolder || isSplitting) return;
    setPickingFolder(true);
    try {
      const selected = await pickFolder('选择分轨输出目录');
      if (selected && selected.trim()) {
        setCustomOutputDir(selected.trim());
      }
    } finally {
      setPickingFolder(false);
    }
  };

  const handleCancelSplit = async () => {
    if (cancelling || cueSplitProgress?.cancelled) return;
    setCancelling(true);
    try {
      await cancelCueSplit();
    } catch {
      setCancelling(false);
    }
  };

  const canStartSplit =
    !cueSplitLoading &&
    !isSplitting &&
    Boolean(cueSplitPreview) &&
    (cueSplitPreview?.tracks.length ?? 0) > 0;

  const footerSummaryText = isSplitting
    ? `分轨进行中 · ${tracksDone} / ${tracksTotal} 首`
    : cueSplitPreview
      ? `共 ${cueSplitPreview.tracks.length} 首 · 输出 WAV`
      : '';

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="CUE 分轨"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isSplitting) {
          closeCueSplitModal();
        }
      }}
    >
      <div className="w-full max-w-[740px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-popover flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-4 bg-[#121419] border-b border-white/[0.08] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight">
              CUE 分轨
            </h3>
            <p title={subtitle} className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              {subtitle}
            </p>
          </div>

          <button
            type="button"
            onClick={closeCueSplitModal}
            disabled={isSplitting}
            aria-label="关闭 CUE 分轨"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          {cueSplitLoading ? (
            <div className="py-14 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
              <p className="text-[13px] text-[#9BA1AE]">
                正在解析 CUE 分轨...
              </p>
            </div>
          ) : cueSplitPreview ? (
            <>
              {/* Flat Metadata Strip */}
              <div className="grid grid-cols-1 sm:grid-cols-3 rounded-lg bg-[#161920]/70 border border-white/[0.06] divide-y sm:divide-y-0 sm:divide-x divide-white/[0.06]">
                <div className="px-3.5 py-2.5 min-w-0">
                  <p className="text-[11px] text-[#9BA1AE]">源音频格式</p>
                  <div className="mt-1 flex items-baseline gap-2 min-w-0">
                    <span className="text-[13px] font-mono tabular-nums font-semibold text-[#D4A853] shrink-0">
                      {sourceFormatLabel}
                    </span>
                    {sourceAudioName && (
                      <span
                        title={cueSplitPreview.audioPath}
                        className="text-[11px] font-mono text-[#636978] truncate"
                      >
                        {sourceAudioName}
                      </span>
                    )}
                  </div>
                </div>

                <div className="px-3.5 py-2.5 min-w-0">
                  <p className="text-[11px] text-[#9BA1AE]">采样率 · 位深 · 声道</p>
                  <p
                    title={`${rateLabel} · ${bitDepthLabel} · ${channelsLabel}`}
                    className="mt-1 text-[13px] font-mono font-semibold tabular-nums text-[#ECEEF2] truncate"
                  >
                    {rateLabel} · {bitDepthLabel} · {channelsLabel}
                  </p>
                </div>

                <div className="px-3.5 py-2.5 min-w-0">
                  <p className="text-[11px] text-[#9BA1AE]">分轨曲目数</p>
                  <div className="mt-1 flex items-baseline gap-2 font-mono tabular-nums">
                    <span className="text-[13px] font-semibold text-[#ECEEF2]">
                      {cueSplitPreview.tracks.length} 首
                    </span>
                    {totalDurationSecs > 0 && (
                      <span className="text-[12px] text-[#9BA1AE]">
                        总长 {formatDuration(totalDurationSecs)}
                      </span>
                    )}
                  </div>
                </div>
              </div>

              {/* Scrollable Track Table */}
              <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] overflow-hidden">
                <div className="max-h-[260px] overflow-y-auto">
                  {cueSplitPreview.tracks.length === 0 ? (
                    <div className="py-10 text-center text-[13px] text-[#636978]">
                      未在 CUE 文件中解析到有效音轨条目
                    </div>
                  ) : (
                    <table className="w-full border-collapse text-left">
                      <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.06]">
                        <tr className="text-[11px] font-medium text-[#9BA1AE]">
                          <th className="py-2 pl-3 pr-2 w-11 text-center font-mono">#</th>
                          <th className="py-2 px-2">曲目标题</th>
                          <th className="py-2 px-2 whitespace-nowrap w-[124px]">起止时间</th>
                          <th className="py-2 px-2 whitespace-nowrap w-[68px] text-right">时长</th>
                          <th className="py-2 pl-2 pr-3">输出文件</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-white/[0.05] text-[12px]">
                        {cueSplitPreview.tracks.map((track, idx) => {
                          const trackNoStr = String(track.trackNo).padStart(2, '0');
                          const displayTitle = track.title?.trim() || `Track ${trackNoStr}`;
                          const outputName =
                            track.outputFilename?.trim() || `${trackNoStr} - ${displayTitle}.wav`;
                          const isDoneRow = isSplitting && idx < tracksDone;
                          const isCurrentRow = isSplitting && idx === tracksDone;

                          return (
                            <tr
                              key={`${track.trackNo}-${outputName}-${idx}`}
                              className={`transition-colors ${
                                isCurrentRow
                                  ? 'bg-[#D4A853]/[0.09]'
                                  : isDoneRow
                                    ? 'bg-emerald-500/[0.04]'
                                    : 'hover:bg-white/[0.025]'
                              }`}
                            >
                              <td className="py-2 pl-3 pr-2 text-center font-mono tabular-nums text-[12px] text-[#9BA1AE]">
                                {isDoneRow ? (
                                  <Check className="w-3.5 h-3.5 text-emerald-400 mx-auto" />
                                ) : isCurrentRow ? (
                                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] mx-auto" />
                                ) : (
                                  trackNoStr
                                )}
                              </td>
                              <td className="py-2 px-2 max-w-[200px]">
                                <p
                                  title={displayTitle}
                                  className={`truncate font-medium ${
                                    isCurrentRow ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                                  }`}
                                >
                                  {displayTitle}
                                </p>
                              </td>
                              <td className="py-2 px-2 font-mono tabular-nums text-[12px] text-[#9BA1AE] whitespace-nowrap">
                                {formatDuration(track.startSecs)} – {formatDuration(track.endSecs)}
                              </td>
                              <td className="py-2 px-2 font-mono tabular-nums text-[12px] text-[#ECEEF2] text-right whitespace-nowrap">
                                {formatDuration(track.durationSecs)}
                              </td>
                              <td className="py-2 pl-2 pr-3 max-w-[220px]">
                                <div className="flex items-center gap-1.5 min-w-0">
                                  <FileAudio className="w-3 h-3 text-[#636978] shrink-0" />
                                  <span
                                    title={outputName}
                                    className="font-mono tabular-nums text-[12px] text-[#9BA1AE] truncate"
                                  >
                                    {outputName}
                                  </span>
                                </div>
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  )}
                </div>
              </div>

              {/* Output Directory Row (Flat, No Nested Card Border) */}
              <div className="space-y-2 pt-1">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[#9BA1AE]">输出目录</span>
                  {customOutputDir && (
                    <button
                      type="button"
                      disabled={isSplitting}
                      onClick={() => setCustomOutputDir(null)}
                      className="text-[11px] text-[#9BA1AE] hover:text-[#D4A853] transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                    >
                      恢复默认目录
                    </button>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  <div
                    title={effectiveOutputDir || '未指定输出目录'}
                    className="flex-1 min-w-0 rounded-lg bg-[#0C0D10] border border-white/[0.08] px-3 py-1.5 text-[12px] font-mono text-[#ECEEF2] truncate select-all"
                  >
                    {effectiveOutputDir || '未指定输出目录'}
                  </div>
                  <button
                    type="button"
                    disabled={isSplitting || pickingFolder}
                    onClick={() => void handlePickOutputDir()}
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
                  >
                    <FolderOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                    <span>选择目录</span>
                  </button>
                  {effectiveOutputDir && (
                    <button
                      type="button"
                      onClick={() => void tauriApi.systemOpenFolder(effectiveOutputDir)}
                      className="px-2.5 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors shrink-0"
                      title="在资源管理器中打开分轨输出目录"
                    >
                      <FolderOpen className="w-3.5 h-3.5 text-[#9BA1AE]" />
                      <span>打开目录</span>
                    </button>
                  )}
                </div>

                {/* Auto-Import Checkbox */}
                <label
                  className={`inline-flex items-center gap-2 pt-0.5 select-none ${
                    isSplitting ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'
                  }`}
                >
                  <input
                    type="checkbox"
                    checked={autoImport}
                    disabled={isSplitting}
                    onChange={(e) => setAutoImport(e.target.checked)}
                    className="w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none cursor-pointer disabled:cursor-not-allowed"
                  />
                  <span className="text-[12px] text-[#ECEEF2]">分轨完成后自动扫描入库</span>
                </label>
              </div>
            </>
          ) : !isSplitting ? (
            <div className="rounded-lg bg-[#161920] border border-white/[0.08] px-4 py-6 flex flex-col items-center justify-center text-center gap-2.5">
              <AlertCircle className="w-6 h-6 text-amber-400" />
              <p className="text-[13px] font-medium text-[#ECEEF2]">无法加载 CUE 分轨预览</p>
              <p className="text-[12px] text-[#9BA1AE]">
                请确认 CUE 文件及其指向的整轨音频文件在同一目录且完整可读
              </p>
              <button
                type="button"
                onClick={closeCueSplitModal}
                className="mt-1 px-3.5 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.1] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] transition-colors"
              >
                关闭并重新选择
              </button>
            </div>
          ) : null}

          {/* Active Splitting Progress Bar */}
          {isSplitting && (
            <div className="rounded-lg bg-[#161920] border border-[#D4A853]/30 p-3.5 space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 min-w-0 flex-1">
                  <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                  <span
                    title={cueSplitProgress?.currentTrack || undefined}
                    className="text-[13px] font-medium text-[#ECEEF2] truncate"
                  >
                    {cueSplitProgress?.currentTrack?.trim()
                      ? `正在分轨：${cueSplitProgress.currentTrack}`
                      : '正在执行 PCM 分轨写入...'}
                  </span>
                </div>

                <div className="flex items-center gap-2.5 font-mono tabular-nums text-[12px] shrink-0">
                  <span className="text-[#9BA1AE]">
                    {tracksDone} / {tracksTotal}
                  </span>
                  <span className="text-[#D4A853] font-semibold w-10 text-right">
                    {progressPct}%
                  </span>
                </div>
              </div>

              <div className="h-2 w-full rounded-full bg-white/[0.08] overflow-hidden">
                <div
                  className="h-full rounded-full bg-[#D4A853] transition-all duration-200"
                  style={{ width: `${progressPct}%` }}
                />
              </div>

              <div className="flex items-center justify-between gap-3 pt-0.5">
                <p
                  title={cueSplitProgress?.message || undefined}
                  className="text-[12px] text-[#9BA1AE] truncate min-w-0"
                >
                  {cueSplitProgress?.message?.trim() || '正在按分轨索引写入 WAV 文件...'}
                </p>

                <button
                  type="button"
                  disabled={cancelling || Boolean(cueSplitProgress?.cancelled)}
                  onClick={() => void handleCancelSplit()}
                  className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed shrink-0"
                >
                  <Square className="w-3 h-3 fill-current" />
                  <span>{cancelling || cueSplitProgress?.cancelled ? '正在中止...' : '中止分轨'}</span>
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 bg-[#0C0D10]/75 border-t border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div
            title={footerSummaryText || undefined}
            className="text-[12px] font-mono tabular-nums text-[#636978] truncate min-w-0 flex-1"
          >
            {footerSummaryText}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              onClick={closeCueSplitModal}
              disabled={isSplitting}
              className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              取消
            </button>
            <button
              type="button"
              disabled={!canStartSplit}
              onClick={() => void executeCueSplit(customOutputDir, autoImport)}
              className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              {isSplitting ? (
                <>
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  <span>正在分轨...</span>
                </>
              ) : (
                <>
                  <Scissors className="w-3.5 h-3.5" />
                  <span>开始分轨</span>
                </>
              )}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};

export const CueSplitModal: React.FC = () => {
  const cueSplitModalOpen = useAppStore((s) => s.cueSplitModalOpen);
  if (!cueSplitModalOpen) return null;
  return <CueSplitModalContent />;
};

export default CueSplitModal;
