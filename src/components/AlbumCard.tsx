import React, { useMemo, useState } from 'react';
import { ArrowUp, Check, Download, ListChecks, Loader2, Play } from 'lucide-react';
import type {
  AlbumCard as AlbumCardDto,
  DownloadTask,
  LocalAlbum,
  TaskStage,
} from '../types/ipc';
import { normalizeCardFormatSpec, resolveCoverSrc } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import { extractAlbumEditionTag } from '../utils/audioFormat';

export interface VinylCoverPlaceholderProps {
  className?: string;
  iconSize?: 'sm' | 'md' | 'lg';
  spinning?: boolean;
}

export const VinylCoverPlaceholder: React.FC<VinylCoverPlaceholderProps> = ({
  className = '',
  iconSize = 'md',
  spinning = false,
}) => {
  const sizing =
    iconSize === 'sm'
      ? { disc: 'w-[76%] h-[76%]', core: 'w-3.5 h-3.5', spindle: 'w-1 h-1' }
      : iconSize === 'lg'
        ? { disc: 'w-[76%] h-[76%]', core: 'w-14 h-14', spindle: 'w-3 h-3' }
        : { disc: 'w-[76%] h-[76%]', core: 'w-8 h-8', spindle: 'w-2 h-2' };

  return (
    <div
      aria-hidden="true"
      className={`relative w-full h-full flex items-center justify-center bg-[#111318] overflow-hidden select-none ${className}`}
    >
      <div
        className={`relative w-full h-full flex items-center justify-center ${
          spinning ? 'animate-spin [animation-duration:16s]' : ''
        }`}
      >
        <div
          className={`relative ${sizing.disc} rounded-full bg-[#151820] border border-white/[0.06] flex items-center justify-center`}
        >
          <div className="absolute inset-[10%] rounded-full border border-white/[0.05]" />
          <div className="absolute inset-[21%] rounded-full border border-white/[0.05]" />
          <div className="absolute inset-[32%] rounded-full border border-white/[0.05]" />
          <span className="absolute top-[7%] left-1/2 -translate-x-1/2 w-[16%] h-[1px] rounded-full bg-white/[0.08]" />
          <div
            className={`relative ${sizing.core} rounded-full bg-[#D4A853]/[0.14] border border-[#D4A853]/25 flex items-center justify-center`}
          >
            <span
              className={`${sizing.spindle} rounded-full bg-[#111318] border border-[#D4A853]/35`}
            />
          </div>
        </div>
      </div>
    </div>
  );
};

export interface AlbumCardProps {
  album: AlbumCardDto;
  onSelect: (album: AlbumCardDto) => void;
  onArtistClick?: (artist: string) => void;
  compact?: boolean;
  activeTask?: DownloadTask | null;
  matchedLocalAlbum?: LocalAlbum | null;
  localSpecBadge?: string | null;
  ownershipStatus?: 'owned' | 'upgradeable' | null;
}

const IN_PROGRESS_STAGES = new Set<TaskStage>([
  'Queued',
  'Parsing',
  'Transferring',
  'FetchingLink',
  'Downloading',
  'Verifying',
  'Extracting',
  'Importing',
  'Cleaning',
]);

function shortStageText(stage: TaskStage, progress: number, isPartial = false): string {
  const pct = Math.min(99, Math.max(0, Math.round(progress)));
  const prefix = isPartial ? '分曲' : '';
  switch (stage) {
    case 'Queued':
      return isPartial ? '分曲排队' : '排队中';
    case 'Parsing':
    case 'Transferring':
    case 'FetchingLink':
      return isPartial ? '分曲转存中' : '转存中';
    case 'Downloading':
      return `${prefix}下载中 ${pct}%`;
    case 'Verifying':
    case 'Extracting':
    case 'Importing':
    case 'Cleaning':
      return isPartial ? '分曲解压中' : '解压入库中';
    default:
      return `${prefix}${pct}%`;
  }
}

