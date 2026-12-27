import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  Check,
  ChevronRight,
  FolderOpen,
  Loader2,
  RefreshCw,
  X,
} from 'lucide-react';
import type {
  BatchRenamePreviewItem,
  BatchRenameRequest,
  LocalAlbum,
} from '../../types/ipc';
import { parseIpcError, tauriApi } from '../../api/tauri';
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

export interface BatchMetaModalProps {
  open: boolean;
  albums: readonly LocalAlbum[];
  onClose: () => void;
  onCompleted?: () => void;
}

const TEMPLATE_PRESETS: ReadonlyArray<{ label: string; value: string }> = [
  { label: '{artist} - {album}', value: '{artist} - {album}' },
  { label: '{artist} - {album} [{format}]', value: '{artist} - {album} [{format}]' },
  { label: '{album} [{format}]', value: '{album} [{format}]' },
];

const TEMPLATE_TOKENS: ReadonlyArray<{ token: string; hint: string }> = [
  { token: '{artist}', hint: '艺人' },
  { token: '{album}', hint: '专辑名' },
  { token: '{format}', hint: '音频规格' },
];

function extractFolderBasename(folderPath: string): string {
  const trimmed = (folderPath || '').trim().replace(/[\\/]+$/, '');
  if (!trimmed) return '—';
  const parts = trimmed.split(/[\\/]+/);
  return parts[parts.length - 1] || trimmed;
}

