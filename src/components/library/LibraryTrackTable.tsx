import React, { useCallback, useMemo, useRef } from 'react';
import {
  ArrowDown,
  ArrowUp,
  ArrowUpToLine,
  Check,
  Heart,
  ListEnd,
  ListStart,
  Loader2,
  Minus,
  Music2,
  Play,
  Smartphone,
  Trash2,
  Volume2,
} from 'lucide-react';
import type { LocalTrack } from '../../types/ipc';
import { formatAudioSpec, formatDuration } from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';
import { VirtualTable } from '../VirtualList';

export interface LibraryTrackTableProps {
  tracks: readonly LocalTrack[];
  loading?: boolean;
  currentPlayingTrackId: string | null;
  isAudioPlaying: boolean;
  dapSyncingKeys: Record<string, boolean>;
  dapLabel: string;
  albumTitleById?: ReadonlyMap<string, string>;
  albumDetailMode?: boolean;
  groupByDisc?: boolean;
  albumArtist?: string;
  favoriteOverrides?: Readonly<Record<string, boolean>>;
  resetScrollKey?: string | number;
  scrollPositionRef?: React.MutableRefObject<number>;
  restoreScrollToken?: number;
  rowHeight?: number;
  className?: string;
  emptyMessage?: string;
  emptyHint?: string;
  selectable?: boolean;
  selectedTrackIds?: ReadonlySet<string>;
  allSelected?: boolean;
  someSelected?: boolean;
  onToggleSelectTrack?: (track: LocalTrack, index: number, shiftKey: boolean) => void;
  onToggleSelectAll?: () => void;
  reorderable?: boolean;
  onMoveTrackOrder?: (index: number, direction: 'up' | 'down' | 'top') => void;
  onPlayTrack: (track: LocalTrack, index: number) => void;
  onPlayNext?: (track: LocalTrack) => void;
  onAppendQueue?: (track: LocalTrack) => void;
  onSyncTrackToDap: (track: LocalTrack) => void;
  onToggleFavorite: (track: LocalTrack) => void;
  onDeleteTrack: (track: LocalTrack) => void;
  onContextMenu?: (e: React.MouseEvent, track: LocalTrack, index: number) => void;
}

