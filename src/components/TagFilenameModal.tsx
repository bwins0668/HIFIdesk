import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  Check,
  Loader2,
  RefreshCw,
  X,
} from 'lucide-react';
import type { TagFilenameDiffItem, TagFilenamePreviewResult } from '../types/ipc';
import { parseIpcError, tauriApi } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';

type TagFilenameDirection = 'tagsToFilename' | 'filenameToTags';

interface TemplatePreset {
  value: string;
  label: string;
  mono?: boolean;
}

const TAGS_TO_FILENAME_PRESETS: TemplatePreset[] = [
  { value: '{track:02} {title}', label: '{track:02} {title}', mono: true },
  {
    value: '{track:02} - {artist} - {title}',
    label: '{track:02} - {artist} - {title}',
    mono: true,
  },
  { value: '{disc}-{track:02} {title}', label: '{disc}-{track:02} {title}', mono: true },
  {
    value: '{disc}-{track:02} - {artist} - {title}',
    label: '{disc}-{track:02} - {artist} - {title}',
    mono: true,
  },
];

const FILENAME_TO_TAGS_PRESETS: TemplatePreset[] = [
  { value: 'auto', label: '自动推导 (auto)', mono: false },
  {
    value: '{track} - {artist} - {title}',
    label: '{track} - {artist} - {title}',
    mono: true,
  },
  { value: '{track}. {title}', label: '{track}. {title}', mono: true },
  { value: '{disc}-{track} {title}', label: '{disc}-{track} {title}', mono: true },
];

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

function formatTrackPrefix(discNo: number, trackNo: number, includeDisc: boolean): string {
  const tr = trackNo > 0 ? String(trackNo).padStart(2, '0') : '00';
  if (includeDisc && discNo > 0) {
    return `${discNo}-${tr}`;
  }
  return tr;
}

