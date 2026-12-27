import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  Check,
  Crosshair,
  Disc3,
  FileAudio,
  ImagePlus,
  Loader2,
  RefreshCw,
  Search,
  X,
} from 'lucide-react';
import type { DapAlbum, LocalAlbum, OnlineCoverCandidate } from '../types/ipc';
import { parseIpcError, pickImageFile, resolveCoverSrc, tauriApi } from '../api/tauri';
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

export type CoverManagerTarget =
  | { kind: 'local'; album: LocalAlbum }
  | { kind: 'dap'; deviceId: string; album: DapAlbum }
  | {
      kind: 'optical';
      discId: string;
      album: {
        id: string;
        title: string;
        artist: string;
        coverPath: string | null;
        coverUpdatedAt?: number;
      };
    };

export interface CoverManagerModalProps {
  target: CoverManagerTarget | null;
  onClose: () => void;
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

function formatCandidateConfidencePct(score: number): number {
  if (!Number.isFinite(score)) return 0;
  const raw = score <= 1.001 ? score * 100 : score;
  return Math.min(100, Math.max(0, Math.round(raw)));
}

export const CoverManagerModal: React.FC<CoverManagerModalProps> = ({ target, onClose }) => {
  const localAlbums = useAppStore((s) => s.localAlbums);
  const dapAlbums = useAppStore((s) => s.dapSnapshot.albums);
  const dapDeviceName = useAppStore((s) => s.dapSnapshot.device?.name ?? null);
  const setLocalAlbumCoverUrl = useAppStore((s) => s.setLocalAlbumCoverUrl);
  const setLocalAlbumCoverFile = useAppStore((s) => s.setLocalAlbumCoverFile);
  const extractLocalAlbumCover = useAppStore((s) => s.extractLocalAlbumCover);
  const handleLibraryCoverUpdated = useAppStore((s) => s.handleLibraryCoverUpdated);
  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const pushToast = useAppStore((s) => s.pushToast);
  const setDapAlbumCover = useAppStore((s) => s.setDapAlbumCover);
  const opticalSnapshot = useAppStore((s) => s.opticalSnapshot);
  const setOpticalDiscCoverUrl = useAppStore((s) => s.setOpticalDiscCoverUrl);
  const setOpticalDiscCoverFile = useAppStore((s) => s.setOpticalDiscCoverFile);

  const [embedToTracks, setEmbedToTracks] = useState(false);
  const [searchInput, setSearchInput] = useState('');
  const [candidates, setCandidates] = useState<OnlineCoverCandidate[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [applyingKey, setApplyingKey] = useState<string | null>(null);
  const [appliedCandidateId, setAppliedCandidateId] = useState<string | null>(null);

  const liveAlbum = useMemo(() => {
    if (!target) return null;
    if (target.kind === 'local') {
      return localAlbums.find((a) => a.id === target.album.id) ?? target.album;
    }
    if (target.kind === 'optical') {
      if (opticalSnapshot?.discId === target.discId) {
        return {
          ...target.album,
          title: opticalSnapshot.albumTitle || target.album.title,
          artist: opticalSnapshot.artist || target.album.artist,
          coverPath: opticalSnapshot.coverPath ?? target.album.coverPath,
          coverUpdatedAt: opticalSnapshot.coverUpdatedAt || target.album.coverUpdatedAt,
        };
      }
      return target.album;
    }
    return dapAlbums.find((a) => a.id === target.album.id) ?? target.album;
  }, [target, localAlbums, dapAlbums, opticalSnapshot]);

  const searchReqSeqRef = useRef(0);
  const modalRef = useRef<HTMLDivElement | null>(null);

  type PrecisionSearchContext =
    | { kind: 'local'; albumId: string }
    | { kind: 'dap'; deviceId: string; albumId: string }
    | null;

  const runSearch = useCallback(
    async (
      artist: string,
      albumTitle: string,
      customQuery?: string | null,
      precisionCtx?: PrecisionSearchContext,
    ) => {
      const reqSeq = ++searchReqSeqRef.current;
      setSearching(true);
      setSearchError(null);
      try {
        const normalizedQuery = customQuery && customQuery.trim() ? customQuery.trim() : null;
        const results =
          precisionCtx?.kind === 'local'
            ? await tauriApi.librarySearchPrecisionCovers(
                precisionCtx.albumId,
                artist,
                albumTitle,
                normalizedQuery,
              )
            : precisionCtx?.kind === 'dap'
              ? await tauriApi.dapSearchPrecisionCovers(
                  precisionCtx.deviceId,
                  precisionCtx.albumId,
                  artist,
                  albumTitle,
                  normalizedQuery,
                )
              : await tauriApi.librarySearchOnlineCovers(artist, albumTitle, normalizedQuery);
        if (reqSeq !== searchReqSeqRef.current) return;
        setCandidates(results);
      } catch (err) {
        if (reqSeq !== searchReqSeqRef.current) return;
        setCandidates([]);
        setSearchError(parseIpcError(err).message);
      } finally {
        if (reqSeq === searchReqSeqRef.current) {
          setSearching(false);
        }
      }
    },
    [],
  );

  const targetIdentity = !target
    ? ''
    : target.kind === 'optical'
      ? `optical:${target.discId}`
      : target.kind === 'dap'
        ? `dap:${target.deviceId}:${target.album.id}`
        : `local:${target.album.id}`;

  // Initialize state and auto-search whenever a new target album is opened
  useEffect(() => {
    if (!target) return;
    const artist =
      target.kind === 'optical' && opticalSnapshot?.discId === target.discId
        ? opticalSnapshot.artist || target.album.artist
        : target.album.artist;
    const title =
      target.kind === 'optical' && opticalSnapshot?.discId === target.discId
        ? opticalSnapshot.albumTitle || target.album.title
        : target.album.title;
    const initialQuery = [artist, title].filter((v) => v && v.trim()).join(' ').trim();
    const initialPrecisionCtx: PrecisionSearchContext =
      target.kind === 'local'
        ? { kind: 'local', albumId: target.album.id }
        : target.kind === 'dap'
          ? { kind: 'dap', deviceId: target.deviceId, albumId: target.album.id }
          : null;
    setSearchInput(initialQuery);
    setEmbedToTracks(false);
    setApplyingKey(null);
    setAppliedCandidateId(null);
    setCandidates([]);
    setSearchError(null);
    void runSearch(artist || '', title || '', null, initialPrecisionCtx);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [targetIdentity, runSearch]);

  // Close on Escape in capture phase without leaking to underlying modals or Level-2 views
  useEffect(() => {
    if (!target) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!applyingKey) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [target, applyingKey, onClose]);

  if (!target || !liveAlbum) return null;

  const isBusy = applyingKey !== null;
  const coverSrc = resolveCoverSrc(liveAlbum.coverPath, liveAlbum.coverUpdatedAt);

  const activePrecisionCtx: PrecisionSearchContext =
    target.kind === 'local'
      ? { kind: 'local', albumId: liveAlbum.id ?? target.album.id }
      : target.kind === 'dap'
        ? {
            kind: 'dap',
            deviceId: target.deviceId,
            albumId: liveAlbum.id ?? target.album.id,
          }
        : null;

  const handleManualSearch = (e: React.FormEvent) => {
    e.preventDefault();
    if (searching) return;
    void runSearch(
      liveAlbum.artist || '',
      liveAlbum.title || '',
      searchInput,
      activePrecisionCtx,
    );
  };

  const handleAutoPrecisionRematch = async () => {
    if (isBusy || (target.kind !== 'local' && target.kind !== 'dap')) return;
    setApplyingKey('precision-rematch');
    try {
      if (target.kind === 'local') {
        const res = await tauriApi.libraryRematchAlbumCover(liveAlbum.id, embedToTracks);
        handleLibraryCoverUpdated(res);
        void refreshLibrary();
        setAppliedCandidateId(null);
        if (res.coverPath || res.writtenToFolder) {
          pushToast({
            tone: 'success',
            title: '已更新专辑封面',
            description:
              res.embeddedTracksUpdated > 0
                ? `已更新专辑目录封面，并同步写入 ${res.embeddedTracksUpdated} 首音频文件内嵌封面`
                : '已匹配并更新本地专辑目录封面',
          });
        } else {
          pushToast({
            tone: 'info',
            title: '未找到更匹配的封面',
            description: '已保留原封面状态，可在右侧候选列表中手动选择应用',
          });
        }
      } else {
        const dapLabel = dapDeviceName || '播放器';
        const res = await tauriApi.dapRematchAlbumCover(
          target.deviceId,
          liveAlbum.id,
          true,
          embedToTracks,
        );
        handleLibraryCoverUpdated(res);
        setAppliedCandidateId(null);
        if (res.coverPath || res.writtenToFolder) {
          pushToast({
            tone: 'success',
            title: `已更新${dapLabel}专辑封面`,
            description:
              res.embeddedTracksUpdated > 0
                ? `已写入专辑目录封面，并同步写入 ${res.embeddedTracksUpdated} 首音频文件内嵌封面`
                : res.writtenToFolder
                  ? `已更新专辑封面并同步写入${dapLabel}目录`
                  : '已更新专辑封面',
          });
        } else {
          pushToast({
            tone: 'info',
            title: '未找到更匹配的封面',
            description: '已保留原封面状态，可在右侧候选列表中手动选择应用',
          });
        }
      }
    } catch (err) {
      const parsed = parseIpcError(err);
      pushToast({
        tone: parsed.code === 'NotFound' ? 'info' : 'error',
        title:
          parsed.code === 'NotFound'
            ? '未找到更匹配的封面'
            : '重新匹配封面失败',
        description: parsed.message,
      });
    } finally {
      setApplyingKey(null);
    }
  };

  const handlePickLocalImage = async () => {
    if (isBusy) return;
    const picked = await pickImageFile('选择专辑封面图片');
    if (!picked) return;
    setApplyingKey('local-file');
    try {
      if (target.kind === 'local') {
        await setLocalAlbumCoverFile(liveAlbum.id, picked, embedToTracks);
      } else if (target.kind === 'optical') {
        await setOpticalDiscCoverFile(target.discId, picked);
      } else {
        await setDapAlbumCover(target.deviceId, liveAlbum.id, {
          sourceFilePath: picked,
          embedToTracks,
        });
      }
      setAppliedCandidateId(null);
    } finally {
      setApplyingKey(null);
    }
  };

  const handleExtractEmbedded = async () => {
    if (isBusy || target.kind !== 'local') return;
    setApplyingKey('extract');
    try {
      await extractLocalAlbumCover(liveAlbum.id);
      setAppliedCandidateId(null);
    } finally {
      setApplyingKey(null);
    }
  };

  const handleApplyCandidate = async (candidate: OnlineCoverCandidate) => {
    if (isBusy) return;
    setApplyingKey(candidate.id);
    try {
      if (target.kind === 'optical') {
        const res: unknown = await setOpticalDiscCoverUrl(target.discId, candidate.imageUrl);
        if (res !== null && res !== false) {
          setAppliedCandidateId(candidate.id);
        }
      } else {
        const res =
          target.kind === 'local'
            ? await setLocalAlbumCoverUrl(liveAlbum.id, candidate.imageUrl, embedToTracks)
            : await setDapAlbumCover(target.deviceId, liveAlbum.id, {
                imageUrl: candidate.imageUrl,
                embedToTracks,
              });
        if (res) {
          setAppliedCandidateId(candidate.id);
        }
      }
    } finally {
      setApplyingKey(null);
    }
  };

  const sourceBadgeLabel =
    target.kind === 'local'
      ? '本地曲库'
      : target.kind === 'optical'
        ? opticalSnapshot?.activeDrive
          ? `光驱转盘 · ${opticalSnapshot.activeDrive}`
          : '光驱转盘'
        : dapDeviceName || '播放器';

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-labelledby="cover-manager-modal-title"
      className="fixed inset-0 z-[60] flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !isBusy) {
          onClose();
        }
      }}
    >
      <div className="w-full max-w-[900px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.08] shadow-2xl overflow-hidden">
        {/* Header */}
        <div className="px-5 py-3.5 border-b border-white/[0.08] bg-[#0C0D10] flex items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <h3
              id="cover-manager-modal-title"
              className="text-[15px] font-semibold text-[#ECEEF2] truncate shrink-0"
            >
              更换专辑封面
            </h3>
            <span
              title={sourceBadgeLabel}
              className="text-[12px] font-mono tabular-nums text-[#9BA1AE] max-w-[240px] truncate"
            >
              {sourceBadgeLabel}
            </span>
          </div>
          <button
            type="button"
            disabled={isBusy}
            onClick={onClose}
            aria-label="关闭封面管理"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Two-Column Body */}
        <div className="flex-1 min-h-0 grid grid-cols-1 md:grid-cols-[264px_1fr] overflow-hidden">
          {/* Left Panel: Current Cover & Local Actions */}
          <div className="p-5 border-b md:border-b-0 md:border-r border-white/[0.08] bg-[#0C0D10] flex flex-col gap-4 overflow-y-auto">
            <div className="aspect-square w-full rounded-lg bg-[#161920] border border-white/[0.08] overflow-hidden flex items-center justify-center shrink-0">
              {coverSrc ? (
                <img
                  src={coverSrc}
                  alt={liveAlbum.title}
                  className="w-full h-full object-cover"
                />
              ) : (
                <div className="flex flex-col items-center gap-2 text-[#636978]">
                  <Disc3 className="w-12 h-12 opacity-45" />
                  <span className="text-[12px]">暂无封面</span>
                </div>
              )}
            </div>

            <div className="space-y-1 min-w-0">
              <p
                title={liveAlbum.title}
                className="text-[15px] font-semibold text-[#ECEEF2] leading-snug line-clamp-2 break-words"
              >
                {liveAlbum.title}
              </p>
              <p
                title={liveAlbum.artist || '未知艺人'}
                className="text-[12px] text-[#9BA1AE] truncate"
              >
                {liveAlbum.artist || '未知艺人'}
              </p>
            </div>

            <div className="space-y-2">
              {(target.kind === 'local' || target.kind === 'dap') && (
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={() => void handleAutoPrecisionRematch()}
                  className="w-full px-3 py-2 rounded-lg bg-[#D4A853]/14 hover:bg-[#D4A853]/22 text-[#D4A853] border border-[#D4A853]/35 text-[13px] font-medium inline-flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
                >
                  {applyingKey === 'precision-rematch' ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <Crosshair className="w-3.5 h-3.5 text-[#D4A853]" />
                  )}
                  <span>重新匹配封面</span>
                </button>
              )}

              <button
                type="button"
                disabled={isBusy}
                onClick={() => void handlePickLocalImage()}
                className="w-full px-3 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
              >
                {applyingKey === 'local-file' ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                ) : (
                  <ImagePlus className="w-3.5 h-3.5 text-[#D4A853]" />
                )}
                <span>选择本地图片...</span>
              </button>

              {target.kind === 'local' && (
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={() => void handleExtractEmbedded()}
                  className="w-full px-3 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center justify-center gap-2 transition-colors disabled:opacity-50"
                >
                  {applyingKey === 'extract' ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <FileAudio className="w-3.5 h-3.5 text-[#9BA1AE]" />
                  )}
                  <span>从音频内嵌提取</span>
                </button>
              )}
            </div>

            {target.kind === 'optical' ? (
              <div className="mt-auto flex items-start gap-2.5 p-3 rounded-lg bg-[#161920] border border-white/[0.07]">
                <Disc3 className="mt-0.5 w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                <span className="block text-[12px] text-[#9BA1AE] leading-relaxed">
                  封面将保存在本地，下次放入该光盘时自动加载
                </span>
              </div>
            ) : (
              <label className="mt-auto flex items-start gap-2.5 p-3 rounded-lg bg-[#161920] border border-white/[0.07] cursor-pointer select-none">
                <input
                  type="checkbox"
                  checked={embedToTracks}
                  disabled={isBusy}
                  onChange={(e) => setEmbedToTracks(e.target.checked)}
                  className="mt-0.5 w-3.5 h-3.5 accent-[#D4A853] shrink-0"
                />
                <div className="space-y-0.5 min-w-0">
                  <span className="block text-[12px] font-medium text-[#ECEEF2] leading-snug">
                    同时写入音频文件内嵌封面
                  </span>
                  <span className="block text-[11px] text-[#636978] leading-relaxed">
                    {target.kind === 'dap'
                      ? '默认仅保存文件夹封面；勾选后需重传音频文件，耗时较长'
                      : '默认仅写入专辑目录 cover 图片，应用更快'}
                  </span>
                </div>
              </label>
            )}
          </div>

          {/* Right Panel: Online Cover Search */}
          <div className="p-5 flex flex-col min-h-0 overflow-hidden gap-4">
            <form onSubmit={handleManualSearch} className="flex items-center gap-2 shrink-0">
              <div className="relative flex-1 min-w-0">
                <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2" />
                <input
                  type="text"
                  value={searchInput}
                  onChange={(e) => setSearchInput(e.target.value)}
                  placeholder="输入艺人或专辑关键词重新搜索..."
                  className="w-full pl-8 pr-8 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
                />
                {searchInput && (
                  <button
                    type="button"
                    onClick={() => setSearchInput('')}
                    aria-label="清空关键词"
                    className="absolute right-2.5 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                  >
                    <X className="w-3.5 h-3.5" />
                  </button>
                )}
              </div>
              <button
                type="submit"
                disabled={searching}
                className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 shrink-0"
              >
                {searching ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Search className="w-3.5 h-3.5" />
                )}
                <span>搜索</span>
              </button>
            </form>

            <div className="flex-1 min-h-0 overflow-y-auto pr-1">
              {searching ? (
                <div className="h-full min-h-[260px] flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
                  <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
                  <p className="text-[13px]">正在搜索专辑封面...</p>
                </div>
              ) : searchError ? (
                <div className="h-full min-h-[260px] flex flex-col items-center justify-center gap-3 text-center px-6">
                  <AlertCircle className="w-7 h-7 text-rose-400 opacity-80" />
                  <div className="space-y-1">
                    <p className="text-[13px] font-medium text-[#ECEEF2]">在线搜索失败</p>
                    <p className="text-[12px] text-[#9BA1AE] max-w-[380px] break-words">
                      {searchError}
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={() =>
                      void runSearch(
                        liveAlbum.artist || '',
                        liveAlbum.title || '',
                        searchInput,
                        activePrecisionCtx,
                      )
                    }
                    className="px-3.5 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5"
                  >
                    <RefreshCw className="w-3.5 h-3.5" />
                    <span>重试</span>
                  </button>
                </div>
              ) : candidates.length === 0 ? (
                <div className="h-full min-h-[260px] flex flex-col items-center justify-center gap-2 text-center px-6 text-[#9BA1AE]">
                  <Disc3 className="w-9 h-9 text-[#636978] opacity-50" />
                  <p className="text-[13px] font-medium text-[#ECEEF2]">未找到匹配的在线封面</p>
                  <p className="text-[12px] text-[#636978] max-w-[360px]">
                    可精简关键词（仅保留艺人名与专辑名）后重试，或点击左侧「选择本地图片」
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-2 sm:grid-cols-3 gap-3 pb-1">
                  {candidates.map((item) => {
                    const isApplyingThis = applyingKey === item.id;
                    const isApplied = appliedCandidateId === item.id;
                    const hasDims = item.width > 0 && item.height > 0;
                    const hasScore =
                      typeof item.score === 'number' && Number.isFinite(item.score);
                    const scorePct = hasScore ? formatCandidateConfidencePct(item.score) : 0;
                    const scoreBadgeClass =
                      scorePct >= 76
                        ? 'bg-[#D4A853]/14 text-[#D4A853] border-[#D4A853]/35'
                        : scorePct >= 64
                          ? 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25'
                          : 'bg-white/[0.05] text-[#9BA1AE] border-white/[0.08]';

                    return (
                      <div
                        key={item.id}
                        className={`rounded-lg bg-[#161920] border overflow-hidden flex flex-col transition-colors ${
                          isApplied
                            ? 'border-[#D4A853]/60'
                            : 'border-white/[0.08] hover:border-white/[0.16]'
                        }`}
                      >
                        <div className="aspect-square w-full bg-[#0C0D10] overflow-hidden">
                          <img
                            src={item.previewUrl || item.imageUrl}
                            alt={item.title}
                            loading="lazy"
                            referrerPolicy="no-referrer"
                            className="w-full h-full object-cover"
                          />
                        </div>

                        <div className="p-2.5 flex flex-col gap-2 flex-1">
                          <div className="min-w-0 space-y-0.5">
                            <p
                              title={item.title}
                              className="text-[12px] font-medium text-[#ECEEF2] truncate"
                            >
                              {item.title || liveAlbum.title}
                            </p>
                            <p
                              title={item.artist}
                              className="text-[11px] text-[#9BA1AE] truncate"
                            >
                              {item.artist || liveAlbum.artist || '未知艺人'}
                            </p>
                          </div>

                          <div className="flex flex-wrap items-center justify-between gap-1 text-[11px]">
                            <div className="flex flex-wrap items-center gap-1.5 min-w-0">
                              <span
                                title={formatSourceTag(item.source)}
                                className="text-[#9BA1AE] truncate"
                              >
                                {formatSourceTag(item.source)}
                              </span>
                              {hasScore && (
                                <span
                                  className={`px-1.5 py-0.5 rounded border font-mono tabular-nums font-medium shrink-0 ${scoreBadgeClass}`}
                                >
                                  {scorePct}%
                                </span>
                              )}
                            </div>
                            {hasDims && (
                              <span className="font-mono tabular-nums text-[#636978] shrink-0">
                                {item.width}×{item.height}
                              </span>
                            )}
                          </div>

                          <button
                            type="button"
                            disabled={isBusy}
                            onClick={() => void handleApplyCandidate(item)}
                            className={`mt-auto w-full py-1.5 rounded-md text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-50 ${
                              isApplied
                                ? 'bg-emerald-500/15 text-emerald-300 border border-emerald-500/30'
                                : 'bg-[#D4A853] hover:bg-[#DFB968] text-[#111215]'
                            }`}
                          >
                            {isApplyingThis ? (
                              <>
                                <Loader2 className="w-3 h-3 animate-spin" />
                                <span>应用中...</span>
                              </>
                            ) : isApplied ? (
                              <>
                                <Check className="w-3 h-3" />
                                <span>已应用</span>
                              </>
                            ) : (
                              <span>应用封面</span>
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