export const BatchMetaModal: React.FC<BatchMetaModalProps> = ({
  open,
  albums,
  onClose,
  onCompleted,
}) => {
  const defaultFolderTemplate = useAppStore((s) => s.settings.folderTemplate);
  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const pushToast = useAppStore((s) => s.pushToast);

  const [overrideArtist, setOverrideArtist] = useState('');
  const [renameFolders, setRenameFolders] = useState(true);
  const [folderTemplate, setFolderTemplate] = useState(
    defaultFolderTemplate || '{artist} - {album} [{format}]',
  );
  const [updateEmbeddedTags, setUpdateEmbeddedTags] = useState(true);

  const [previewItems, setPreviewItems] = useState<BatchRenamePreviewItem[]>([]);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState<string | null>(null);

  const templateInputRef = useRef<HTMLInputElement | null>(null);
  const modalRef = useRef<HTMLDivElement | null>(null);
  const previewSeqRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const albumIds = useMemo(() => albums.map((a) => a.id), [albums]);
  const albumIdsKey = useMemo(() => albumIds.join('|'), [albumIds]);

  const distinctExistingArtists = useMemo(() => {
    const seen = new Set<string>();
    const list: string[] = [];
    for (const album of albums) {
      const artist = (album.artist || '').trim();
      if (artist && !seen.has(artist)) {
        seen.add(artist);
        list.push(artist);
        if (list.length >= 4) break;
      }
    }
    return list;
  }, [albums]);

  useEffect(() => {
    if (!open) return;
    setOverrideArtist('');
    setRenameFolders(true);
    setFolderTemplate(defaultFolderTemplate || '{artist} - {album} [{format}]');
    setUpdateEmbeddedTags(true);
    setPreviewError(null);
    setApplyError(null);
  }, [open, defaultFolderTemplate]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!applying) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, applying, onClose]);

  const buildRequest = useCallback((): BatchRenameRequest => {
    const trimmedArtist = overrideArtist.trim();
    const trimmedTemplate = folderTemplate.trim();
    return {
      albumIds,
      overrideArtist: trimmedArtist.length > 0 ? trimmedArtist : null,
      folderTemplate: renameFolders ? trimmedTemplate || '{artist} - {album}' : null,
      renameFolders,
      updateEmbeddedTags,
    };
  }, [albumIds, folderTemplate, overrideArtist, renameFolders, updateEmbeddedTags]);

  const runPreview = useCallback(async () => {
    if (!open || albumIds.length === 0) {
      setPreviewItems([]);
      setPreviewLoading(false);
      return;
    }
    const seq = ++previewSeqRef.current;
    setPreviewLoading(true);
    setPreviewError(null);
    try {
      const items = await tauriApi.libraryPreviewBatchRename(buildRequest());
      if (!mountedRef.current || seq !== previewSeqRef.current) return;
      setPreviewItems(items);
    } catch (err) {
      if (!mountedRef.current || seq !== previewSeqRef.current) return;
      const parsed = parseIpcError(err);
      setPreviewError(parsed.message);
    } finally {
      if (mountedRef.current && seq === previewSeqRef.current) {
        setPreviewLoading(false);
      }
    }
  }, [albumIds.length, buildRequest, open]);

  useEffect(() => {
    if (!open) return;
    if (albumIds.length === 0) {
      setPreviewItems([]);
      return;
    }
    const timer = window.setTimeout(() => {
      void runPreview();
    }, 220);
    return () => window.clearTimeout(timer);
  }, [
    open,
    albumIdsKey,
    albumIds.length,
    overrideArtist,
    renameFolders,
    folderTemplate,
    updateEmbeddedTags,
    runPreview,
  ]);

  const handleInsertToken = (token: string) => {
    if (!renameFolders || applying) return;
    const input = templateInputRef.current;
    if (!input) {
      setFolderTemplate((prev) => `${prev}${prev.endsWith(' ') || !prev ? '' : ' '}${token}`);
      return;
    }
    const start = input.selectionStart ?? folderTemplate.length;
    const end = input.selectionEnd ?? folderTemplate.length;
    const next = `${folderTemplate.slice(0, start)}${token}${folderTemplate.slice(end)}`;
    setFolderTemplate(next);
    window.requestAnimationFrame(() => {
      input.focus();
      const cursor = start + token.length;
      input.setSelectionRange(cursor, cursor);
    });
  };

  const previewStats = useMemo(() => {
    let artistChanges = 0;
    let folderRenames = 0;
    let conflicts = 0;
    let actionable = 0;
    for (const item of previewItems) {
      const artistChanged = item.currentArtist.trim() !== item.nextArtist.trim();
      const folderChanged =
        item.willRenameFolder &&
        extractFolderBasename(item.currentFolder) !== extractFolderBasename(item.nextFolder);
      if (item.conflict) {
        conflicts += 1;
      } else {
        if (artistChanged) artistChanges += 1;
        if (folderChanged) folderRenames += 1;
        if (artistChanged || folderChanged) actionable += 1;
      }
    }
    return { artistChanges, folderRenames, conflicts, actionable };
  }, [previewItems]);

  const totalTrackCount = useMemo(
    () => albums.reduce((sum, album) => sum + (album.trackCount || 0), 0),
    [albums],
  );

  const canSubmit =
    !applying &&
    albums.length > 0 &&
    (overrideArtist.trim().length > 0 || renameFolders) &&
    !(previewItems.length > 0 && previewStats.conflicts === previewItems.length);

  const handleApply = async () => {
    if (!canSubmit) return;
    setApplying(true);
    setApplyError(null);
    try {
      const res = await tauriApi.libraryExecuteBatchRename(buildRequest());
      await refreshLibrary();
      if (!mountedRef.current) return;

      const detailParts: string[] = [`更新专辑 ${res.updatedAlbums} 张`];
      if (res.renamedFolders > 0) {
        detailParts.push(`重命名目录 ${res.renamedFolders} 个`);
      }
      if (res.updatedTagsCount > 0) {
        detailParts.push(`更新标签 ${res.updatedTagsCount} 首`);
      }
      if (res.skippedConflicts > 0) {
        detailParts.push(`跳过冲突 ${res.skippedConflicts} 项`);
      }
      if (res.errors.length > 0) {
        detailParts.push(`失败 ${res.errors.length} 项`);
      }

      pushToast({
        tone: res.errors.length > 0 || res.skippedConflicts > 0 ? 'warning' : 'success',
        title: '批量修改已完成',
        description: detailParts.join(' · '),
      });

      onCompleted?.();
      onClose();
    } catch (err) {
      if (!mountedRef.current) return;
      const parsed = parseIpcError(err);
      setApplyError(parsed.message);
      pushToast({
        tone: 'error',
        title: '批量修改元数据失败',
        description: parsed.message,
      });
    } finally {
      if (mountedRef.current) {
        setApplying(false);
      }
    }
  };

  if (!open) return null;

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="批量编辑元数据与目录"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !applying) {
          onClose();
        }
      }}
    >
      <div className="w-full max-w-[880px] max-h-[88vh] rounded-xl bg-[#121419] border border-white/[0.08] shadow-popover flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-5 py-4 bg-[#0C0D10] border-b border-white/[0.08] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2.5">
              <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight">
                批量编辑元数据与目录
              </h3>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0">
                已选 {albums.length} 张专辑 · {totalTrackCount} 首曲目
              </span>
            </div>
            <p className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              统一修改专辑艺人与文件夹命名格式
            </p>
          </div>

          <button
            type="button"
            onClick={onClose}
            disabled={applying}
            aria-label="关闭批量编辑窗口"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          {/* Controls Panel */}
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-3.5">
            {/* Left Card: Unified Override Artist + Embedded Tags */}
            <div className="rounded-lg bg-[#161920] border border-white/[0.08] p-3.5 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <label
                  htmlFor="batch-meta-override-artist"
                  className="text-[13px] font-medium text-[#ECEEF2]"
                >
                  统一艺人名称（可选）
                </label>
                {overrideArtist.trim().length > 0 && (
                  <button
                    type="button"
                    disabled={applying}
                    onClick={() => setOverrideArtist('')}
                    className="text-[11px] text-[#9BA1AE] hover:text-[#D4A853] transition-colors"
                  >
                    清空
                  </button>
                )}
              </div>

              <input
                id="batch-meta-override-artist"
                type="text"
                value={overrideArtist}
                disabled={applying}
                onChange={(e) => setOverrideArtist(e.target.value)}
                placeholder="留空则保留各专辑原有艺人"
                className="w-full rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 px-3 py-2 text-[13px] text-[#ECEEF2] placeholder-[#636978] focus:outline-none transition-colors disabled:opacity-50"
              />

              {distinctExistingArtists.length > 0 && (
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="text-[11px] text-[#636978]">常用：</span>
                  {distinctExistingArtists.map((artist) => (
                    <button
                      key={artist}
                      type="button"
                      disabled={applying}
                      onClick={() => setOverrideArtist(artist)}
                      title={`填入艺人：${artist}`}
                      className={`max-w-[160px] truncate px-2 py-0.5 rounded border text-[11px] transition-colors ${
                        overrideArtist.trim() === artist
                          ? 'bg-[#D4A853]/15 border-[#D4A853]/40 text-[#D4A853]'
                          : 'bg-[#0C0D10] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
                      }`}
                    >
                      {artist}
                    </button>
                  ))}
                </div>
              )}

              <label
                className={`pt-1 flex items-start gap-2.5 select-none ${
                  applying ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'
                }`}
              >
                <input
                  type="checkbox"
                  checked={updateEmbeddedTags}
                  disabled={applying}
                  onChange={(e) => setUpdateEmbeddedTags(e.target.checked)}
                  className="mt-0.5 w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none"
                />
                <div className="min-w-0">
                  <p className="text-[12px] font-medium text-[#ECEEF2]">
                    同步写入音频文件内嵌标签
                  </p>
                  <p className="text-[11px] text-[#636978] leading-relaxed">
                    艺人厂牌或唱片编号变更时更新文件元数据
                  </p>
                </div>
              </label>
            </div>

            {/* Right Card: Folder Rename Toggle & Template */}
            <div className="rounded-lg bg-[#161920] border border-white/[0.08] p-3.5 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <label
                  className={`inline-flex items-center gap-2 select-none ${
                    applying ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'
                  }`}
                >
                  <input
                    type="checkbox"
                    checked={renameFolders}
                    disabled={applying}
                    onChange={(e) => setRenameFolders(e.target.checked)}
                    className="w-3.5 h-3.5 rounded border-white/20 bg-[#0C0D10] accent-[#D4A853] focus:ring-0 focus:outline-none"
                  />
                  <span className="text-[13px] font-medium text-[#ECEEF2]">
                    按模板重命名专辑目录
                  </span>
                </label>

                <span className="text-[11px] font-mono text-[#636978]">同级目录</span>
              </div>

              <input
                ref={templateInputRef}
                type="text"
                value={folderTemplate}
                disabled={!renameFolders || applying}
                onChange={(e) => setFolderTemplate(e.target.value)}
                placeholder="{artist} - {album} [{format}]"
                className="w-full rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 px-3 py-2 text-[13px] font-mono text-[#ECEEF2] placeholder-[#636978] focus:outline-none transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
              />

              {/* Preset Templates */}
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11px] text-[#636978]">模板：</span>
                {TEMPLATE_PRESETS.map((preset) => {
                  const active = folderTemplate.trim() === preset.value;
                  return (
                    <button
                      key={preset.value}
                      type="button"
                      disabled={!renameFolders || applying}
                      onClick={() => setFolderTemplate(preset.value)}
                      className={`px-2 py-0.5 rounded border text-[11px] font-mono transition-colors disabled:opacity-40 disabled:cursor-not-allowed ${
                        active
                          ? 'bg-[#D4A853]/15 border-[#D4A853]/40 text-[#D4A853]'
                          : 'bg-[#0C0D10] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
                      }`}
                    >
                      {preset.label}
                    </button>
                  );
                })}
              </div>

              {/* Token Quick-Insert */}
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11px] text-[#636978]">变量：</span>
                {TEMPLATE_TOKENS.map(({ token, hint }) => (
                  <button
                    key={token}
                    type="button"
                    disabled={!renameFolders || applying}
                    onClick={() => handleInsertToken(token)}
                    className="px-2 py-0.5 rounded bg-white/[0.04] hover:bg-white/[0.09] border border-white/[0.08] text-[11px] font-mono text-[#ECEEF2] inline-flex items-center gap-1 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                  >
                    <span className="text-[#D4A853]">{token}</span>
                    <span className="font-sans text-[#9BA1AE]">{hint}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>

          {/* Preview Summary Strip (Plain Mono Text without Pill Borders) */}
          <div className="flex flex-wrap items-center justify-between gap-2.5 px-1">
            <div className="flex flex-wrap items-center gap-2 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
              <span>
                艺人变更 <strong className="text-[#ECEEF2] font-semibold">{previewStats.artistChanges}</strong> 张
              </span>
              <span className="text-[#636978]">·</span>
              <span>
                目录改名 <strong className="text-[#ECEEF2] font-semibold">{previewStats.folderRenames}</strong> 个
              </span>
              {previewStats.conflicts > 0 && (
                <>
                  <span className="text-[#636978]">·</span>
                  <span className="text-amber-300 inline-flex items-center gap-1">
                    <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
                    <span>{previewStats.conflicts} 项路径冲突将跳过</span>
                  </span>
                </>
              )}
            </div>

            <button
              type="button"
              disabled={previewLoading || applying || albums.length === 0}
              onClick={() => void runPreview()}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <RefreshCw className={`w-3.5 h-3.5 text-[#D4A853] ${previewLoading ? 'animate-spin' : ''}`} />
              <span>刷新预览</span>
            </button>
          </div>

          {/* Error Banner */}
          {(previewError || applyError) && (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-3.5 py-2.5 flex items-center justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-2.5 min-w-0 flex-1">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <p className="text-[12px] leading-relaxed break-words">
                  {applyError || previewError}
                </p>
              </div>
              {!applying && !previewLoading && (
                <button
                  type="button"
                  onClick={() => void (applyError ? handleApply() : runPreview())}
                  className="px-2.5 py-1 rounded-md bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
                >
                  <RefreshCw className="w-3 h-3 text-[#D4A853]" />
                  <span>重试</span>
                </button>
              )}
            </div>
          )}

          {/* Live Preview Table */}
          <div className="rounded-lg bg-[#0C0D10] border border-white/[0.08] overflow-hidden">
            <div className="max-h-[300px] overflow-y-auto">
              {previewLoading && previewItems.length === 0 ? (
                <div className="py-12 flex flex-col items-center justify-center gap-2.5 text-center">
                  <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                  <p className="text-[12px] text-[#9BA1AE]">正在生成变更预览...</p>
                </div>
              ) : previewItems.length === 0 ? (
                <div className="py-10 text-center text-[12px] text-[#636978]">
                  未选择可预览的本地专辑
                </div>
              ) : (
                <table className="w-full border-collapse text-left">
                  <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.08]">
                    <tr className="text-[11px] font-medium text-[#9BA1AE]">
                      <th className="py-2.5 pl-3.5 pr-2 w-[24%]">专辑</th>
                      <th className="py-2.5 px-2 w-[24%]">艺人</th>
                      <th className="py-2.5 px-2 w-[38%]">目录名称</th>
                      <th className="py-2.5 pl-2 pr-3.5 w-[14%] text-right">状态</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-white/[0.05] text-[12px]">
                    {previewItems.map((item) => {
                      const artistChanged =
                        item.currentArtist.trim() !== item.nextArtist.trim();
                      const curDirName = extractFolderBasename(item.currentFolder);
                      const nextDirName = extractFolderBasename(item.nextFolder);
                      const folderChanged = item.willRenameFolder && curDirName !== nextDirName;
                      const hasConflict = Boolean(item.conflict);

                      return (
                        <tr
                          key={item.albumId}
                          className={`transition-colors ${
                            hasConflict
                              ? 'bg-amber-500/[0.05]'
                              : artistChanged || folderChanged
                                ? 'hover:bg-white/[0.03]'
                                : 'opacity-70 hover:opacity-100'
                          }`}
                        >
                          <td className="py-2.5 pl-3.5 pr-2 max-w-[180px]">
                            <p
                              title={item.currentTitle}
                              className="text-[13px] font-medium text-[#ECEEF2] truncate"
                            >
                              {item.currentTitle || '未命名专辑'}
                            </p>
                          </td>

                          <td className="py-2.5 px-2 max-w-[200px]">
                            {artistChanged ? (
                              <div className="flex items-center gap-1.5 min-w-0">
                                <span
                                  title={item.currentArtist}
                                  className="text-[#9BA1AE] line-through truncate max-w-[84px]"
                                >
                                  {item.currentArtist || '未知'}
                                </span>
                                <ChevronRight className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                                <span
                                  title={item.nextArtist}
                                  className="text-[#D4A853] font-medium truncate"
                                >
                                  {item.nextArtist}
                                </span>
                              </div>
                            ) : (
                              <span
                                title={item.currentArtist}
                                className="text-[#9BA1AE] truncate block"
                              >
                                {item.currentArtist || '未知艺人'}
                              </span>
                            )}
                          </td>

                          <td className="py-2.5 px-2 max-w-[320px]">
                            {renameFolders ? (
                              folderChanged ? (
                                <div className="space-y-0.5 min-w-0 font-mono text-[11px]">
                                  <div className="flex items-center gap-1.5 text-[#9BA1AE] min-w-0">
                                    <FolderOpen className="w-3 h-3 text-[#636978] shrink-0" />
                                    <span title={item.currentFolder} className="truncate">
                                      {curDirName}
                                    </span>
                                  </div>
                                  <div className="flex items-center gap-1.5 text-emerald-300 min-w-0">
                                    <ChevronRight className="w-3 h-3 text-emerald-400 shrink-0" />
                                    <span title={item.nextFolder} className="truncate font-medium">
                                      {nextDirName}
                                    </span>
                                  </div>
                                </div>
                              ) : (
                                <div className="flex items-center gap-1.5 font-mono text-[11px] text-[#636978] min-w-0">
                                  <FolderOpen className="w-3 h-3 shrink-0" />
                                  <span title={item.currentFolder} className="truncate">
                                    {curDirName}
                                  </span>
                                </div>
                              )
                            ) : (
                              <span className="text-[11px] text-[#636978]">保持不变</span>
                            )}
                          </td>

                          <td className="py-2.5 pl-2 pr-3.5 text-right whitespace-nowrap">
                            {hasConflict ? (
                              <span
                                title={item.conflict || '目标路径冲突'}
                                className="inline-flex items-center px-2 py-0.5 rounded bg-amber-500/12 border border-amber-500/30 text-[11px] font-medium tabular-nums text-amber-300 max-w-[140px] truncate"
                              >
                                <span className="truncate">{item.conflict}</span>
                              </span>
                            ) : artistChanged || folderChanged ? (
                              <span className="inline-flex items-center px-2 py-0.5 rounded bg-emerald-500/10 border border-emerald-500/25 text-[11px] font-medium text-emerald-300">
                                可应用
                              </span>
                            ) : (
                              <span className="text-[11px] text-[#636978]">
                                无变化
                              </span>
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
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 bg-[#0C0D10] border-t border-white/[0.08] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
            {previewLoading
              ? '正在生成变更预览...'
              : `待变更 ${previewStats.actionable} 张 · 冲突跳过 ${previewStats.conflicts} 张`}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              onClick={onClose}
              disabled={applying}
              className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[12px] font-medium transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              取消
            </button>
            <button
              type="button"
              disabled={!canSubmit}
              onClick={() => void handleApply()}
              className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#0C0D10] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              {applying ? (
                <>
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                  <span>正在应用...</span>
                </>
              ) : (
                <>
                  <Check className="w-3.5 h-3.5" />
                  <span>应用修改</span>
                </>
              )}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};

export default BatchMetaModal;