const AlbumCardInner: React.FC<AlbumCardProps> = ({
  album,
  onSelect,
  onArtistClick,
  compact = false,
  activeTask,
  matchedLocalAlbum = null,
  localSpecBadge = null,
  ownershipStatus,
}) => {
  const [failedCoverSrc, setFailedCoverSrc] = useState<string | null>(null);
  const coverSrc = resolveCoverSrc(album.coverUrl);
  const imgFailed = Boolean(coverSrc && failedCoverSrc === coverSrc);

  const isQuickFetching = useAppStore((s) => Boolean(s.quickDownloadingIds[album.id]));
  const quickDownloadAlbum = useAppStore((s) => s.quickDownloadAlbum);
  const playAlbum = useAppStore((s) => s.playAlbum);
  const setWorkspace = useAppStore((s) => s.setWorkspace);

  const matchedTask = activeTask ?? null;
  const effectiveOwnership: 'owned' | 'upgradeable' | null =
    ownershipStatus ??
    (matchedLocalAlbum || matchedTask?.stage === 'Completed' ? 'owned' : null);

  const partialTrackCount =
    matchedTask?.selectedFsIds?.length || matchedTask?.selectedTrackNames?.length || 0;
  const isPartialTask = partialTrackCount > 0;
  const isDownloading =
    isQuickFetching || Boolean(matchedTask && IN_PROGRESS_STAGES.has(matchedTask.stage));

  const normalizedFormatBadge = useMemo(
    () => normalizeCardFormatSpec(album.formatBadge),
    [album.formatBadge],
  );

  const resolvedLocalSpecBadge = useMemo(() => {
    const raw = localSpecBadge?.trim() || matchedLocalAlbum?.formatBadge?.trim() || '';
    return raw ? normalizeCardFormatSpec(raw) : null;
  }, [localSpecBadge, matchedLocalAlbum?.formatBadge]);

  const editionTag = useMemo(() => {
    const combinedBadge = [
      normalizedFormatBadge,
      album.formatBadge,
      resolvedLocalSpecBadge,
      matchedLocalAlbum?.formatBadge,
    ]
      .filter(Boolean)
      .join(' ');
    const tag = extractAlbumEditionTag(
      album.title,
      matchedLocalAlbum?.folderPath ?? null,
      combinedBadge || null,
    );
    if (!tag) return null;
    const badgeUpper = combinedBadge.toUpperCase();
    if (tag === '24-192' && badgeUpper.includes('24') && badgeUpper.includes('192')) return null;
    if (tag === '24-96' && badgeUpper.includes('24') && badgeUpper.includes('96')) return null;
    return tag;
  }, [
    album.title,
    album.formatBadge,
    normalizedFormatBadge,
    resolvedLocalSpecBadge,
    matchedLocalAlbum?.folderPath,
    matchedLocalAlbum?.formatBadge,
  ]);

  const upgradePillTitle = resolvedLocalSpecBadge
    ? `本地已有 ${resolvedLocalSpecBadge} · 在线版本为 ${normalizedFormatBadge || '更高规格'}`
    : `本地已有旧版 · 在线版本为 ${normalizedFormatBadge || '更高规格'}`;

  const ownedPillTitle = resolvedLocalSpecBadge
    ? `本地曲库已收录 · ${resolvedLocalSpecBadge}`
    : '本地曲库已收录';

  const canPlayOwnedDirectly = Boolean(
    matchedLocalAlbum && effectiveOwnership !== 'upgradeable',
  );
  const isUpgradeable = effectiveOwnership === 'upgradeable';

  const primaryActionTooltip = canPlayOwnedDirectly
    ? resolvedLocalSpecBadge
      ? `已在本地曲库 · ${resolvedLocalSpecBadge} · 点击播放`
      : '已在本地曲库 · 点击播放'
    : isUpgradeable
      ? `本地已有 ${resolvedLocalSpecBadge || '旧版'} · 下载高规格版本`
      : '下载专辑';

  const handleViewDownloads = (e: React.MouseEvent) => {
    e.stopPropagation();
    setWorkspace('downloads');
  };

  const handlePlayLocal = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!matchedLocalAlbum) return;
    void playAlbum(matchedLocalAlbum.id);
  };

  const handlePrimaryAction = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (canPlayOwnedDirectly && matchedLocalAlbum) {
      void playAlbum(matchedLocalAlbum.id);
      return;
    }
    if (isDownloading) {
      setWorkspace('downloads');
      return;
    }
    void quickDownloadAlbum(album);
  };

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={() => onSelect(album)}
      onKeyDown={(e) => {
        if (e.target !== e.currentTarget) return;
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          onSelect(album);
        }
      }}
      className="group relative flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] hover:border-white/[0.14] hover:bg-[#161920] transition-colors duration-150 overflow-hidden cursor-pointer focus:outline-none focus-visible:ring-1 focus-visible:ring-[#D4A853]/70"
    >
      {/* Pure Square Cover Art (zero decorative stamps) */}
      <div className="relative aspect-square w-full bg-[#0C0D10] overflow-hidden">
        {coverSrc && !imgFailed ? (
          <img
            src={coverSrc}
            alt={album.title}
            loading="lazy"
            decoding="async"
            onError={() => setFailedCoverSrc(coverSrc)}
            className="w-full h-full object-cover transition-transform duration-300 ease-out group-hover:scale-[1.03]"
          />
        ) : (
          <VinylCoverPlaceholder iconSize={compact ? 'sm' : 'md'} />
        )}

        {/* Single Top-Left Operational Status Pill (Downloading / Upgradeable / In Library) */}
        {(isDownloading || effectiveOwnership !== null) && (
          <div className="absolute top-2 left-2 flex items-center gap-1">
            {isDownloading ? (
              <span
                title={
                  isPartialTask
                    ? `分曲下载进行中（已选 ${partialTrackCount} 首）`
                    : '专辑下载进行中'
                }
                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] font-medium bg-[#121419]/90 backdrop-blur-md text-[#D4A853] border border-[#D4A853]/35"
              >
                {isPartialTask ? (
                  <ListChecks className="w-2.5 h-2.5 shrink-0" />
                ) : (
                  <Loader2 className="w-2.5 h-2.5 animate-spin shrink-0" />
                )}
                <span className="tabular-nums">
                  {isPartialTask ? `分曲 (${partialTrackCount}首)` : '下载中'}
                </span>
              </span>
            ) : effectiveOwnership === 'upgradeable' ? (
              <span
                title={upgradePillTitle}
                className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded text-[11px] font-medium bg-[#121419]/90 backdrop-blur-md text-[#D4A853] border border-[#D4A853]/40"
              >
                <ArrowUp className="w-2.5 h-2.5 stroke-[2.5] shrink-0" />
                <span>可升级</span>
              </span>
            ) : effectiveOwnership === 'owned' ? (
              <span
                title={ownedPillTitle}
                className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded text-[11px] font-medium bg-[#121419]/88 backdrop-blur-md text-emerald-300 border border-emerald-500/30"
              >
                <Check className="w-2.5 h-2.5 stroke-[2.5] shrink-0" />
                <span>已入库</span>
              </span>
            ) : null}
          </div>
        )}

        {/* Bottom Interactive Action / Live Progress */}
        {isDownloading ? (
          <div className="absolute bottom-2 inset-x-2">
            <button
              type="button"
              onClick={handleViewDownloads}
              title="查看下载进度"
              className="w-full px-2.5 py-1 rounded-lg bg-[#0C0D10]/90 backdrop-blur-md border border-[#D4A853]/35 text-[#D4A853] text-[11px] font-mono font-medium flex items-center justify-between gap-1.5"
            >
              <span className="inline-flex items-center gap-1.5 truncate">
                <Loader2 className="w-3 h-3 animate-spin shrink-0" />
                <span className="truncate">
                  {isQuickFetching
                    ? '解析链接...'
                    : matchedTask
                      ? shortStageText(matchedTask.stage, matchedTask.progress, isPartialTask)
                      : '准备中...'}
                </span>
              </span>
              {matchedTask && matchedTask.progress > 0 && (
                <span className="tabular-nums shrink-0">
                  {Math.round(matchedTask.progress)}%
                </span>
              )}
            </button>
          </div>
        ) : (
          <div className="absolute bottom-2.5 right-2.5 flex items-center gap-1.5 opacity-0 translate-y-1 group-hover:opacity-100 group-hover:translate-y-0 focus-within:opacity-100 focus-within:translate-y-0 transition-all duration-150">
            {isUpgradeable && matchedLocalAlbum && (
              <button
                type="button"
                onClick={handlePlayLocal}
                title={
                  resolvedLocalSpecBadge
                    ? `播放本地现有版本 · ${resolvedLocalSpecBadge}`
                    : '播放本地现有版本'
                }
                aria-label="播放本地现有版本"
                className="w-7 h-7 rounded-full flex items-center justify-center bg-[#121419]/92 hover:bg-[#161920] text-emerald-300 border border-emerald-500/35 shadow-panel backdrop-blur-md transition-all duration-150 active:scale-95"
              >
                <Play className="w-3 h-3 fill-current ml-0.5" />
              </button>
            )}
            <button
              type="button"
              onClick={handlePrimaryAction}
              title={primaryActionTooltip}
              aria-label={
                canPlayOwnedDirectly
                  ? '立即播放'
                  : isUpgradeable
                    ? '下载高规格版本'
                    : '下载专辑'
              }
              className={`w-8 h-8 rounded-full flex items-center justify-center shadow-panel transition-all duration-150 active:scale-95 ${
                canPlayOwnedDirectly
                  ? 'bg-emerald-500 hover:bg-emerald-400 text-[#0B120E]'
                  : 'bg-[#D4A853] hover:bg-[#DFB968] text-[#111215]'
              }`}
            >
              {canPlayOwnedDirectly ? (
                <Play className="w-3.5 h-3.5 fill-current ml-0.5" />
              ) : (
                <Download className="w-3.5 h-3.5 stroke-[2.2]" />
              )}
            </button>
          </div>
        )}
      </div>

      {/* Clean Metadata Footer (Format & Tier Tags Live Here, Never Over Cover Art) */}
      <div className={compact ? 'p-2.5 space-y-1' : 'p-3 space-y-1.5'}>
        <h3
          title={album.title}
          className="text-[13px] font-medium text-[#ECEEF2] group-hover:text-[#D4A853] transition-colors line-clamp-2 leading-snug min-h-[34px]"
        >
          {album.title}
        </h3>

        <div className="flex items-center justify-between gap-2 text-[11px] text-[#9BA1AE]">
          {onArtistClick && album.artist ? (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onArtistClick(album.artist);
              }}
              className="truncate hover:text-[#ECEEF2] hover:underline text-left transition-colors"
              title={`搜索艺人：${album.artist}`}
            >
              {album.artist}
            </button>
          ) : (
            <span className="truncate">{album.artist || '未知艺人'}</span>
          )}
          {album.updateDate && (
            <span className="shrink-0 font-mono text-[11px] tabular-nums text-[#636978]">
              {album.updateDate}
            </span>
          )}
        </div>

        {(normalizedFormatBadge || editionTag || album.isHires || album.isVipExclusive || album.isFree) && (
          <div className="flex items-center justify-between gap-1.5 pt-0.5 min-w-0">
            <div className="flex items-center gap-1.5 min-w-0 font-mono text-[11px] tabular-nums text-[#9BA1AE]">
              {normalizedFormatBadge ? (
                <span title={normalizedFormatBadge} className="truncate">
                  {normalizedFormatBadge}
                </span>
              ) : album.isHires ? (
                <span className="text-[#D4A853] shrink-0">Hi-Res</span>
              ) : null}
              {(normalizedFormatBadge || album.isHires) && editionTag && (
                <span className="text-[#636978] shrink-0">·</span>
              )}
              {editionTag && (
                <span title={`版本标识：${editionTag}`} className="text-[#9BA1AE] shrink-0">
                  {editionTag}
                </span>
              )}
            </div>
            {album.isVipExclusive ? (
              <span className="text-[11px] font-medium text-[#D4A853] bg-[#D4A853]/12 rounded px-1.5 py-[1px] shrink-0">
                专享
              </span>
            ) : album.isFree ? (
              <span className="text-[11px] font-medium text-emerald-300 bg-emerald-500/12 rounded px-1.5 py-[1px] shrink-0">
                免费
              </span>
            ) : null}
          </div>
        )}
      </div>
    </div>
  );
};

export const AlbumCard = React.memo(AlbumCardInner);
AlbumCard.displayName = 'AlbumCard';

export const AlbumCardSkeleton: React.FC = () => (
  <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden animate-pulse">
    <div className="aspect-square w-full bg-white/[0.04]" />
    <div className="p-3 space-y-2">
      <div className="h-3.5 w-4/5 rounded bg-white/[0.07]" />
      <div className="h-3 w-3/5 rounded bg-white/[0.05]" />
      <div className="h-2.5 w-2/5 rounded bg-white/[0.04]" />
    </div>
  </div>
);