function resolveLocalTrackDiscNo(track: LocalTrack): number {
  if (track.discNo && track.discNo > 1) return track.discNo;
  const match = (track.filePath || '').match(/(?:^|[\\/])(?:disc|cd)[\s._-]*0*(\d+)[\\/]/i);
  if (match) {
    const parsed = Number.parseInt(match[1], 10);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return track.discNo && track.discNo > 0 ? track.discNo : 1;
}

type VirtualTrackTableRow =
  | { kind: 'disc'; discNo: number; trackCount: number; key: string }
  | { kind: 'track'; track: LocalTrack; trackIndex: number };

interface LibraryTrackRowProps {
  track: LocalTrack;
  index: number;
  rowHeight: number;
  isCurrent: boolean;
  isAudioPlaying: boolean;
  isSyncing: boolean;
  isFavorite: boolean;
  selectable: boolean;
  isSelected: boolean;
  canReorder: boolean;
  isFirst: boolean;
  isLast: boolean;
  albumTitle?: string;
  albumDetailMode: boolean;
  showArtistCol: boolean;
  dapLabel: string;
  onToggleSelectTrack?: (track: LocalTrack, index: number, shiftKey: boolean) => void;
  onMoveTrackOrder?: (index: number, direction: 'up' | 'down' | 'top') => void;
  onPlayTrack: (track: LocalTrack, index: number) => void;
  onPlayNext?: (track: LocalTrack) => void;
  onAppendQueue?: (track: LocalTrack) => void;
  onSyncTrackToDap: (track: LocalTrack) => void;
  onToggleFavorite: (track: LocalTrack) => void;
  onDeleteTrack: (track: LocalTrack) => void;
  onContextMenu?: (e: React.MouseEvent, track: LocalTrack, index: number) => void;
}

const LibraryTrackRow = React.memo<LibraryTrackRowProps>(
  ({
    track,
    index,
    rowHeight,
    isCurrent,
    isAudioPlaying,
    isSyncing,
    isFavorite,
    selectable,
    isSelected,
    canReorder,
    isFirst,
    isLast,
    albumTitle,
    albumDetailMode,
    showArtistCol,
    dapLabel,
    onToggleSelectTrack,
    onMoveTrackOrder,
    onPlayTrack,
    onPlayNext,
    onAppendQueue,
    onSyncTrackToDap,
    onToggleFavorite,
    onDeleteTrack,
    onContextMenu,
  }) => {
    const discPrefix = track.discNo > 1 ? `D${track.discNo}·` : '';
    const trackNoText =
      track.trackNo > 0 ? String(track.trackNo).padStart(2, '0') : '--';
    const specText = formatAudioSpec(
      track.sampleRate,
      track.bitDepth,
      track.format,
      track.bitrateKbps,
    );
    const isSacdIso = Boolean(track.cuePath?.startsWith('sacd-iso://'));

    const rowBgClass =
      isCurrent && isSelected
        ? 'bg-[#D4A853]/[0.14]'
        : isCurrent
          ? 'bg-[#D4A853]/10'
          : isSelected
            ? 'bg-[#D4A853]/[0.08] hover:bg-[#D4A853]/[0.11]'
            : 'hover:bg-white/[0.03]';

    return (
      <tr
        style={{ height: rowHeight }}
        aria-selected={selectable ? isSelected : undefined}
        onMouseDown={(e) => {
          if (selectable && e.shiftKey) {
            e.preventDefault();
          }
        }}
        onClick={(e) => {
          if (selectable && (e.ctrlKey || e.metaKey || e.shiftKey)) {
            e.preventDefault();
            onToggleSelectTrack?.(track, index, e.shiftKey);
          }
        }}
        onDoubleClick={() => onPlayTrack(track, index)}
        onContextMenu={(e) => onContextMenu?.(e, track, index)}
        className={`group border-b border-white/[0.05] transition-colors cursor-pointer ${rowBgClass}`}
      >
        {selectable && (
          <td
            className="py-1.5 pl-3.5 pr-1 w-9 align-middle"
            onClick={(e) => {
              e.stopPropagation();
              onToggleSelectTrack?.(track, index, e.shiftKey);
            }}
            onDoubleClick={(e) => e.stopPropagation()}
          >
            <button
              type="button"
              role="checkbox"
              aria-checked={isSelected}
              aria-label={isSelected ? `取消勾选 ${track.title}` : `勾选 ${track.title}`}
              onMouseDown={(e) => {
                if (e.shiftKey) {
                  e.preventDefault();
                }
              }}
              onClick={(e) => {
                e.stopPropagation();
                onToggleSelectTrack?.(track, index, e.shiftKey);
              }}
              onDoubleClick={(e) => e.stopPropagation()}
              className={`w-4 h-4 rounded-[4px] border flex items-center justify-center transition-colors ${
                isSelected
                  ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                  : 'bg-[#0C0D10]/85 border-white/[0.16] group-hover:border-white/[0.28] hover:!border-[#D4A853]/70 text-transparent'
              }`}
            >
              {isSelected && <Check className="w-2.5 h-2.5 stroke-[3]" />}
            </button>
          </td>
        )}

        <td
          className={`py-1.5 ${selectable ? 'pl-2 pr-2' : 'pl-4 pr-2'} align-middle`}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onPlayTrack(track, index);
            }}
            className={`w-7 h-7 rounded-full flex items-center justify-center transition-colors ${
              isCurrent
                ? 'bg-[#D4A853] text-[#111215]'
                : 'bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215]'
            }`}
            title="播放此曲"
          >
            {isCurrent && isAudioPlaying ? (
              <Volume2 className="w-3.5 h-3.5" />
            ) : (
              <Play className="w-3 h-3 fill-current ml-0.5" />
            )}
          </button>
        </td>

        <td
          title={`${discPrefix}${trackNoText}`}
          className="py-1.5 px-2 align-middle font-mono text-[11px] tabular-nums text-[#636978] truncate"
        >
          {discPrefix}
          {trackNoText}
        </td>

        <td className="py-1.5 px-2 align-middle">
          <div className="min-w-0">
            <div className="flex items-center gap-2 min-w-0">
              <p
                title={track.title}
                className={`text-[13px] font-medium truncate ${
                  isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                }`}
              >
                {track.title}
              </p>
              {track.cuePath &&
                (isSacdIso ? (
                  <span
                    title="SACD ISO 镜像"
                    className="px-1.5 py-[1px] rounded text-[11px] font-mono font-medium bg-[#D4A853]/12 text-[#D4A853] shrink-0"
                  >
                    SACD ISO
                  </span>
                ) : (
                  <span
                    title="CUE 分轨"
                    className="px-1.5 py-[1px] rounded text-[11px] font-mono font-medium bg-sky-500/12 text-sky-300 shrink-0"
                  >
                    .CUE
                  </span>
                ))}
            </div>
            {showArtistCol && (
              <p
                title={track.artist || '未知艺人'}
                className="text-[11px] text-[#636978] truncate md:hidden"
              >
                {track.artist || '未知艺人'}
              </p>
            )}
          </div>
        </td>

        {showArtistCol && (
          <td className="py-1.5 px-2 align-middle hidden md:table-cell">
            <div className="min-w-0">
              <p
                title={track.artist || '未知艺人'}
                className="text-[13px] text-[#9BA1AE] truncate"
              >
                {track.artist || '未知艺人'}
              </p>
              {!albumDetailMode && albumTitle && (
                <p
                  title={albumTitle}
                  className="text-[11px] text-[#636978] truncate"
                >
                  {albumTitle}
                </p>
              )}
            </div>
          </td>
        )}

        <td className="py-1.5 px-1.5 align-middle hidden md:table-cell whitespace-nowrap">
          <span
            title={specText}
            className="block max-w-full truncate text-[11px] font-mono tabular-nums text-[#9BA1AE]"
          >
            {specText}
          </span>
        </td>

        <td className="py-1.5 px-2 align-middle text-right font-mono text-[12px] tabular-nums text-[#636978]">
          {formatDuration(track.durationSecs)}
        </td>

        <td
          className="py-1.5 pl-2 pr-4 align-middle text-right whitespace-nowrap"
          onClick={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <div className="inline-flex items-center justify-end gap-0.5">
            {canReorder && onMoveTrackOrder && (
              <>
                <button
                  type="button"
                  disabled={isFirst}
                  onClick={() => onMoveTrackOrder(index, 'top')}
                  title="置顶"
                  aria-label="置顶"
                  className={`p-1.5 rounded-lg text-[#636978] transition-all ${
                    isFirst
                      ? 'opacity-0 group-hover:opacity-25 cursor-not-allowed'
                      : 'opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] hover:bg-white/[0.05]'
                  }`}
                >
                  <ArrowUpToLine className="w-3.5 h-3.5" />
                </button>
                <button
                  type="button"
                  disabled={isFirst}
                  onClick={() => onMoveTrackOrder(index, 'up')}
                  title="上移"
                  aria-label="上移"
                  className={`p-1.5 rounded-lg text-[#636978] transition-all ${
                    isFirst
                      ? 'opacity-0 group-hover:opacity-25 cursor-not-allowed'
                      : 'opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] hover:bg-white/[0.05]'
                  }`}
                >
                  <ArrowUp className="w-3.5 h-3.5" />
                </button>
                <button
                  type="button"
                  disabled={isLast}
                  onClick={() => onMoveTrackOrder(index, 'down')}
                  title="下移"
                  aria-label="下移"
                  className={`p-1.5 rounded-lg text-[#636978] transition-all ${
                    isLast
                      ? 'opacity-0 group-hover:opacity-25 cursor-not-allowed'
                      : 'opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] hover:bg-white/[0.05]'
                  }`}
                >
                  <ArrowDown className="w-3.5 h-3.5" />
                </button>
              </>
            )}

            {onPlayNext ? (
              <button
                type="button"
                onClick={(e) => {
                  if (e.shiftKey && onAppendQueue) {
                    onAppendQueue(track);
                  } else {
                    onPlayNext(track);
                  }
                }}
                title={onAppendQueue ? '下一首播放（Shift+点击加入队尾）' : '下一首播放'}
                aria-label="下一首播放"
                className="p-1.5 rounded-lg text-[#636978] opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] hover:bg-white/[0.05] transition-all"
              >
                <ListStart className="w-3.5 h-3.5" />
              </button>
            ) : onAppendQueue ? (
              <button
                type="button"
                onClick={() => onAppendQueue(track)}
                title="加入播放队列"
                aria-label="加入播放队列"
                className="p-1.5 rounded-lg text-[#636978] opacity-0 group-hover:opacity-100 focus:opacity-100 hover:text-[#D4A853] hover:bg-white/[0.05] transition-all"
              >
                <ListEnd className="w-3.5 h-3.5" />
              </button>
            ) : null}

            <button
              type="button"
              onClick={() => onSyncTrackToDap(track)}
              disabled={isSyncing}
              title={`同步到${dapLabel}`}
              className="p-1.5 rounded-lg text-[#636978] hover:text-emerald-300 hover:bg-emerald-500/10 transition-colors disabled:opacity-50"
            >
              {isSyncing ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
              ) : (
                <Smartphone className="w-3.5 h-3.5" />
              )}
            </button>

            <button
              type="button"
              onClick={() => onToggleFavorite(track)}
              title={isFavorite ? '取消喜欢' : '喜欢这首歌'}
              className={`p-1.5 rounded-lg transition-colors ${
                isFavorite
                  ? 'text-rose-400 hover:bg-white/[0.05]'
                  : 'text-[#636978] hover:text-rose-300 hover:bg-white/[0.05]'
              }`}
            >
              <Heart
                className={`w-3.5 h-3.5 ${isFavorite ? 'fill-current' : ''}`}
              />
            </button>

            <button
              type="button"
              onClick={() => onDeleteTrack(track)}
              title={canReorder ? '从歌单移除' : '永久删除单曲'}
              className="p-1.5 rounded-lg text-[#636978] hover:text-rose-400 hover:bg-rose-500/10 transition-colors"
            >
              <Trash2 className="w-3.5 h-3.5" />
            </button>
          </div>
        </td>
      </tr>
    );
  },
);