const TagFilenameModalContent: React.FC = () => {
  const tagFilenameAlbumId = useAppStore((s) => s.tagFilenameAlbumId);
  const tagFilenameAlbumTitle = useAppStore((s) => s.tagFilenameAlbumTitle);
  const closeTagFilenameModal = useAppStore((s) => s.closeTagFilenameModal);
  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const loadAlbumTracks = useAppStore((s) => s.loadAlbumTracks);
  const refreshFavoriteTracks = useAppStore((s) => s.refreshFavoriteTracks);
  const refreshAllLocalTracks = useAppStore((s) => s.refreshAllLocalTracks);
  const pushToast = useAppStore((s) => s.pushToast);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);
  const previewSeqRef = useRef(0);

  const [direction, setDirection] = useState<TagFilenameDirection>('tagsToFilename');
  const [renameTemplate, setRenameTemplate] = useState<string>('{track:02} {title}');
  const [parsePattern, setParsePattern] = useState<string>('auto');
  const [onlyFillEmpty, setOnlyFillEmpty] = useState<boolean>(true);
  const [reloadTick, setReloadTick] = useState<number>(0);

  const [preview, setPreview] = useState<TagFilenamePreviewResult | null>(null);
  const [previewLoading, setPreviewLoading] = useState<boolean>(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [applying, setApplying] = useState<boolean>(false);

  const activeTemplate = direction === 'tagsToFilename' ? renameTemplate : parsePattern;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!applying) {
          closeTagFilenameModal();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [applying, closeTagFilenameModal]);

  useEffect(() => {
    if (!tagFilenameAlbumId) {
      setPreview(null);
      setPreviewLoading(false);
      setPreviewError(null);
      return;
    }

    const seq = ++previewSeqRef.current;
    setPreviewLoading(true);
    setPreviewError(null);

    void tauriApi
      .libraryPreviewTagFilename({
        albumId: tagFilenameAlbumId,
        direction,
        template: activeTemplate,
        onlyFillEmpty: direction === 'filenameToTags' ? onlyFillEmpty : false,
      })
      .then((res) => {
        if (!mountedRef.current || previewSeqRef.current !== seq) return;
        setPreview(res);
        setPreviewLoading(false);
        setPreviewError(null);
      })
      .catch((err) => {
        if (!mountedRef.current || previewSeqRef.current !== seq) return;
        setPreviewLoading(false);
        setPreviewError(parseIpcError(err).message);
      });
  }, [tagFilenameAlbumId, direction, activeTemplate, onlyFillEmpty, reloadTick]);

  const hasMultiDisc = useMemo(() => {
    if (!preview) return false;
    return preview.items.some((item) => item.oldDiscNo > 1 || item.newDiscNo > 1);
  }, [preview]);

  const handleApply = async () => {
    if (
      !tagFilenameAlbumId ||
      !preview ||
      applying ||
      previewLoading ||
      preview.changeableCount === 0 ||
      preview.conflictCount > 0
    ) {
      return;
    }

    setApplying(true);
    try {
      const res = await tauriApi.libraryApplyTagFilename({
        albumId: tagFilenameAlbumId,
        direction,
        template: activeTemplate,
        onlyFillEmpty: direction === 'filenameToTags' ? onlyFillEmpty : false,
        trackIds: null,
      });

      const refreshOps: Promise<unknown>[] = [
        refreshLibrary(),
        loadAlbumTracks(tagFilenameAlbumId),
        refreshFavoriteTracks(),
      ];
      if (useAppStore.getState().allLocalTracks.length > 0) {
        refreshOps.push(refreshAllLocalTracks());
      }
      await Promise.allSettled(refreshOps);

      pushToast({
        tone: 'success',
        title: `已整理 ${res.updatedCount} 轨，已保留收藏与播放记录`,
        description: res.skippedCount > 0 ? `跳过 ${res.skippedCount} 轨` : undefined,
      });

      if (mountedRef.current) {
        setApplying(false);
      }
      closeTagFilenameModal();
    } catch (err) {
      if (mountedRef.current) {
        setApplying(false);
      }
      pushToast({
        tone: 'error',
        title: '标签与文件名整理失败',
        description: parseIpcError(err).message,
      });
    }
  };

  const subtitle =
    tagFilenameAlbumTitle?.trim() || preview?.albumTitle?.trim() || '本地无损专辑';
  const presets =
    direction === 'tagsToFilename' ? TAGS_TO_FILENAME_PRESETS : FILENAME_TO_TAGS_PRESETS;
  const canConfirm =
    Boolean(preview) &&
    !previewLoading &&
    !previewError &&
    !applying &&
    (preview?.changeableCount ?? 0) > 0 &&
    (preview?.conflictCount ?? 0) === 0;

  const renderDiffCells = (item: TagFilenameDiffItem) => {
    if (direction === 'tagsToFilename') {
      return (
        <>
          <td className="py-2 px-2.5 max-w-[240px]">
            <p
              title={item.filePath || item.oldFileName}
              className="font-mono text-[12px] text-[#9BA1AE] truncate"
            >
              {item.oldFileName || '—'}
            </p>
            {item.skipped && item.skipReason && (
              <p title={item.skipReason} className="text-[11px] text-[#636978] truncate mt-0.5">
                {item.skipReason}
              </p>
            )}
          </td>
          <td className="py-2 px-2.5 max-w-[260px]">
            {item.skipped ? (
              <span className="font-mono text-[12px] text-[#636978]">—</span>
            ) : (
              <>
                <p
                  title={item.newFileName}
                  className={`font-mono text-[12px] truncate ${
                    item.conflictError
                      ? 'text-rose-300 font-medium'
                      : item.changed
                        ? 'text-[#D4A853] font-medium'
                        : 'text-[#636978]'
                  }`}
                >
                  {item.newFileName || item.oldFileName || '—'}
                </p>
                {item.conflictError && (
                  <p
                    title={item.conflictError}
                    className="text-[11px] text-rose-300/90 truncate mt-0.5"
                  >
                    {item.conflictError}
                  </p>
                )}
              </>
            )}
          </td>
        </>
      );
    }

    const showDiscDiff =
      hasMultiDisc || item.oldDiscNo !== item.newDiscNo || item.newDiscNo > 1;
    const oldTrackPrefix = formatTrackPrefix(item.oldDiscNo, item.oldTrackNo, showDiscDiff);
    const newTrackPrefix = formatTrackPrefix(item.newDiscNo, item.newTrackNo, showDiscDiff);
    const trackNoChanged =
      item.oldTrackNo !== item.newTrackNo || item.oldDiscNo !== item.newDiscNo;
    const titleChanged = item.oldTitle !== item.newTitle;
    const artistChanged = item.oldArtist !== item.newArtist;
    const showArtistLine = Boolean(item.oldArtist || item.newArtist);

    return (
      <>
        <td className="py-2 px-2.5 max-w-[240px]">
          <div
            title={`${item.oldFileName}\n${oldTrackPrefix} ${item.oldTitle || '（空）'}`}
            className="text-[12px] text-[#9BA1AE] truncate"
          >
            <span className="font-mono tabular-nums text-[#636978] mr-1.5">
              {oldTrackPrefix}
            </span>
            <span>{item.oldTitle || '（空）'}</span>
          </div>
          {showArtistLine && (
            <p
              title={item.oldArtist || '（空）'}
              className="text-[11px] text-[#636978] truncate mt-0.5"
            >
              {item.oldArtist || '（空）'}
            </p>
          )}
          {item.skipped && item.skipReason && (
            <p title={item.skipReason} className="text-[11px] text-[#636978] truncate mt-0.5">
              {item.skipReason}
            </p>
          )}
        </td>
        <td className="py-2 px-2.5 max-w-[260px]">
          {item.skipped ? (
            <span className="font-mono text-[12px] text-[#636978]">—</span>
          ) : (
            <>
              <div
                title={`${newTrackPrefix} ${item.newTitle || '（空）'}`}
                className="text-[12px] truncate"
              >
                <span
                  className={`font-mono tabular-nums mr-1.5 ${
                    trackNoChanged ? 'text-[#D4A853] font-medium' : 'text-[#636978]'
                  }`}
                >
                  {newTrackPrefix}
                </span>
                <span
                  className={
                    titleChanged ? 'text-[#D4A853] font-medium' : 'text-[#9BA1AE]'
                  }
                >
                  {item.newTitle || '（空）'}
                </span>
              </div>
              {showArtistLine && (
                <p
                  title={item.newArtist || '（空）'}
                  className={`text-[11px] truncate mt-0.5 ${
                    artistChanged ? 'text-emerald-300 font-medium' : 'text-[#636978]'
                  }`}
                >
                  {item.newArtist || '（空）'}
                </p>
              )}
              {item.conflictError && (
                <p
                  title={item.conflictError}
                  className="text-[11px] text-rose-300/90 truncate mt-0.5"
                >
                  {item.conflictError}
                </p>
              )}
            </>
          )}
        </td>
      </>
    );
  };

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="标签与文件名整理"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !applying) {
          closeTagFilenameModal();
        }
      }}
    >
      <div className="w-full max-w-[720px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] shadow-popover overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 border-b border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex-1">
            <h3 className="text-[15px] font-semibold text-[#ECEEF2] tracking-tight truncate">
              标签与文件名整理
            </h3>
            <p title={subtitle} className="text-[12px] text-[#9BA1AE] truncate mt-0.5">
              {subtitle}
            </p>
          </div>

          <button
            type="button"
            onClick={closeTagFilenameModal}
            disabled={applying}
            aria-label="关闭标签与文件名整理"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="p-4 sm:p-5 flex-1 min-h-0 overflow-y-auto space-y-4">
          {/* 2-Direction Switcher */}
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="inline-flex items-center gap-1 p-1 rounded-lg bg-[#0C0D10] border border-white/[0.07]">
              <button
                type="button"
                disabled={applying}
                onClick={() => setDirection('tagsToFilename')}
                className={`px-3 py-1.5 rounded-md text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 ${
                  direction === 'tagsToFilename'
                    ? 'bg-[#D4A853]/15 text-[#D4A853]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                }`}
              >
                <span>标签</span>
                <ArrowRight className="w-3 h-3 shrink-0" />
                <span>规范文件名</span>
              </button>

              <button
                type="button"
                disabled={applying}
                onClick={() => setDirection('filenameToTags')}
                className={`px-3 py-1.5 rounded-md text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 ${
                  direction === 'filenameToTags'
                    ? 'bg-[#D4A853]/15 text-[#D4A853]'
                    : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
                }`}
              >
                <span>文件名</span>
                <ArrowRight className="w-3 h-3 shrink-0" />
                <span>补全内嵌标签</span>
              </button>
            </div>

            {previewLoading && preview && (
              <span className="inline-flex items-center gap-1.5 text-[11px] font-mono text-[#9BA1AE]">
                <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
                <span>更新预览...</span>
              </span>
            )}
          </div>

          {/* Template / Pattern Pills */}
          <div className="space-y-2">
            <span className="block text-[11px] font-medium text-[#9BA1AE]">
              {direction === 'tagsToFilename' ? '目标文件名模板' : '文件名解析规则'}
            </span>
            <div className="flex flex-wrap items-center gap-1.5">
              {presets.map((preset) => {
                const active = activeTemplate === preset.value;
                return (
                  <button
                    key={preset.value}
                    type="button"
                    disabled={applying}
                    onClick={() => {
                      if (direction === 'tagsToFilename') {
                        setRenameTemplate(preset.value);
                      } else {
                        setParsePattern(preset.value);
                      }
                    }}
                    className={`px-2.5 py-1.5 rounded-lg border text-[12px] transition-colors disabled:opacity-50 ${
                      preset.mono ? 'font-mono' : 'font-medium'
                    } ${
                      active
                        ? 'bg-[#D4A853]/15 border-[#D4A853]/35 text-[#D4A853]'
                        : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.14]'
                    }`}
                  >
                    {preset.label}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Only-Fill-Empty Checkbox for Filename -> Tags */}
          {direction === 'filenameToTags' && (
            <label className="flex items-start gap-2.5 rounded-lg bg-[#161920] px-3.5 py-2.5 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={onlyFillEmpty}
                disabled={applying}
                onChange={(e) => setOnlyFillEmpty(e.target.checked)}
                className="mt-0.5 w-3.5 h-3.5 rounded accent-[#D4A853] cursor-pointer shrink-0"
              />
              <div className="min-w-0">
                <span className="block text-[13px] font-medium text-[#ECEEF2]">
                  仅补全空白字段
                </span>
                <span className="block text-[12px] text-[#9BA1AE] mt-0.5 leading-snug">
                  保留已有曲目标题、艺人及轨号标签，仅填充缺失字段
                </span>
              </div>
            </label>
          )}

          {/* Live Before -> After Diff Preview Table */}
          {previewLoading && !preview ? (
            <div className="py-12 px-4 flex flex-col items-center justify-center gap-3 text-center">
              <Loader2 className="w-6 h-6 animate-spin text-[#D4A853]" />
              <p className="text-[13px] text-[#9BA1AE]">正在生成变更预览...</p>
            </div>
          ) : previewError ? (
            <div className="rounded-lg bg-rose-500/10 border border-rose-500/30 px-4 py-3.5 flex items-start justify-between gap-3 text-rose-200">
              <div className="flex items-start gap-3 min-w-0">
                <AlertCircle className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                <div className="min-w-0">
                  <p className="text-[13px] font-medium text-rose-100">加载预览失败</p>
                  <p className="text-[12px] text-rose-200/90 mt-1 leading-relaxed break-words">
                    {previewError}
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setReloadTick((n) => n + 1)}
                className="px-2.5 py-1.5 rounded-lg bg-white/[0.07] hover:bg-white/[0.12] border border-white/[0.1] text-[12px] font-medium text-[#ECEEF2] inline-flex items-center gap-1.5 transition-colors shrink-0"
              >
                <RefreshCw className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>重试</span>
              </button>
            </div>
          ) : preview ? (
            <div className="rounded-lg bg-[#0C0D10] border border-white/[0.07] overflow-auto max-h-[42vh]">
              {preview.items.length === 0 ? (
                <div className="py-10 text-center text-[13px] text-[#636978]">
                  当前专辑暂无可整理的音轨
                </div>
              ) : (
                <table className="w-full border-collapse text-left table-fixed">
                  <thead className="sticky top-0 z-10 bg-[#161920] border-b border-white/[0.07]">
                    <tr className="text-[11px] font-medium text-[#9BA1AE]">
                      <th className="py-2 pl-3 pr-2 w-[60px] font-mono whitespace-nowrap">#</th>
                      <th className="py-2 px-2.5">变更前</th>
                      <th className="py-2 px-2.5">变更后</th>
                      <th className="py-2 pl-2 pr-3 w-[84px] text-right whitespace-nowrap">
                        状态
                      </th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-white/[0.05]">
                    {preview.items.map((item, idx) => {
                      const trackLabel = formatTrackPrefix(
                        item.oldDiscNo,
                        item.oldTrackNo || idx + 1,
                        hasMultiDisc,
                      );
                      return (
                        <tr
                          key={`${item.trackId}-${idx}`}
                          className={`transition-colors ${
                            item.conflictError
                              ? 'bg-rose-500/[0.06]'
                              : item.skipped
                                ? 'opacity-60'
                                : 'hover:bg-white/[0.025]'
                          }`}
                        >
                          <td className="py-2 pl-3 pr-2 font-mono text-[12px] tabular-nums text-[#636978] whitespace-nowrap align-top">
                            {trackLabel}
                          </td>
                          {renderDiffCells(item)}
                          <td className="py-2 pl-2 pr-3 text-right whitespace-nowrap align-top">
                            {item.conflictError ? (
                              <span
                                title={item.conflictError}
                                className="inline-flex items-center px-1.5 py-0.5 rounded bg-rose-500/12 border border-rose-500/30 text-[11px] font-medium text-rose-300"
                              >
                                冲突
                              </span>
                            ) : item.skipped ? (
                              <span
                                title={item.skipReason || '已跳过'}
                                className="text-[11px] text-[#636978]"
                              >
                                跳过
                              </span>
                            ) : item.changed ? (
                              <span className="inline-flex items-center px-1.5 py-0.5 rounded bg-emerald-500/12 border border-emerald-500/25 text-[11px] font-medium text-emerald-300">
                                将更新
                              </span>
                            ) : (
                              <span className="text-[11px] text-[#636978]">无变化</span>
                            )}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
            </div>
          ) : null}
        </div>

        {/* Footer */}
        <div className="px-5 py-3 bg-[#0C0D10]/70 border-t border-white/[0.07] flex flex-wrap items-center justify-between gap-3 shrink-0">
          <div className="min-w-0 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
            {preview ? (
              <>
                <span>
                  可更新{' '}
                  <strong className="text-[#ECEEF2]">{preview.changeableCount}</strong> 轨 ·
                  跳过 {preview.skippedCount} 轨
                </span>
                {preview.conflictCount > 0 && (
                  <span className="inline-flex items-center gap-1 text-rose-300 font-sans font-medium">
                    <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
                    <span>存在 {preview.conflictCount} 处文件名冲突</span>
                  </span>
                )}
              </>
            ) : (
              <span>等待预览结果</span>
            )}
          </div>

          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              disabled={applying}
              onClick={closeTagFilenameModal}
              className="px-3.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.07] text-[12px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors disabled:opacity-45"
            >
              取消
            </button>
            <button
              type="button"
              disabled={!canConfirm}
              onClick={() => void handleApply()}
              className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
            >
              {applying ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
              ) : (
                <Check className="w-3.5 h-3.5 shrink-0" />
              )}
              <span>{applying ? '正在执行...' : '确认执行'}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};

export const TagFilenameModal: React.FC = () => {
  const tagFilenameModalOpen = useAppStore((s) => s.tagFilenameModalOpen);
  if (!tagFilenameModalOpen) return null;
  return <TagFilenameModalContent />;
};
