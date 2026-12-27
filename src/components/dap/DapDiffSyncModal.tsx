import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  CheckSquare,
  Disc3,
  Loader2,
  RefreshCw,
  Search,
  Square,
  Upload,
  X,
} from 'lucide-react';
import type { DapDiffAlbumItem, DapDiffSummary } from '../../types/ipc';
import { formatBytes, formatSpeed, parseIpcError } from '../../api/tauri';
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

export interface DapDiffSyncModalProps {
  open: boolean;
  onClose: () => void;
}

type DiffFilterTab = 'pending' | 'missing' | 'synced' | 'all';

type BatchItemStatus = 'syncing' | 'done' | 'failed';

export const DapDiffSyncModal: React.FC<DapDiffSyncModalProps> = ({ open, onClose }) => {
  const dapDevice = useAppStore((s) => s.dapSnapshot.device);
  const dapScanning = useAppStore((s) => s.dapScanning);
  const dapSyncProgress = useAppStore((s) => s.dapSyncProgress);
  const preferredStorageId = useAppStore((s) => s.settings.dapTargetStorageId ?? null);
  const computeDapDiff = useAppStore((s) => s.computeDapDiff);
  const scanDapLibrary = useAppStore((s) => s.scanDapLibrary);
  const syncAlbumToDap = useAppStore((s) => s.syncAlbumToDap);
  const pushToast = useAppStore((s) => s.pushToast);

  const [diff, setDiff] = useState<DapDiffSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [activeStorageId, setActiveStorageId] = useState<string | null>(null);
  const [filterTab, setFilterTab] = useState<DiffFilterTab>('pending');
  const [searchQuery, setSearchQuery] = useState('');
  const [selectedIds, setSelectedIds] = useState<string[]>([]);

  const [batchRunning, setBatchRunning] = useState(false);
  const [batchDoneCount, setBatchDoneCount] = useState(0);
  const [batchTotalCount, setBatchTotalCount] = useState(0);
  const [batchCurrentTitle, setBatchCurrentTitle] = useState('');
  const [batchStatusById, setBatchStatusById] = useState<Record<string, BatchItemStatus>>({});
  const cancelBatchRef = useRef(false);
  const mountedRef = useRef(true);
  const modalRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      cancelBatchRef.current = true;
    };
  }, []);

  const writableStorages = useMemo(
    () => (dapDevice?.storages ?? []).filter((st) => !st.readOnly),
    [dapDevice?.storages],
  );

  const loadDiff = useCallback(
    async (storageOverride?: string | null) => {
      setLoading(true);
      setError(null);
      try {
        const targetStorage =
          storageOverride !== undefined ? storageOverride : activeStorageId ?? preferredStorageId;
        const summary = await computeDapDiff(dapDevice?.deviceId ?? null, targetStorage);
        if (!mountedRef.current) return;
        if (!summary) {
          setDiff(null);
          setError('无法计算本地与播放器曲库差异，请确认播放器已连接。');
          return;
        }
        setDiff(summary);
        if (summary.storageId) {
          setActiveStorageId(summary.storageId);
        }
        const defaultSelected = summary.items
          .filter((item) => item.status === 'missingOnDap' || item.status === 'partialOnDap')
          .map((item) => item.localAlbumId);
        setSelectedIds(defaultSelected);
      } catch (err) {
        if (!mountedRef.current) return;
        const message = parseIpcError(err).message || '差异比对失败，请稍后重试';
        setError(message);
      } finally {
        if (mountedRef.current) {
          setLoading(false);
        }
      }
    },
    [activeStorageId, computeDapDiff, dapDevice?.deviceId, preferredStorageId],
  );

  useEffect(() => {
    if (!open) return;
    cancelBatchRef.current = false;
    setSearchQuery('');
    setFilterTab('pending');
    setBatchStatusById({});
    setBatchDoneCount(0);
    setBatchTotalCount(0);
    setBatchCurrentTitle('');
    void loadDiff(preferredStorageId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, dapDevice?.deviceId]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!batchRunning) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, batchRunning, onClose]);

  const selectedIdSet = useMemo(() => new Set(selectedIds), [selectedIds]);

  const items = diff?.items ?? [];

  const pendingItems = useMemo(
    () => items.filter((item) => item.status === 'missingOnDap' || item.status === 'partialOnDap'),
    [items],
  );

  const visibleItems = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return items.filter((item) => {
      if (filterTab === 'pending' && item.status === 'synced') return false;
      if (filterTab === 'missing' && item.status !== 'missingOnDap') return false;
      if (filterTab === 'synced' && item.status !== 'synced') return false;
      if (q) {
        const hay = `${item.title} ${item.artist} ${item.formatBadge}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [items, filterTab, searchQuery]);

  const selectedItems = useMemo(
    () => items.filter((item) => selectedIdSet.has(item.localAlbumId)),
    [items, selectedIdSet],
  );

  const selectedTotalBytes = useMemo(
    () => selectedItems.reduce((sum, item) => sum + (item.estimatedBytes || 0), 0),
    [selectedItems],
  );

  const storageFreeBytes = diff?.storageFreeBytes ?? 0;
  const missingTotalBytes = diff?.missingTotalBytes ?? 0;
  const overflowsStorage =
    storageFreeBytes > 0 && selectedTotalBytes > 0 && selectedTotalBytes > storageFreeBytes;
  const selectedRatioPct =
    storageFreeBytes > 0
      ? Math.min(100, Math.round((selectedTotalBytes / storageFreeBytes) * 100))
      : selectedTotalBytes > 0
        ? 100
        : 0;
  const missingRatioPct =
    storageFreeBytes > 0
      ? Math.min(100, Math.round((missingTotalBytes / storageFreeBytes) * 100))
      : missingTotalBytes > 0
        ? 100
        : 0;

  const selectableVisible = useMemo(
    () => visibleItems.filter((item) => item.status !== 'synced'),
    [visibleItems],
  );

  const allSelectableVisibleChecked =
    selectableVisible.length > 0 &&
    selectableVisible.every((item) => selectedIdSet.has(item.localAlbumId));

  const toggleItem = (albumId: string) => {
    if (batchRunning) return;
    setSelectedIds((prev) =>
      prev.includes(albumId) ? prev.filter((id) => id !== albumId) : [...prev, albumId],
    );
  };

  const toggleSelectAllVisible = () => {
    if (batchRunning || selectableVisible.length === 0) return;
    if (allSelectableVisibleChecked) {
      const visibleIdSet = new Set(selectableVisible.map((i) => i.localAlbumId));
      setSelectedIds((prev) => prev.filter((id) => !visibleIdSet.has(id)));
    } else {
      const merged = new Set([
        ...selectedIds,
        ...selectableVisible.map((i) => i.localAlbumId),
      ]);
      setSelectedIds(Array.from(merged));
    }
  };

  const handleAutoFitToFreeSpace = () => {
    if (batchRunning || !diff) return;
    const budget = Math.floor(diff.storageFreeBytes * 0.96);
    let acc = 0;
    const fitted: string[] = [];
    for (const item of pendingItems) {
      const sz = item.estimatedBytes || 0;
      if (acc + sz <= budget) {
        fitted.push(item.localAlbumId);
        acc += sz;
      }
    }
    setSelectedIds(fitted);
    pushToast({
      tone: 'info',
      title: `已按可用空间选择 ${fitted.length} 张专辑`,
      description: `预计占用 ${formatBytes(acc)} / 可用 ${formatBytes(diff.storageFreeBytes)}`,
    });
  };

  const handleStartBatchSync = async () => {
    if (batchRunning || !diff || selectedItems.length === 0) return;
    const queue: DapDiffAlbumItem[] = [...selectedItems];
    cancelBatchRef.current = false;
    setBatchRunning(true);
    setBatchDoneCount(0);
    setBatchTotalCount(queue.length);
    setBatchStatusById({});

    let succeeded = 0;
    let failed = 0;

    for (let i = 0; i < queue.length; i += 1) {
      if (cancelBatchRef.current || !mountedRef.current) break;
      const item = queue[i];
      setBatchCurrentTitle(item.title);
      setBatchStatusById((prev) => ({ ...prev, [item.localAlbumId]: 'syncing' }));

      const res = await syncAlbumToDap(item.localAlbumId, {
        deviceId: diff.deviceId || dapDevice?.deviceId || null,
        storageId: diff.storageId || null,
      });

      if (!mountedRef.current) return;

      if (res) {
        succeeded += 1;
        setBatchStatusById((prev) => ({ ...prev, [item.localAlbumId]: 'done' }));
      } else {
        failed += 1;
        setBatchStatusById((prev) => ({ ...prev, [item.localAlbumId]: 'failed' }));
      }
      setBatchDoneCount(i + 1);
    }

    if (!mountedRef.current) return;

    const wasCancelled = cancelBatchRef.current;
    setBatchRunning(false);
    setBatchCurrentTitle('');

    pushToast({
      tone: failed > 0 ? 'warning' : wasCancelled ? 'info' : 'success',
      title: wasCancelled
        ? `差异同步已停止（已完成 ${succeeded}/${queue.length} 张）`
        : failed > 0
          ? `差异同步完成（成功 ${succeeded}，失败 ${failed}）`
          : `差异同步完成（共同步 ${succeeded} 张专辑）`,
    });

    await loadDiff(diff.storageId || null);
  };

  const failedAlbumIds = useMemo(() => {
    const validIds = new Set(items.map((i) => i.localAlbumId));
    return Object.entries(batchStatusById)
      .filter(([id, st]) => st === 'failed' && validIds.has(id))
      .map(([id]) => id);
  }, [batchStatusById, items]);

  if (!open) return null;

  const deviceLabel = diff?.deviceName || dapDevice?.name || '播放器';
  const liveSyncPct = dapSyncProgress
    ? Math.min(100, Math.max(0, Math.round(dapSyncProgress.progress)))
    : 0;

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="差异同步"
      className="fixed inset-0 z-[55] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !batchRunning) onClose();
      }}
    >
      <div className="w-full max-w-[820px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-b border-white/[0.07] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3
              title="差异同步"
              className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight truncate"
            >
              差异同步
            </h3>
            <p
              title={`对比本地与 ${deviceLabel} 曲库，同步缺失专辑`}
              className="text-[12px] text-[#9BA1AE] truncate mt-0.5"
            >
              对比本地与 {deviceLabel} 曲库，同步缺失专辑
            </p>
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {writableStorages.length > 1 && (
              <select
                value={activeStorageId || diff?.storageId || ''}
                disabled={loading || batchRunning}
                onChange={(e) => {
                  const nextId = e.target.value || null;
                  setActiveStorageId(nextId);
                  void loadDiff(nextId);
                }}
                aria-label="选择目标存储"
                className="px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] tabular-nums text-[#ECEEF2] disabled:opacity-50"
              >
                {writableStorages.map((st) => (
                  <option key={st.storageId} value={st.storageId}>
                    {st.name} (可用 {formatBytes(st.freeBytes)})
                  </option>
                ))}
              </select>
            )}

            <button
              type="button"
              onClick={() => void loadDiff(activeStorageId)}
              disabled={loading || batchRunning}
              title="重新比对差异"
              className="p-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors disabled:opacity-45"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin text-[#D4A853]' : ''}`} />
            </button>

            <button
              type="button"
              onClick={onClose}
              disabled={batchRunning}
              aria-label="关闭窗口"
              className="p-2 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40"
            >
              <X className="w-4 h-4" />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
          {loading && !diff ? (
            <div className="py-16 flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
              <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
              <p className="text-[13px]">正在比对本地曲库与 {deviceLabel} 目录...</p>
            </div>
          ) : error && !diff ? (
            <div className="py-14 px-6 text-center space-y-3">
              <AlertTriangle className="w-7 h-7 text-amber-400 mx-auto" />
              <p className="text-[13px] text-[#ECEEF2] font-medium break-words max-w-[520px] mx-auto">
                {error}
              </p>
              <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => void loadDiff(activeStorageId)}
                  className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
                >
                  <RefreshCw className="w-3.5 h-3.5" />
                  <span>重试比对</span>
                </button>
                <button
                  type="button"
                  disabled={dapScanning}
                  onClick={() => {
                    void (async () => {
                      await scanDapLibrary(dapDevice?.deviceId ?? null);
                      await loadDiff(activeStorageId);
                    })();
                  }}
                  className="px-3.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  <RefreshCw className={`w-3.5 h-3.5 text-[#D4A853] ${dapScanning ? 'animate-spin' : ''}`} />
                  <span>重新扫描播放器</span>
                </button>
              </div>
            </div>
          ) : diff ? (
            <>
              {/* Flattened Summary Stat Strip + Capacity Bar */}
              <div className="p-4 pb-3 border-b border-white/[0.07] space-y-2.5 shrink-0 bg-[#121419]">
                <div className="grid grid-cols-2 sm:grid-cols-4 divide-y sm:divide-y-0 sm:divide-x divide-white/[0.06] rounded-lg bg-[#0C0D10]/70 border border-white/[0.06]">
                  <div className="px-3.5 py-2.5">
                    <p className="text-[11px] text-[#9BA1AE]">待同步专辑</p>
                    <div className="mt-1 flex items-baseline gap-1.5 font-mono tabular-nums">
                      <span
                        className={`text-[18px] font-semibold ${
                          diff.missingAlbumsCount > 0 ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                        }`}
                      >
                        {diff.missingAlbumsCount}
                      </span>
                      {diff.partialAlbumsCount > 0 && (
                        <span className="text-[11px] text-amber-300">
                          +{diff.partialAlbumsCount} 部分缺失
                        </span>
                      )}
                    </div>
                  </div>

                  <div className="px-3.5 py-2.5">
                    <p className="text-[11px] text-[#9BA1AE]">已同步专辑</p>
                    <p className="mt-1 text-[18px] font-semibold font-mono tabular-nums text-emerald-400">
                      {diff.syncedAlbumsCount}
                    </p>
                  </div>

                  <div className="px-3.5 py-2.5">
                    <p className="text-[11px] text-[#9BA1AE]">缺失总大小</p>
                    <p className="mt-1 text-[15px] font-semibold font-mono tabular-nums text-[#ECEEF2]">
                      {formatBytes(diff.missingTotalBytes)}
                    </p>
                  </div>

                  <div className="px-3.5 py-2.5 min-w-0">
                    <p
                      title={`${diff.storageName || '目标存储'}可用`}
                      className="text-[11px] text-[#9BA1AE] truncate"
                    >
                      {diff.storageName || '目标存储'}可用
                    </p>
                    <p className="mt-1 text-[15px] font-semibold font-mono tabular-nums text-[#ECEEF2]">
                      {formatBytes(diff.storageFreeBytes)}
                    </p>
                  </div>
                </div>

                {/* Selected Bytes vs Free Space Bar */}
                <div className="rounded-lg bg-[#0C0D10] border border-white/[0.06] px-3.5 py-2.5 space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                    <span className="text-[#9BA1AE] font-mono tabular-nums">
                      已选{' '}
                      <span className="text-[#ECEEF2] font-semibold">
                        {selectedItems.length}
                      </span>{' '}
                      张 ({formatBytes(selectedTotalBytes)}) / 剩余可用{' '}
                      <span className="text-[#ECEEF2] font-semibold">
                        {formatBytes(storageFreeBytes)}
                      </span>
                    </span>
                    <div className="flex items-center gap-2 font-mono tabular-nums">
                      {overflowsStorage ? (
                        <>
                          <span className="text-rose-400 font-medium">
                            超出 {formatBytes(selectedTotalBytes - storageFreeBytes)}
                          </span>
                          <button
                            type="button"
                            disabled={batchRunning}
                            onClick={handleAutoFitToFreeSpace}
                            className="px-2 py-0.5 rounded bg-[#D4A853]/15 hover:bg-[#D4A853]/25 text-[#D4A853] border border-[#D4A853]/30 text-[11px] font-sans font-medium transition-colors disabled:opacity-45"
                          >
                            自动适配空间
                          </button>
                        </>
                      ) : (
                        <span className="text-[#9BA1AE]">
                          占可用空间 {selectedRatioPct}%
                          {missingTotalBytes > 0 && missingRatioPct !== selectedRatioPct
                            ? `（全量缺失 ${missingRatioPct}%）`
                            : ''}
                        </span>
                      )}
                    </div>
                  </div>

                  <div className="relative h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
                    {missingTotalBytes > 0 && (
                      <div
                        className="absolute inset-y-0 left-0 rounded-full bg-white/[0.12] transition-all duration-300"
                        style={{ width: `${Math.max(1, missingRatioPct)}%` }}
                      />
                    )}
                    <div
                      className={`relative h-full rounded-full transition-all duration-300 ${
                        overflowsStorage
                          ? 'bg-rose-500'
                          : selectedRatioPct >= 85
                            ? 'bg-amber-400'
                            : 'bg-[#D4A853]'
                      }`}
                      style={{
                        width:
                          selectedTotalBytes > 0 ? `${Math.max(2, selectedRatioPct)}%` : '0%',
                      }}
                    />
                  </div>
                </div>

                {/* Live Batch Progress Strip */}
                {batchRunning && (
                  <div className="rounded-lg bg-[#161920] border border-[#D4A853]/35 px-3.5 py-2.5 space-y-1.5">
                    <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                      <div className="flex items-center gap-2 min-w-0 flex-1">
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                        <span
                          title={batchCurrentTitle || '准备中...'}
                          className="text-[#ECEEF2] font-medium truncate"
                        >
                          正在同步：{batchCurrentTitle || '准备中...'}
                        </span>
                      </div>
                      <div className="flex items-center gap-2.5 font-mono tabular-nums text-[11px] text-[#9BA1AE] shrink-0">
                        <span className="text-[#D4A853] font-semibold">
                          {Math.min(batchDoneCount + 1, batchTotalCount)} / {batchTotalCount}
                        </span>
                        {dapSyncProgress && dapSyncProgress.speedBytesPerSec > 0 && (
                          <span>{formatSpeed(dapSyncProgress.speedBytesPerSec)}</span>
                        )}
                        {dapSyncProgress && <span>{liveSyncPct}%</span>}
                      </div>
                    </div>
                    <div className="h-1.5 w-full rounded-full bg-white/[0.07] overflow-hidden">
                      <div
                        className="h-full rounded-full bg-[#D4A853] transition-all duration-300"
                        style={{
                          width: `${
                            batchTotalCount > 0
                              ? Math.max(
                                  4,
                                  Math.round(
                                    ((batchDoneCount + liveSyncPct / 100) / batchTotalCount) * 100,
                                  ),
                                )
                              : 5
                          }%`,
                        }}
                      />
                    </div>
                  </div>
                )}

                {/* Filter Tabs + Search + Select All */}
                <div className="flex flex-wrap items-center justify-between gap-2.5">
                  <div className="flex items-center gap-1.5 flex-wrap">
                    {(
                      [
                        { id: 'pending', label: '待同步', count: pendingItems.length },
                        { id: 'missing', label: '仅缺失', count: diff.missingAlbumsCount },
                        { id: 'synced', label: '已同步', count: diff.syncedAlbumsCount },
                        { id: 'all', label: '全部', count: items.length },
                      ] as const
                    ).map((tab) => {
                      const active = filterTab === tab.id;
                      return (
                        <button
                          key={tab.id}
                          type="button"
                          onClick={() => setFilterTab(tab.id)}
                          className={`px-2.5 py-1 rounded-md text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                            active
                              ? 'bg-[#D4A853]/15 text-[#D4A853] border border-[#D4A853]/30'
                              : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] border border-white/[0.06]'
                          }`}
                        >
                          <span>{tab.label}</span>
                          <span className="font-mono text-[11px] tabular-nums opacity-80">
                            {tab.count}
                          </span>
                        </button>
                      );
                    })}
                  </div>

                  <div className="flex items-center gap-2 flex-1 sm:flex-none justify-end">
                    {selectableVisible.length > 0 && (
                      <button
                        type="button"
                        disabled={batchRunning}
                        onClick={toggleSelectAllVisible}
                        className="px-2.5 py-1 rounded-md bg-white/[0.04] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 shrink-0"
                      >
                        {allSelectableVisibleChecked ? (
                          <CheckSquare className="w-3.5 h-3.5 text-[#D4A853]" />
                        ) : (
                          <Square className="w-3.5 h-3.5" />
                        )}
                        <span>{allSelectableVisibleChecked ? '取消全选' : '全选本页'}</span>
                      </button>
                    )}

                    <div className="relative w-full sm:w-[210px]">
                      <Search className="w-3.5 h-3.5 text-[#636978] absolute left-2.5 top-1/2 -translate-y-1/2" />
                      <input
                        type="text"
                        value={searchQuery}
                        onChange={(e) => setSearchQuery(e.target.value)}
                        placeholder="筛选专辑或艺人..."
                        className="w-full pl-8 pr-7 py-1 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                      />
                      {searchQuery && (
                        <button
                          type="button"
                          onClick={() => setSearchQuery('')}
                          aria-label="清空搜索"
                          className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                        >
                          <X className="w-3 h-3" />
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              </div>

              {/* Scrollable Diff Album List */}
              <div className="flex-1 min-h-[140px] overflow-y-auto divide-y divide-white/[0.05] bg-[#0C0D10]/60">
                {visibleItems.length === 0 ? (
                  <div className="py-12 text-center space-y-2">
                    {pendingItems.length === 0 && filterTab !== 'synced' ? (
                      <>
                        <CheckCircle2 className="w-6 h-6 text-emerald-400 mx-auto" />
                        <p className="text-[13px] font-medium text-[#ECEEF2]">
                          本地曲库已全部同步至 {deviceLabel}
                        </p>
                        <p className="text-[12px] text-[#636978] tabular-nums">
                          共 {diff.syncedAlbumsCount} 张专辑一致
                        </p>
                      </>
                    ) : (
                      <>
                        <Disc3 className="w-6 h-6 text-[#636978] opacity-40 mx-auto" />
                        <p className="text-[13px] text-[#9BA1AE]">没有符合当前条件的专辑</p>
                      </>
                    )}
                  </div>
                ) : (
                  visibleItems.map((item) => {
                    const isSynced = item.status === 'synced';
                    const isPartial = item.status === 'partialOnDap';
                    const checked = selectedIdSet.has(item.localAlbumId);
                    const batchStatus = batchStatusById[item.localAlbumId];
                    const trackCountHint = isPartial
                      ? `已有 ${item.dapTrackCount}/${item.trackCount} 首`
                      : `${item.trackCount} 首`;

                    return (
                      <div
                        key={item.localAlbumId}
                        role={isSynced ? undefined : 'button'}
                        tabIndex={isSynced ? undefined : 0}
                        onClick={() => {
                          if (!isSynced) toggleItem(item.localAlbumId);
                        }}
                        onKeyDown={(e) => {
                          if (!isSynced && (e.key === 'Enter' || e.key === ' ')) {
                            e.preventDefault();
                            toggleItem(item.localAlbumId);
                          }
                        }}
                        className={`px-5 py-2.5 flex items-center gap-3 transition-colors ${
                          isSynced
                            ? 'opacity-70'
                            : checked
                              ? 'bg-[#D4A853]/[0.07] hover:bg-[#D4A853]/[0.1] cursor-pointer'
                              : 'hover:bg-white/[0.03] cursor-pointer'
                        }`}
                      >
                        <div className="w-5 flex items-center justify-center shrink-0">
                          {batchStatus === 'syncing' ? (
                            <Loader2 className="w-4 h-4 animate-spin text-[#D4A853]" />
                          ) : batchStatus === 'done' || isSynced ? (
                            <Check className="w-4 h-4 text-emerald-400" />
                          ) : batchStatus === 'failed' ? (
                            <AlertTriangle className="w-4 h-4 text-rose-400" />
                          ) : checked ? (
                            <CheckSquare className="w-4 h-4 text-[#D4A853]" />
                          ) : (
                            <Square className="w-4 h-4 text-[#636978]" />
                          )}
                        </div>

                        {/* Album Title + Plain Mono Specs Separated by · (0 Spec Pill Borders) */}
                        <div className="min-w-0 flex-1">
                          <p
                            title={item.title}
                            className="text-[13px] font-medium text-[#ECEEF2] truncate"
                          >
                            {item.title}
                          </p>
                          <div className="flex flex-wrap items-center gap-x-1.5 text-[11px] font-mono tabular-nums text-[#9BA1AE] mt-0.5">
                            <span className="font-sans truncate max-w-[180px]">
                              {item.artist || '未知艺人'}
                            </span>
                            {item.formatBadge && (
                              <>
                                <span className="text-[#636978]">·</span>
                                <span>{item.formatBadge}</span>
                              </>
                            )}
                            <span className="text-[#636978]">·</span>
                            <span>{trackCountHint}</span>
                          </div>
                        </div>

                        <span className="font-mono text-[11px] tabular-nums text-[#9BA1AE] shrink-0 w-20 text-right">
                          {formatBytes(item.estimatedBytes)}
                        </span>

                        {/* Single Status Badge per Row */}
                        <div className="w-20 flex justify-end shrink-0">
                          {batchStatus === 'syncing' ? (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-[#D4A853]/15 text-[#D4A853] border border-[#D4A853]/30">
                              同步中
                            </span>
                          ) : batchStatus === 'done' ? (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-emerald-500/15 text-emerald-300 border border-emerald-500/30">
                              已写入
                            </span>
                          ) : batchStatus === 'failed' ? (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-rose-500/15 text-rose-300 border border-rose-500/30">
                              失败
                            </span>
                          ) : isSynced ? (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-emerald-500/12 text-emerald-300 border border-emerald-500/25">
                              已同步
                            </span>
                          ) : isPartial ? (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-amber-500/12 text-amber-300 border border-amber-400/25">
                              部分缺失
                            </span>
                          ) : (
                            <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/25">
                              未同步
                            </span>
                          )}
                        </div>
                      </div>
                    );
                  })
                )}
              </div>
            </>
          ) : null}
        </div>

        {/* Footer Actions */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-t border-white/[0.07] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="text-[12px] font-mono tabular-nums text-[#9BA1AE] min-w-0">
            {batchRunning ? (
              <span>
                队列进度：{batchDoneCount} / {batchTotalCount} 张专辑
              </span>
            ) : (
              <span>
                已选择 <strong className="text-[#ECEEF2]">{selectedItems.length}</strong> 张专辑 ·{' '}
                <strong className={overflowsStorage ? 'text-rose-400' : 'text-[#D4A853]'}>
                  {formatBytes(selectedTotalBytes)}
                </strong>
              </span>
            )}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            {batchRunning ? (
              <button
                type="button"
                onClick={() => {
                  cancelBatchRef.current = true;
                }}
                className="px-4 py-1.5 rounded-lg bg-rose-500/15 hover:bg-rose-500/25 border border-rose-500/30 text-rose-300 text-[12px] font-medium transition-colors"
              >
                停止后续队列
              </button>
            ) : (
              <>
                {failedAlbumIds.length > 0 && (
                  <button
                    type="button"
                    onClick={() => setSelectedIds(failedAlbumIds)}
                    className="px-3 py-1.5 rounded-lg bg-amber-500/12 hover:bg-amber-500/20 border border-amber-500/30 text-amber-300 text-[12px] font-medium tabular-nums inline-flex items-center gap-1.5 transition-colors"
                  >
                    <RefreshCw className="w-3.5 h-3.5" />
                    <span>仅选失败项 ({failedAlbumIds.length})</span>
                  </button>
                )}
                <button
                  type="button"
                  onClick={onClose}
                  className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[12px] transition-colors"
                >
                  关闭
                </button>
                <button
                  type="button"
                  disabled={!diff || loading || selectedItems.length === 0 || overflowsStorage}
                  onClick={() => void handleStartBatchSync()}
                  className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium tabular-nums text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  <Upload className="w-3.5 h-3.5" />
                  <span>同步已选 ({selectedItems.length})</span>
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