LibraryTrackRow.displayName = 'LibraryTrackRow';

export const LibraryTrackTable: React.FC<LibraryTrackTableProps> = ({
  tracks,
  loading = false,
  currentPlayingTrackId,
  isAudioPlaying,
  dapSyncingKeys,
  dapLabel,
  albumTitleById,
  albumDetailMode = false,
  groupByDisc,
  albumArtist,
  favoriteOverrides,
  resetScrollKey,
  scrollPositionRef,
  restoreScrollToken,
  rowHeight = 54,
  className = 'h-[calc(100vh-300px)] min-h-[420px] overflow-auto',
  emptyMessage = '暂无匹配单曲',
  emptyHint = '调整筛选条件或扫描曲库导入音频',
  selectable = false,
  selectedTrackIds,
  allSelected,
  someSelected,
  onToggleSelectTrack,
  onToggleSelectAll,
  reorderable = false,
  onMoveTrackOrder,
  onPlayTrack,
  onPlayNext,
  onAppendQueue,
  onSyncTrackToDap,
  onToggleFavorite,
  onDeleteTrack,
  onContextMenu,
}) => {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const canReorder = Boolean(reorderable && onMoveTrackOrder);
  const totalTracks = tracks.length;
  const hasTracks = totalTracks > 0;
  const hasFloatingBar = Boolean(
    (selectedTrackIds && selectedTrackIds.size > 0) || abCompareActive,
  );

  const isCompilation = useMemo(() => {
    if (!albumDetailMode) return false;
    const normalizedAlbumArtist = (albumArtist || '').trim().toLowerCase();
    const distinctArtists = new Set<string>();
    for (const tr of tracks) {
      const norm = (tr.artist || '').trim().toLowerCase();
      if (norm) {
        distinctArtists.add(norm);
      }
    }
    if (distinctArtists.size > 1) return true;
    if (distinctArtists.size === 1 && normalizedAlbumArtist) {
      return false;
    }
    return false;
  }, [albumDetailMode, albumArtist, tracks]);

  const showArtistCol = !albumDetailMode || isCompilation;
  const colSpan = (selectable ? 1 : 0) + (showArtistCol ? 1 : 0) + 6;

  const shouldGroupByDisc = useMemo(() => {
    if (groupByDisc === false) return false;
    if (reorderable && groupByDisc !== true) return false;
    if (tracks.length < 2) return false;
    if (!groupByDisc && !albumDetailMode) {
      const firstAlbumId = tracks[0].albumId;
      if (!firstAlbumId) return false;
      for (let i = 1; i < tracks.length; i += 1) {
        if (tracks[i].albumId !== firstAlbumId) return false;
      }
    }
    const distinctDiscs = new Set<number>();
    for (let i = 0; i < tracks.length; i += 1) {
      distinctDiscs.add(resolveLocalTrackDiscNo(tracks[i]));
      if (distinctDiscs.size >= 2) return true;
    }
    return false;
  }, [groupByDisc, albumDetailMode, reorderable, tracks]);

  const virtualItems = useMemo<VirtualTrackTableRow[]>(() => {
    if (!shouldGroupByDisc) {
      return tracks.map((track, trackIndex) => ({
        kind: 'track' as const,
        track,
        trackIndex,
      }));
    }
    const out: VirtualTrackTableRow[] = [];
    let i = 0;
    while (i < tracks.length) {
      const discNo = resolveLocalTrackDiscNo(tracks[i]);
      let j = i + 1;
      while (j < tracks.length && resolveLocalTrackDiscNo(tracks[j]) === discNo) {
        j += 1;
      }
      out.push({
        kind: 'disc',
        discNo,
        trackCount: j - i,
        key: `disc-${discNo}-${i}`,
      });
      for (let k = i; k < j; k += 1) {
        out.push({
          kind: 'track',
          track: tracks[k],
          trackIndex: k,
        });
      }
      i = j;
    }
    return out;
  }, [shouldGroupByDisc, tracks]);

  const resolvedAllSelected =
    allSelected ??
    (hasTracks && Boolean(selectedTrackIds && selectedTrackIds.size >= totalTracks));
  const resolvedSomeSelected =
    someSelected ?? Boolean(selectedTrackIds && selectedTrackIds.size > 0);
  const isIndeterminate = resolvedSomeSelected && !resolvedAllSelected;

  const onToggleSelectTrackRef =
    useRef<LibraryTrackTableProps['onToggleSelectTrack']>(onToggleSelectTrack);
  onToggleSelectTrackRef.current = onToggleSelectTrack;

  const handleToggleSelectTrack = useCallback(
    (track: LocalTrack, index: number, shiftKey: boolean) => {
      onToggleSelectTrackRef.current?.(track, index, shiftKey);
    },
    [],
  );

  const onMoveTrackOrderRef =
    useRef<LibraryTrackTableProps['onMoveTrackOrder']>(onMoveTrackOrder);
  onMoveTrackOrderRef.current = onMoveTrackOrder;

  const handleMoveTrackOrder = useCallback(
    (index: number, direction: 'up' | 'down' | 'top') => {
      onMoveTrackOrderRef.current?.(index, direction);
    },
    [],
  );

  const onToggleSelectAllRef =
    useRef<LibraryTrackTableProps['onToggleSelectAll']>(onToggleSelectAll);
  onToggleSelectAllRef.current = onToggleSelectAll;

  const handleToggleSelectAll = useCallback(() => {
    onToggleSelectAllRef.current?.();
  }, []);

  const tableHeader = useMemo(
    () => (
      <tr className="text-[11px] font-medium text-[#636978] shadow-[inset_0_-1px_0_rgba(255,255,255,0.07)]">
        {selectable && (
          <th className="py-3 pl-3.5 pr-1 w-9 align-middle">
            <button
              type="button"
              role="checkbox"
              aria-checked={resolvedAllSelected ? true : isIndeterminate ? 'mixed' : false}
              aria-label={resolvedAllSelected ? '取消全选曲目' : '全选当前列表曲目'}
              title={resolvedAllSelected ? '取消全选' : '全选当前列表'}
              disabled={!hasTracks}
              onClick={handleToggleSelectAll}
              className={`w-4 h-4 rounded-[4px] border flex items-center justify-center transition-colors disabled:opacity-35 disabled:cursor-not-allowed ${
                resolvedAllSelected
                  ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                  : isIndeterminate
                    ? 'bg-[#D4A853]/15 border-[#D4A853]/70 text-[#D4A853]'
                    : 'bg-[#0C0D10] border-white/[0.18] hover:border-[#D4A853]/60 text-transparent'
              }`}
            >
              {resolvedAllSelected ? (
                <Check className="w-2.5 h-2.5 stroke-[3]" />
              ) : isIndeterminate ? (
                <Minus className="w-2.5 h-2.5 stroke-[3]" />
              ) : null}
            </button>
          </th>
        )}
        <th className={`py-3 ${selectable ? 'pl-2 pr-2 w-[44px]' : 'pl-4 pr-2 w-[50px]'}`}>
          播放
        </th>
        <th className="py-3 px-2 w-[54px] font-mono tabular-nums">#</th>
        <th className="py-3 px-2">曲目</th>
        {showArtistCol && (
          <th className="py-3 px-2 hidden md:table-cell w-[20%]">
            {albumDetailMode ? '艺人' : '艺人 / 专辑'}
          </th>
        )}
        <th className="py-3 px-1.5 hidden md:table-cell w-[248px] min-w-[248px] xl:w-[258px] whitespace-nowrap">
          音频规格 / 码率
        </th>
        <th className="py-3 px-2 w-[68px] text-right">时长</th>
        <th className={`py-3 pl-2 pr-4 ${canReorder ? 'w-[196px]' : 'w-[136px]'} text-right`}>
          操作
        </th>
      </tr>
    ),
    [
      selectable,
      resolvedAllSelected,
      isIndeterminate,
      hasTracks,
      handleToggleSelectAll,
      showArtistCol,
      albumDetailMode,
      canReorder,
    ],
  );

  const emptyState = useMemo(
    () => (
      <div className="py-20 text-center space-y-2 text-[#636978]">
        <Music2 className="w-8 h-8 mx-auto opacity-35" />
        <p className="text-[15px] font-medium text-[#ECEEF2]">{emptyMessage}</p>
        <p className="text-[12px] text-[#636978]">{emptyHint}</p>
      </div>
    ),
    [emptyMessage, emptyHint],
  );

  const renderRow = useCallback(
    (item: VirtualTrackTableRow) => {
      if (item.kind === 'disc') {
        return (
          <tr
            key={item.key}
            style={{ height: rowHeight }}
            className="border-b border-white/[0.06] bg-white/[0.02] select-none"
          >
            <td colSpan={colSpan} className="p-0 align-middle">
              <div
                style={{ height: rowHeight }}
                className="px-4 flex items-center justify-between text-[11px] font-mono tabular-nums text-[#9BA1AE]"
              >
                <span className="font-medium tracking-wide text-[#ECEEF2]/85">
                  Disc {item.discNo}
                </span>
                <span className="text-[#636978]">{item.trackCount} 首</span>
              </div>
            </td>
          </tr>
        );
      }

      const { track, trackIndex: index } = item;
      const isCurrent = currentPlayingTrackId === track.id;
      const isSyncing = Boolean(dapSyncingKeys[`track:${track.id}`]);
      const isFavorite =
        favoriteOverrides && track.id in favoriteOverrides
          ? favoriteOverrides[track.id]
          : track.isFavorite;
      const albumTitle = albumTitleById?.get(track.albumId);
      const isSelected = Boolean(selectedTrackIds?.has(track.id));
      const isFirst = index === 0;
      const isLast = index === totalTracks - 1;

      return (
        <LibraryTrackRow
          key={reorderable ? `${track.id}-${index}` : track.id}
          track={track}
          index={index}
          rowHeight={rowHeight}
          isCurrent={isCurrent}
          isAudioPlaying={isAudioPlaying}
          isSyncing={isSyncing}
          isFavorite={isFavorite}
          selectable={selectable}
          isSelected={isSelected}
          canReorder={canReorder}
          isFirst={isFirst}
          isLast={isLast}
          albumTitle={albumDetailMode ? undefined : albumTitle}
          albumDetailMode={albumDetailMode}
          showArtistCol={showArtistCol}
          dapLabel={dapLabel}
          onToggleSelectTrack={handleToggleSelectTrack}
          onMoveTrackOrder={handleMoveTrackOrder}
          onPlayTrack={onPlayTrack}
          onPlayNext={onPlayNext}
          onAppendQueue={onAppendQueue}
          onSyncTrackToDap={onSyncTrackToDap}
          onToggleFavorite={onToggleFavorite}
          onDeleteTrack={onDeleteTrack}
          onContextMenu={onContextMenu}
        />
      );
    },
    [
      colSpan,
      currentPlayingTrackId,
      isAudioPlaying,
      dapSyncingKeys,
      favoriteOverrides,
      albumTitleById,
      albumDetailMode,
      showArtistCol,
      selectedTrackIds,
      totalTracks,
      reorderable,
      rowHeight,
      selectable,
      canReorder,
      dapLabel,
      handleToggleSelectTrack,
      handleMoveTrackOrder,
      onPlayTrack,
      onPlayNext,
      onAppendQueue,
      onSyncTrackToDap,
      onToggleFavorite,
      onDeleteTrack,
      onContextMenu,
    ],
  );

  return (
    <div className="rounded-xl bg-[#121419] border border-white/[0.07] overflow-hidden">
      {loading && tracks.length === 0 ? (
        <div className="py-20 flex flex-col items-center justify-center gap-2.5 text-[#9BA1AE]">
          <Loader2 className="w-5 h-5 animate-spin text-[#D4A853]" />
          <span className="text-[13px]">正在加载本地单曲...</span>
        </div>
      ) : (
        <VirtualTable
          items={virtualItems}
          rowHeight={rowHeight}
          overscan={14}
          colSpan={colSpan}
          header={tableHeader}
          renderRow={renderRow}
          resetScrollKey={resetScrollKey}
          scrollPositionRef={scrollPositionRef}
          restoreScrollToken={restoreScrollToken}
          hasFloatingBar={hasFloatingBar}
          className={className}
          tableClassName="w-full text-left border-collapse table-fixed"
          theadClassName="sticky top-0 z-10 bg-[#101217]"
          tbodyClassName="text-[13px]"
          emptyState={emptyState}
        />
      )}
    </div>
  );
};
