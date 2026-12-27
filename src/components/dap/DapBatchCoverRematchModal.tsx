import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Disc3,
  Loader2,
  Play,
  RefreshCw,
  Square,
  X,
} from 'lucide-react';
import type {
  BatchCoverRematchSummary,
  CoverRematchProgressEvent,
  DapAlbum,
  DapBatchCoverRematchRequest,
} from '../../types/ipc';
import { isTauriRuntime, parseIpcError, tauriApi } from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';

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

export interface DapBatchCoverRematchModalProps {
  open: boolean;
  deviceId: string | null;
  deviceName: string;
  onClose: () => void;
  selectedAlbums?: DapAlbum[];
  totalAlbumCount: number;
  missingCoverCount: number;
}

type DapRematchMode = DapBatchCoverRematchRequest['mode'];
type PrecisionTier = 'recommended' | 'strict';

interface MatchedTelemetrySnapshot {
  albumTitle: string;
  artist: string;
  source: string;
  score: number | null;
  resolution: string | null;
}

function formatSourceTag(source: string): string {
  const s = (source || '').trim().toLowerCase();
  if (s === 'itunes' || s === 'apple' || s === 'applemusic' || s === 'apple_music') {
    return 'Apple Music';
  }
  if (s === 'qqmusic' || s === 'qq') return 'QQ音乐';
  if (s === 'netease' || s === '163') return '网易云';
  if (s === 'musicbrainz' || s === 'coverartarchive' || s === 'caa') return 'MusicBrainz';
  if (s === 'deezer') return 'Deezer';
  if (s === 'site' || s === 'cnhifi' || s === 'cache') return '官网';
  return source || '在线';
}

function formatConfidencePct(score: number): number {
  if (!Number.isFinite(score)) return 0;
  const raw = score <= 1.001 ? score * 100 : score;
  return Math.min(100, Math.max(0, Math.round(raw)));
}

export const DapBatchCoverRematchModal: React.FC<DapBatchCoverRematchModalProps> = ({
  open,
  deviceId,
  deviceName,
  onClose,
  selectedAlbums,
  totalAlbumCount,
  missingCoverCount,
}) => {
  const fallbackDeviceId = useAppStore((s) => s.dapSnapshot.device?.deviceId ?? null);
  const fallbackDeviceName = useAppStore((s) => s.dapSnapshot.device?.name ?? null);

  const effectiveDeviceId = deviceId || fallbackDeviceId || null;
  const effectiveDeviceName =
    (deviceName || fallbackDeviceName || '').trim() || '播放器';

  const selectedCount = selectedAlbums?.length ?? 0;
  const hasSelection = selectedCount > 0;

  const [mode, setMode] = useState<DapRematchMode>(() =>
    hasSelection ? 'selected' : missingCoverCount > 0 ? 'missing_only' : 'all_overwrite',
  );
  const [precisionTier, setPrecisionTier] = useState<PrecisionTier>('recommended');
  const [writeToDeviceFolder, setWriteToDeviceFolder] = useState(true);
  const [embedToTracks, setEmbedToTracks] = useState(false);

  const [runningLocal, setRunningLocal] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<CoverRematchProgressEvent | null>(null);
  const [lastMatched, setLastMatched] = useState<MatchedTelemetrySnapshot | null>(null);
  const [summary, setSummary] = useState<BatchCoverRematchSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const wasOpenRef = useRef(false);
  const modalRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const isRunning = runningLocal || Boolean(progress?.running);

  useEffect(() => {
    if (open && !wasOpenRef.current) {
      if (!isRunning) {
        setMode(
          selectedCount > 0
            ? 'selected'
            : missingCoverCount > 0
              ? 'missing_only'
              : 'all_overwrite',
        );
        setPrecisionTier('recommended');
        setWriteToDeviceFolder(true);
        setEmbedToTracks(false);
        setProgress(null);
        setLastMatched(null);
        setSummary(null);
        setError(null);
        setCancelling(false);
      }
    }
    wasOpenRef.current = open;
  }, [open, isRunning, selectedCount, missingCoverCount]);

  useEffect(() => {
    if (open && !isRunning && mode === 'selected' && selectedCount === 0) {
      setMode(missingCoverCount > 0 ? 'missing_only' : 'all_overwrite');
    }
  }, [open, isRunning, mode, selectedCount, missingCoverCount]);

  useEffect(() => {
    if (!open || !isTauriRuntime()) return;
    let disposed = false;
    let unlistenFn: UnlistenFn | null = null;

    void listen<CoverRematchProgressEvent>('dap:cover-rematch-progress', (event) => {
      if (disposed || !mountedRef.current) return;
      const payload = event.payload;
      setProgress(payload);
      if (payload.matchedSource) {
        setLastMatched({
          albumTitle: payload.currentAlbumTitle,
          artist: payload.currentArtist,
          source: payload.matchedSource,
          score: payload.matchedScore,
          resolution: payload.matchedResolution,
        });
      }
      if (!payload.running) {
        setCancelling(false);
      }
    })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlistenFn = fn;
        }
      })
      .catch(() => {
        // Ignore listener error outside Tauri webview runtime
      });

    return () => {
      disposed = true;
      if (unlistenFn) {
        unlistenFn();
      }
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!isRunning) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [open, isRunning, onClose]);

  const recommendedMinScore = mode === 'missing_only' ? 0.55 : 0.64;
  const effectiveMinScore = precisionTier === 'strict' ? 0.76 : recommendedMinScore;

  const targetCountForMode = useMemo(() => {
    if (mode === 'selected') return selectedCount;
    if (mode === 'missing_only') return missingCoverCount;
    return totalAlbumCount;
  }, [mode, selectedCount, missingCoverCount, totalAlbumCount]);

  const selectedAlbumIds = useMemo(
    () => (selectedAlbums && selectedAlbums.length > 0 ? selectedAlbums.map((a) => a.id) : null),
    [selectedAlbums],
  );

  const selectedPreviewText = useMemo(() => {
    if (!selectedAlbums || selectedAlbums.length === 0) return '';
    const names = selectedAlbums
      .slice(0, 3)
      .map((a) => a.title.trim())
      .filter(Boolean);
    if (names.length === 0) return '';
    const suffix = selectedAlbums.length > 3 ? ` 等 ${selectedAlbums.length} 张` : '';
    return `已选：${names.join(' / ')}${suffix}`;
  }, [selectedAlbums]);

  const handleStartRematch = useCallback(async () => {
    if (isRunning || !effectiveDeviceId) return;
    if (mode === 'selected' && (!selectedAlbumIds || selectedAlbumIds.length === 0)) {
      return;
    }

    setRunningLocal(true);
    setCancelling(false);
    setError(null);
    setSummary(null);
    setLastMatched(null);
    setProgress({
      running: true,
      done: 0,
      total: targetCountForMode,
      updated: 0,
      skipped: 0,
      failed: 0,
      currentAlbumId: '',
      currentAlbumTitle: '',
      currentArtist: '',
      matchedSource: null,
      matchedScore: null,
      matchedResolution: null,
      cancelled: false,
    });

    const req: DapBatchCoverRematchRequest = {
      deviceId: effectiveDeviceId,
      mode,
      albumIds: mode === 'selected' ? selectedAlbumIds : null,
      writeToDeviceFolder,
      embedToTracks,
      minScore: effectiveMinScore,
    };

    try {
      const res = await tauriApi.dapBatchRematchCovers(req);
      await useAppStore.getState().refreshDapSnapshot();

      const store = useAppStore.getState();
      if (res.cancelled) {
        store.pushToast({
          tone: 'info',
          title: `${effectiveDeviceName} 封面匹配已停止`,
          description: `已检查 ${res.checkedCount} 张 · 更新 ${res.updatedCount} 张 · 保留原图 ${res.skippedCount} 张 · 未命中 ${res.failedCount} 张`,
        });
      } else if (res.updatedCount > 0) {
        store.pushToast({
          tone: 'success',
          title: `已更新 ${effectiveDeviceName} ${res.updatedCount} 张专辑封面`,
          description: `共检查 ${res.checkedCount} 张 · 保留原图 ${res.skippedCount} 张 · 未命中 ${res.failedCount} 张`,
        });
      } else {
        store.pushToast({
          tone: 'info',
          title: `${effectiveDeviceName} 封面匹配完成，无需替换`,
          description:
            res.checkedCount > 0
              ? `共检查 ${res.checkedCount} 张 · 保留原图 ${res.skippedCount} 张 · 未命中 ${res.failedCount} 张`
              : '当前范围内没有待处理的播放器专辑',
        });
      }

      if (mountedRef.current) {
        setSummary(res);
        setProgress((prev) => (prev ? { ...prev, running: false } : null));
      }
    } catch (err) {
      const parsed = parseIpcError(err);
      useAppStore.getState().pushToast({
        tone: 'error',
        title: `${effectiveDeviceName} 批量匹配专辑封面失败`,
        description: parsed.message,
      });
      if (mountedRef.current) {
        setError(parsed.message);
        setProgress((prev) => (prev ? { ...prev, running: false } : null));
      }
    } finally {
      if (mountedRef.current) {
        setRunningLocal(false);
        setCancelling(false);
      }
    }
  }, [
    isRunning,
    effectiveDeviceId,
    effectiveDeviceName,
    mode,
    selectedAlbumIds,
    targetCountForMode,
    writeToDeviceFolder,
    embedToTracks,
    effectiveMinScore,
  ]);

  const handleCancelRematch = useCallback(async () => {
    if (!isRunning || cancelling) return;
    setCancelling(true);
    try {
      await tauriApi.dapCancelCoverRematch();
    } catch (err) {
      if (mountedRef.current) {
        setCancelling(false);
      }
      useAppStore.getState().pushToast({
        tone: 'error',
        title: '停止匹配失败',
        description: parseIpcError(err).message,
      });
    }
  }, [isRunning, cancelling]);

  if (!open) return null;

  const progressDone = progress?.done ?? 0;
  const progressTotal = progress?.total ?? targetCountForMode;
  const progressPct =
    progressTotal > 0
      ? Math.min(100, Math.max(0, Math.round((progressDone / progressTotal) * 100)))
      : 0;

  const liveUpdated = summary ? summary.updatedCount : (progress?.updated ?? 0);
  const liveSkipped = summary ? summary.skippedCount : (progress?.skipped ?? 0);
  const liveFailed = summary ? summary.failedCount : (progress?.failed ?? 0);

  const activeMatch: MatchedTelemetrySnapshot | null = progress?.matchedSource
    ? {
        albumTitle: progress.currentAlbumTitle,
        artist: progress.currentArtist,
        source: progress.matchedSource,
        score: progress.matchedScore,
        resolution: progress.matchedResolution,
      }
    : lastMatched;

  const showTelemetryStage = isRunning || summary !== null || progress !== null;
  const canStart =
    !isRunning &&
    Boolean(effectiveDeviceId) &&
    totalAlbumCount > 0 &&
    !(mode === 'selected' && selectedCount === 0);

  const modeCards: Array<{
    key: DapRematchMode;
    title: string;
    description: string;
    subhint?: string;
  }> = [
    ...(hasSelection
      ? [
          {
            key: 'selected' as const,
            title: `仅匹配已选专辑（${selectedCount} 张）`,
            description: `为 ${effectiveDeviceName} 中当前勾选的专辑检索并更新封面。`,
            subhint: selectedPreviewText,
          },
        ]
      : []),
    {
      key: 'missing_only',
      title: `仅补全缺失封面（${missingCoverCount} 张）`,
      description: `仅为 ${effectiveDeviceName} 中缺少封面的专辑匹配封面，已有封面的专辑自动跳过。`,
    },
    {
      key: 'all_overwrite',
      title: `重新匹配全部专辑（${totalAlbumCount} 张）`,
      description: `检索在线曲库封面，更新 ${effectiveDeviceName} 中低于清晰度或匹配度要求的旧封面。`,
    },
  ];

  const storagePersistenceHint = embedToTracks
    ? '同步写入设备目录与音频文件内嵌封面'
    : writeToDeviceFolder
      ? '同步写入播放器专辑目录 cover 文件'
      : '仅更新本地封面缓存';

  const footerSummaryText = isRunning
    ? `执行中 · 阈值 ${Math.round(effectiveMinScore * 100)}% · ${storagePersistenceHint}`
    : `待处理 ${targetCountForMode} 张 · 阈值 ${Math.round(effectiveMinScore * 100)}% · ${storagePersistenceHint}`;

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-labelledby="dap-batch-cover-rematch-modal-title"
      className="fixed inset-0 z-[55] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isRunning) {
          onClose();
        }
      }}
    >
      <div className="w-full max-w-[740px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-2xl flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-4 bg-[#0C0D10] border-b border-white/[0.08] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2.5">
              <h3
                id="dap-batch-cover-rematch-modal-title"
                className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight"
              >
                批量匹配专辑封面
              </h3>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                {effectiveDeviceName} · 共 {totalAlbumCount} 张 · 缺封面 {missingCoverCount} 张
              </span>
            </div>
            <p className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              匹配专辑封面并同步至播放器
            </p>
          </div>

          <button
            type="button"
            disabled={isRunning}
            onClick={onClose}
            aria-label="关闭批量匹配专辑封面"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Scrollable Body */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          {/* 1. Mode Selection */}
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-[12px] font-medium text-[#ECEEF2]">匹配范围</span>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                Apple Music · MusicBrainz · 网易云 · QQ音乐 · Deezer
              </span>
            </div>

            <div className="grid grid-cols-1 gap-2">
              {modeCards.map((card) => {
                const selected = mode === card.key;
                return (
                  <button
                    key={card.key}
                    type="button"
                    disabled={isRunning}
                    onClick={() => setMode(card.key)}
                    className={`w-full text-left rounded-lg p-3.5 border transition-colors disabled:opacity-60 disabled:cursor-not-allowed ${
                      selected
                        ? 'bg-[#161920] border-[#D4A853]/55'
                        : 'bg-[#0C0D10] border-white/[0.08] hover:bg-[#161920]/70 hover:border-white/[0.15]'
                    }`}
                  >
                    <div className="flex items-start gap-3">
                      <div
                        className={`mt-0.5 w-4 h-4 rounded-full border flex items-center justify-center shrink-0 transition-colors ${
                          selected
                            ? 'bg-[#D4A853] border-[#D4A853] text-[#0C0D10]'
                            : 'border-white/[0.2] bg-[#0C0D10]'
                        }`}
                      >
                        {selected && <Check className="w-2.5 h-2.5 stroke-[3]" />}
                      </div>

                      <div className="flex-1 min-w-0 space-y-1">
                        <span className="block text-[13px] font-semibold text-[#ECEEF2] font-mono tabular-nums">
                          {card.title}
                        </span>

                        <p className="text-[12px] text-[#9BA1AE] leading-relaxed">
                          {card.description}
                        </p>

                        {card.subhint && (
                          <p
                            title={card.subhint}
                            className="text-[11px] text-[#D4A853]/90 tabular-nums truncate pt-0.5"
                          >
                            {card.subhint}
                          </p>
                        )}
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>
          </div>

          {/* 2. Threshold & Device Persistence Controls */}
          <div className="rounded-lg bg-[#0C0D10] border border-white/[0.08] p-4 space-y-3.5">
            <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
              <div className="space-y-0.5 min-w-0">
                <div className="flex items-center gap-2">
                  <span className="text-[13px] font-medium text-[#ECEEF2]">
                    匹配度阈值
                  </span>
                  <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                    {Math.round(effectiveMinScore * 100)}%
                  </span>
                </div>
                <p className="text-[12px] text-[#636978] leading-relaxed">
                  低于所选阈值的候选封面将自动跳过并保留原封面
                </p>
              </div>

              <div className="inline-flex rounded-lg bg-[#161920] border border-white/[0.08] p-0.5 shrink-0 self-start sm:self-center">
                <button
                  type="button"
                  disabled={isRunning}
                  onClick={() => setPrecisionTier('recommended')}
                  className={`px-3 py-1.5 rounded-md text-[12px] font-medium font-mono tabular-nums transition-colors disabled:opacity-50 ${
                    precisionTier === 'recommended'
                      ? 'bg-[#D4A853]/18 text-[#D4A853] border border-[#D4A853]/35'
                      : 'text-[#9BA1AE] hover:text-[#ECEEF2] border border-transparent'
                  }`}
                >
                  {mode === 'missing_only' ? '标准 (55%)' : '标准 (64%)'}
                </button>
                <button
                  type="button"
                  disabled={isRunning}
                  onClick={() => setPrecisionTier('strict')}
                  className={`px-3 py-1.5 rounded-md text-[12px] font-medium font-mono tabular-nums transition-colors disabled:opacity-50 ${
                    precisionTier === 'strict'
                      ? 'bg-[#D4A853]/18 text-[#D4A853] border border-[#D4A853]/35'
                      : 'text-[#9BA1AE] hover:text-[#ECEEF2] border border-transparent'
                  }`}
                >
                  严格 (76%)
                </button>
              </div>
            </div>

            <div className="border-t border-white/[0.08] pt-3 space-y-2.5">
              <label
                className={`flex items-start gap-2.5 select-none ${
                  isRunning ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'
                }`}
              >
                <input
                  type="checkbox"
                  checked={writeToDeviceFolder}
                  disabled={isRunning}
                  onChange={(e) => setWriteToDeviceFolder(e.target.checked)}
                  className="mt-0.5 w-3.5 h-3.5 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5 min-w-0">
                  <span className="block text-[13px] font-medium text-[#ECEEF2] leading-snug">
                    同时写入播放器专辑目录 cover 文件
                  </span>
                  <span className="block text-[12px] text-[#636978] leading-relaxed">
                    断开连接后播放器机身可正常显示专辑封面
                  </span>
                </div>
              </label>

              <label
                className={`flex items-start gap-2.5 select-none ${
                  isRunning ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'
                }`}
              >
                <input
                  type="checkbox"
                  checked={embedToTracks}
                  disabled={isRunning}
                  onChange={(e) => setEmbedToTracks(e.target.checked)}
                  className="mt-0.5 w-3.5 h-3.5 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5 min-w-0">
                  <span className="block text-[13px] font-medium text-[#ECEEF2] leading-snug">
                    同时写入音频文件内嵌封面
                  </span>
                  <span className="block text-[12px] text-[#636978] leading-relaxed">
                    MTP 模式下需重新传输音频文件，耗时较长
                  </span>
                </div>
              </label>
            </div>
          </div>

          {/* Error Banner */}
          {error && (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3 flex items-center justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-2.5 min-w-0 flex-1">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <div className="space-y-0.5 min-w-0">
                  <p className="text-[13px] font-medium text-rose-200">匹配失败</p>
                  <p className="text-[12px] text-rose-200/85 break-words">{error}</p>
                </div>
              </div>
              {canStart && (
                <button
                  type="button"
                  onClick={() => void handleStartRematch()}
                  className="px-2.5 py-1.5 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              )}
            </div>
          )}

          {/* 3. Live Progress & Completion Summary */}
          {showTelemetryStage && (
            <div className="rounded-lg bg-[#161920] border border-white/[0.08] p-4 space-y-3.5">
              {isRunning ? (
                <div className="space-y-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0 flex-1">
                      <Loader2 className="w-4 h-4 animate-spin text-[#D4A853] shrink-0" />
                      <div
                        title={
                          progress?.currentAlbumTitle
                            ? progress.currentArtist
                              ? `${progress.currentArtist} — ${progress.currentAlbumTitle}`
                              : progress.currentAlbumTitle
                            : undefined
                        }
                        className="min-w-0 truncate text-[13px]"
                      >
                        {progress?.currentAlbumTitle ? (
                          <>
                            <span className="text-[#9BA1AE]">正在匹配：</span>
                            <span className="font-medium text-[#ECEEF2]">
                              {progress.currentArtist
                                ? `${progress.currentArtist} — ${progress.currentAlbumTitle}`
                                : progress.currentAlbumTitle}
                            </span>
                          </>
                        ) : (
                          <span className="text-[#ECEEF2] font-medium">
                            正在准备匹配 {effectiveDeviceName} 专辑封面...
                          </span>
                        )}
                      </div>
                    </div>

                    <div className="flex items-center gap-3 shrink-0">
                      <span className="text-[12px] font-mono tabular-nums text-[#ECEEF2]">
                        {progressDone} / {progressTotal || '—'}{' '}
                        <span className="text-[#D4A853] font-semibold ml-1">{progressPct}%</span>
                      </span>

                      <button
                        type="button"
                        disabled={cancelling}
                        onClick={() => void handleCancelRematch()}
                        className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                      >
                        <Square className="w-3 h-3 fill-current" />
                        <span>{cancelling ? '正在停止...' : '停止'}</span>
                      </button>
                    </div>
                  </div>

                  <div className="h-1.5 w-full rounded-full bg-[#0C0D10] overflow-hidden">
                    <div
                      className="h-full rounded-full bg-[#D4A853] transition-all duration-150"
                      style={{ width: `${progressPct}%` }}
                    />
                  </div>
                </div>
              ) : summary ? (
                <div className="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-white/[0.06]">
                  <div className="flex items-center gap-2 min-w-0">
                    {summary.cancelled ? (
                      <AlertCircle className="w-4 h-4 text-[#D4A853] shrink-0" />
                    ) : (
                      <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0" />
                    )}
                    <span className="text-[13px] font-semibold text-[#ECEEF2]">
                      {summary.cancelled
                        ? `${effectiveDeviceName} 批量匹配专辑封面已停止`
                        : `${effectiveDeviceName} 批量匹配专辑封面已完成`}
                    </span>
                  </div>
                  <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE]">
                    共检查 {summary.checkedCount} 张专辑
                  </span>
                </div>
              ) : null}

              {/* Flattened Summary Stat Strip */}
              <div className="grid grid-cols-3 divide-x divide-white/[0.06] rounded-lg bg-[#121419] border border-white/[0.06] font-mono tabular-nums">
                <div className="px-3.5 py-2.5">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">已更新</p>
                  <p
                    className={`mt-1 text-[18px] font-semibold ${
                      liveUpdated > 0 ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                    }`}
                  >
                    {liveUpdated}
                  </p>
                </div>

                <div className="px-3.5 py-2.5">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">保留原图</p>
                  <p className="mt-1 text-[18px] font-semibold text-[#ECEEF2]">{liveSkipped}</p>
                </div>

                <div className="px-3.5 py-2.5">
                  <p className="text-[11px] font-sans text-[#9BA1AE]">未命中</p>
                  <p
                    className={`mt-1 text-[18px] font-semibold ${
                      liveFailed > 0 ? 'text-amber-300' : 'text-[#636978]'
                    }`}
                  >
                    {liveFailed}
                  </p>
                </div>
              </div>

              {/* Latest Matched Source Telemetry (Plain Mono Specs Separated by ·) */}
              <div className="px-1 flex flex-wrap items-center justify-between gap-2">
                {activeMatch ? (
                  <>
                    <div className="flex items-center gap-2 min-w-0 flex-1">
                      <Disc3 className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                      <span className="text-[12px] text-[#9BA1AE] shrink-0">最近命中：</span>
                      <span
                        title={
                          activeMatch.artist
                            ? `${activeMatch.artist} — ${activeMatch.albumTitle}`
                            : activeMatch.albumTitle
                        }
                        className="text-[12px] font-medium text-[#ECEEF2] truncate"
                      >
                        {activeMatch.artist
                          ? `${activeMatch.artist} — ${activeMatch.albumTitle}`
                          : activeMatch.albumTitle || '当前专辑'}
                      </span>
                    </div>

                    <div className="flex items-center gap-1.5 font-mono tabular-nums text-[11px] text-[#9BA1AE] shrink-0">
                      <span className="text-[#ECEEF2] font-sans">
                        {formatSourceTag(activeMatch.source)}
                      </span>
                      {activeMatch.resolution && (
                        <>
                          <span>·</span>
                          <span>{activeMatch.resolution}</span>
                        </>
                      )}
                      {activeMatch.score !== null && Number.isFinite(activeMatch.score) && (
                        <>
                          <span>·</span>
                          <span className="text-[#D4A853]">
                            {formatConfidencePct(activeMatch.score)}%
                          </span>
                        </>
                      )}
                    </div>
                  </>
                ) : (
                  <div className="flex items-center gap-2 text-[12px] text-[#636978]">
                    <Disc3 className="w-3.5 h-3.5 opacity-60 shrink-0" />
                    <span>
                      {isRunning
                        ? '等待匹配结果返回...'
                        : '本次运行未替换封面，原封面已保留'}
                    </span>
                  </div>
                )}
              </div>
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-t border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div
            title={footerSummaryText}
            className="text-[12px] text-[#636978] font-mono tabular-nums truncate min-w-0 flex-1"
          >
            {footerSummaryText}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {isRunning ? (
              <button
                type="button"
                disabled={cancelling}
                onClick={() => void handleCancelRematch()}
                className="px-4 py-2 rounded-lg bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
              >
                <Square className="w-3.5 h-3.5 fill-current" />
                <span>{cancelling ? '正在停止...' : '停止匹配'}</span>
              </button>
            ) : (
              <>
                <button
                  type="button"
                  onClick={onClose}
                  className="px-3.5 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors"
                >
                  {summary ? '关闭' : '取消'}
                </button>

                <button
                  type="button"
                  disabled={!canStart}
                  onClick={() => void handleStartRematch()}
                  className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
                >
                  {summary ? (
                    <>
                      <RefreshCw className="w-3.5 h-3.5" />
                      <span>重新匹配</span>
                    </>
                  ) : (
                    <>
                      <Play className="w-3.5 h-3.5 fill-current" />
                      <span>开始匹配</span>
                    </>
                  )}
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};

export default DapBatchCoverRematchModal;
