import React, {
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  AlertCircle,
  ArrowUpFromLine,
  AudioLines,
  BookOpen,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Disc3,
  DiscAlbum,
  Expand,
  HardDrive,
  HardDriveDownload,
  ImagePlus,
  ListEnd,
  ListPlus,
  ListStart,
  Loader2,
  Minus,
  Pause,
  PencilLine,
  Play,
  RefreshCw,
  Save,
  Search,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react';
import type {
  OpticalDiscSnapshot,
  OpticalTrack,
  OpticalUpdateMetaRequest,
} from '../types/ipc';
import {
  formatAudioSpec,
  formatBytes,
  formatDuration,
  resolveCoverSrc,
} from '../api/tauri';
import {
  BatchActionBar,
  type BatchActionItem,
} from '../components/BatchActionBar';
import {
  CoverManagerModal,
  type CoverManagerTarget,
} from '../components/CoverManagerModal';
import { OpticalRipModal } from '../components/optical/OpticalRipModal';
import { useAppStore } from '../store/useAppStore';
import { useBatchSelection } from '../utils/useBatchSelection';

type OpticalDriveItem = OpticalDiscSnapshot['drives'][number];

interface GalleryLightboxItem {
  key: string;
  src: string;
  title: string;
  subtitle: string;
  kind: 'cover' | 'booklet';
}

interface TrackMetaDraft {
  trackNo: number;
  discNo: number;
  durationSecs: number;
  isrc: string | null;
  title: string;
  artist: string;
}

const getOpticalTrackId = (track: OpticalTrack): string => track.id;

function formatDriveLabel(drive?: OpticalDriveItem | null, fallbackLetter?: string | null): string {
  if (drive) {
    const friendly = (drive.friendlyName || '').trim();
    if (friendly) return friendly;
    const hwModel = [drive.vendor, drive.product]
      .map((s) => (s || '').trim())
      .filter(Boolean)
      .join(' ');
    const letter = (drive.driveLetter || '').trim();
    if (hwModel && letter) return `${hwModel} (${letter})`;
    if (hwModel) return hwModel;
    if (letter) return `外置光驱 (${letter})`;
  }
  const cleanFallback = (fallbackLetter || '').trim();
  if (cleanFallback) {
    return `外置光驱 (${cleanFallback})`;
  }
  return '外置光驱';
}

function resolveDiscTypeLabel(snapshot: OpticalDiscSnapshot): string {
  if (snapshot.state === 'dataDisc') {
    return 'Hi-Res 数据光盘';
  }
  const kindLower = (snapshot.discKind || '').trim().toLowerCase();
  if (kindLower.includes('enhanced') || kindLower.includes('mixed')) {
    return 'Enhanced CD';
  }
  if (kindLower.includes('data')) {
    return 'Hi-Res 数据光盘';
  }
  return 'Red Book Audio CD';
}

function resolveMetadataSourceBadge(
  rawSource: string | null | undefined,
  isDataDisc: boolean,
): { label: string; toneClass: string } {
  const norm = (rawSource || '').trim().toLowerCase();
  if (norm === 'musicbrainz' || norm.includes('musicbrainz')) {
    return {
      label: 'MusicBrainz',
      toneClass: 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25',
    };
  }
  if (norm === 'cdtext' || norm === 'cd-text' || norm === 'cd_text') {
    return {
      label: 'CD-TEXT',
      toneClass: 'bg-[#D4A853]/12 text-[#D4A853] border-[#D4A853]/28',
    };
  }
  if (
    norm === 'gnudb' ||
    norm === 'freedb' ||
    norm === 'cddb'
  ) {
    return {
      label: 'GnuDB CDDB',
      toneClass: 'bg-emerald-500/12 text-emerald-300 border-emerald-500/25',
    };
  }
  if (
    norm === 'cache' ||
    norm === 'cached' ||
    norm === 'offline' ||
    norm === 'db' ||
    norm === 'user' ||
    norm === 'edited'
  ) {
    return {
      label: '离线缓存',
      toneClass: 'bg-sky-500/12 text-sky-300 border-sky-500/25',
    };
  }
  if (
    norm === 'tags' ||
    norm === 'tag' ||
    norm === 'datadisc' ||
    norm === 'data_disc' ||
    norm === 'cue' ||
    norm === 'sacd' ||
    norm === 'disc'
  ) {
    return {
      label: '碟内标签',
      toneClass: 'bg-white/[0.06] text-[#ECEEF2] border-white/[0.1]',
    };
  }
  if (isDataDisc) {
    return {
      label: '碟内标签',
      toneClass: 'bg-white/[0.06] text-[#ECEEF2] border-white/[0.1]',
    };
  }
  if (norm === 'toc' || !norm) {
    return {
      label: 'TOC 扇区表',
      toneClass: 'bg-white/[0.05] text-[#9BA1AE] border-white/[0.08]',
    };
  }
  return {
    label: (rawSource || '').trim(),
    toneClass: 'bg-white/[0.05] text-[#9BA1AE] border-white/[0.08]',
  };
}

function getPathBasename(rawPath: string): string {
  const cleaned = (rawPath || '').trim();
  if (!cleaned) return '';
  const parts = cleaned.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || cleaned;
}

function normalizePathForCompare(rawPath: string | null | undefined): string {
  return (rawPath || '').trim().replace(/\\/g, '/').toLowerCase();
}

function formatDataTrackDisplayPath(track: OpticalTrack): string {
  const raw = (track.streamUrl || '').trim();
  if (!raw) return track.format || '--';
  if (raw.startsWith('http://') || raw.startsWith('https://')) {
    return `${track.format || 'CD-DA'} Loopback`;
  }
  const strippedDrive = raw.replace(/^[A-Za-z]:[/\\]+/, '');
  return strippedDrive || getPathBasename(raw);
}

// ============================================================================
// Memoized Track Row
// ============================================================================

interface OpticalTrackRowProps {
  track: OpticalTrack;
  index: number;
  isAudioCd: boolean;
  fallbackArtist: string;
  isSelected: boolean;
  isCurrent: boolean;
  isPlaying: boolean;
  onToggleSelect: (track: OpticalTrack, index: number, shiftKey: boolean) => void;
  onPlayTrack: (trackNo: number) => void;
  onTogglePlayCurrent: () => void;
  onPlayNext: (trackNo: number) => void;
  onAppendQueue: (trackNo: number) => void;
  onRipSingle: (trackNo: number) => void;
}

const OpticalTrackRow = React.memo<OpticalTrackRowProps>(
  ({
    track,
    index,
    isAudioCd,
    fallbackArtist,
    isSelected,
    isCurrent,
    isPlaying,
    onToggleSelect,
    onPlayTrack,
    onTogglePlayCurrent,
    onPlayNext,
    onAppendQueue,
    onRipSingle,
  }) => {
    const discPrefix = track.discNo > 1 ? `D${track.discNo}·` : '';
    const trackNoPadded =
      track.trackNo > 0 ? String(track.trackNo).padStart(2, '0') : '--';
    const hasSectorSpan = isAudioCd || track.sectorCount > 0;
    const endLba =
      track.sectorCount > 0 ? track.startLba + track.sectorCount - 1 : track.startLba;
    const rawSectorBytes = track.sectorCount * 2352;
    const specText = formatAudioSpec(
      track.sampleRate,
      track.bitDepth,
      track.format,
      track.bitrateKbps,
    );
    const isSacdIso = Boolean(track.cuePath?.startsWith('sacd-iso://'));
    const displayArtist = (track.artist || '').trim() || fallbackArtist || '未知艺人';

    const rowToneClass =
      isCurrent && isSelected
        ? 'bg-[#D4A853]/[0.14]'
        : isCurrent
          ? 'bg-[#D4A853]/[0.09]'
          : isSelected
            ? 'bg-[#D4A853]/[0.06] hover:bg-[#D4A853]/[0.1]'
            : 'hover:bg-white/[0.03]';

    return (
      <tr
        aria-selected={isSelected}
        onMouseDown={(e) => {
          if (e.shiftKey) {
            e.preventDefault();
          }
        }}
        onClick={(e) => {
          if (e.shiftKey || e.ctrlKey || e.metaKey) {
            e.preventDefault();
            onToggleSelect(track, index, e.shiftKey);
          }
        }}
        onDoubleClick={() => onPlayTrack(track.trackNo)}
        className={`group border-b border-white/[0.05] last:border-b-0 transition-colors cursor-pointer ${rowToneClass}`}
      >
        {/* Checkbox */}
        <td
          className="py-2.5 pl-4 pr-1.5 w-10 align-middle"
          onClick={(e) => {
            e.stopPropagation();
            onToggleSelect(track, index, e.shiftKey);
          }}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            role="checkbox"
            aria-checked={isSelected}
            aria-label={isSelected ? `取消选择 ${track.title}` : `选择 ${track.title}`}
            onMouseDown={(e) => {
              if (e.shiftKey) {
                e.preventDefault();
              }
            }}
            onClick={(e) => {
              e.stopPropagation();
              onToggleSelect(track, index, e.shiftKey);
            }}
            onDoubleClick={(e) => e.stopPropagation()}
            className={`w-4 h-4 rounded-[4px] border flex items-center justify-center transition-colors ${
              isSelected
                ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                : 'bg-[#0C0D10]/90 border-white/[0.16] group-hover:border-white/[0.28] hover:!border-[#D4A853]/70 text-transparent'
            }`}
          >
            {isSelected && <Check className="w-2.5 h-2.5 stroke-[3]" />}
          </button>
        </td>

        {/* Track # / Active Playing Waveform Indicator */}
        <td
          className="py-2.5 px-2.5 w-14 align-middle"
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              if (isCurrent) {
                onTogglePlayCurrent();
              } else {
                onPlayTrack(track.trackNo);
              }
            }}
            title={
              isCurrent
                ? isPlaying
                  ? '暂停当前音轨'
                  : '继续播放当前音轨'
                : `从第 ${trackNoPadded} 轨开始播放`
            }
            className={`w-8 h-7 rounded-md flex items-center justify-center font-mono text-[12px] tabular-nums transition-colors ${
              isCurrent
                ? 'bg-[#D4A853]/18 border border-[#D4A853]/40 text-[#D4A853]'
                : 'text-[#636978] group-hover:bg-white/[0.06] group-hover:text-[#ECEEF2]'
            }`}
          >
            {isCurrent ? (
              isPlaying ? (
                <AudioLines className="w-3.5 h-3.5 text-[#D4A853] animate-pulse" />
              ) : (
                <Pause className="w-3.5 h-3.5 text-[#D4A853]" />
              )
            ) : (
              <>
                <span className="group-hover:hidden">
                  {discPrefix}
                  {trackNoPadded}
                </span>
                <Play className="w-3 h-3 fill-current ml-0.5 hidden group-hover:block text-[#D4A853]" />
              </>
            )}
          </button>
        </td>

        {/* Track Title / Artist + ISRC */}
        <td className="py-2.5 px-3 align-middle min-w-[200px]">
          <div className="min-w-0 space-y-0.5">
            <div className="flex items-center gap-2 min-w-0">
              <span
                title={track.title}
                className={`text-[13px] font-medium truncate ${
                  isCurrent ? 'text-[#D4A853]' : 'text-[#ECEEF2]'
                }`}
              >
                {track.title || `Track ${trackNoPadded}`}
              </span>
              {!hasSectorSpan && track.cuePath && (
                <span
                  title={isSacdIso ? 'SACD ISO 镜像直读' : '.cue 分轨表索引'}
                  className="font-mono text-[11px] text-[#9BA1AE] shrink-0"
                >
                  · {isSacdIso ? 'SACD ISO' : 'CUE'}
                </span>
              )}
            </div>
            <div className="flex items-center gap-1.5 text-[12px] text-[#9BA1AE] min-w-0">
              <span title={displayArtist} className="truncate">
                {displayArtist}
              </span>
              {track.isrc && (
                <>
                  <span className="text-[#6E7482] shrink-0">·</span>
                  <span
                    title={`ISRC: ${track.isrc}`}
                    className="font-mono text-[11px] tabular-nums text-[#6E7482] shrink-0"
                  >
                    {track.isrc}
                  </span>
                </>
              )}
            </div>
          </div>
        </td>

        {/* LBA Sector Range (for CD-DA) or Format Path (for Data Disc) */}
        <td className="py-2.5 px-3 align-middle hidden lg:table-cell">
          {hasSectorSpan ? (
            <div className="flex items-center gap-1.5 flex-wrap font-mono text-[12px] tabular-nums text-[#9BA1AE]">
              <span
                title={`起始扇区 ${track.startLba.toLocaleString()} – 结束扇区 ${endLba.toLocaleString()} · 共 ${track.sectorCount.toLocaleString()} 扇区 (${formatBytes(rawSectorBytes)})`}
                className="whitespace-nowrap"
              >
                {track.startLba.toLocaleString()} – {endLba.toLocaleString()}
              </span>
              {track.ramCached && (
                <>
                  <span className="text-[#6E7482]">·</span>
                  <span title="已缓存至内存" className="text-[11px] text-emerald-300/90 shrink-0">
                    RAM
                  </span>
                </>
              )}
            </div>
          ) : (
            <div className="flex items-center gap-1.5 min-w-0 max-w-[260px] font-mono text-[12px] text-[#9BA1AE]">
              <span title={track.streamUrl} className="truncate">
                {formatDataTrackDisplayPath(track)}
              </span>
              {track.ramCached && (
                <>
                  <span className="text-[#6E7482] shrink-0">·</span>
                  <span title="已缓存至内存" className="text-[11px] text-emerald-300/90 shrink-0">
                    RAM
                  </span>
                </>
              )}
            </div>
          )}
        </td>

        {/* Audio Spec */}
        <td className="py-2.5 px-3 align-middle hidden sm:table-cell">
          <span className="font-mono text-[12px] tabular-nums text-[#9BA1AE] whitespace-nowrap">
            {specText}
          </span>
        </td>

        {/* Duration */}
        <td className="py-2.5 px-3 align-middle text-right font-mono text-[12px] tabular-nums text-[#9BA1AE] whitespace-nowrap">
          {formatDuration(track.durationSecs)}
        </td>

        {/* Row Hover Quick Actions */}
        <td
          className="py-2.5 pl-2 pr-4 align-middle text-right whitespace-nowrap"
          onClick={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <div className="inline-flex items-center justify-end gap-1 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-within:opacity-100 transition-opacity">
            <button
              type="button"
              onClick={() => onPlayTrack(track.trackNo)}
              title="立即播放"
              aria-label={`立即播放 ${track.title}`}
              className="w-7 h-7 rounded-md bg-white/[0.05] hover:bg-[#D4A853] text-[#ECEEF2] hover:text-[#111215] border border-white/[0.07] hover:border-[#D4A853] inline-flex items-center justify-center transition-colors"
            >
              <Play className="w-3.5 h-3.5 fill-current ml-0.5" />
            </button>
            <button
              type="button"
              onClick={() => onPlayNext(track.trackNo)}
              title="下一首播放"
              aria-label={`下一首播放 ${track.title}`}
              className="w-7 h-7 rounded-md bg-white/[0.05] hover:bg-white/[0.11] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.07] inline-flex items-center justify-center transition-colors"
            >
              <ListStart className="w-3.5 h-3.5" />
            </button>
            <button
              type="button"
              onClick={() => onAppendQueue(track.trackNo)}
              title="追加至队列"
              aria-label={`追加至队列 ${track.title}`}
              className="w-7 h-7 rounded-md bg-white/[0.05] hover:bg-white/[0.11] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.07] inline-flex items-center justify-center transition-colors"
            >
              <ListEnd className="w-3.5 h-3.5" />
            </button>
            <button
              type="button"
              onClick={() => onRipSingle(track.trackNo)}
              title="单曲抓轨"
              aria-label={`单曲抓轨 ${track.title}`}
              className="w-7 h-7 rounded-md bg-white/[0.05] hover:bg-[#D4A853]/20 text-[#9BA1AE] hover:text-[#D4A853] border border-white/[0.07] hover:border-[#D4A853]/35 inline-flex items-center justify-center transition-colors"
            >
              <HardDriveDownload className="w-3.5 h-3.5" />
            </button>
          </div>
        </td>
      </tr>
    );
  },
);

const TOP_MODAL_DOM_SELECTOR =
  '[data-top-modal="true"], [role="dialog"][aria-modal="true"]';

function isTopMostModal(selfEl: HTMLElement | null): boolean {
  if (!selfEl) return true;
  const modals = Array.from(
    document.querySelectorAll<HTMLElement>(TOP_MODAL_DOM_SELECTOR),
  );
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
      if (node instanceof HTMLElement && node.matches(TOP_MODAL_DOM_SELECTOR)) {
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

function isEditableEventTarget(target: EventTarget | null): boolean {
  if (target instanceof HTMLElement) {
    const tag = target.tagName;
    if (
      tag === 'INPUT' ||
      tag === 'TEXTAREA' ||
      tag === 'SELECT' ||
      target.isContentEditable
    ) {
      return true;
    }
  }
  if (
    typeof document !== 'undefined' &&
    document.activeElement instanceof HTMLElement
  ) {
    const active = document.activeElement;
    const tag = active.tagName;
    if (
      tag === 'INPUT' ||
      tag === 'TEXTAREA' ||
      tag === 'SELECT' ||
      active.isContentEditable
    ) {
      return true;
    }
  }
  return false;
}

// ============================================================================
// Disc Metadata Editor Modal
// ============================================================================

interface OpticalMetaEditorModalProps {
  snapshot: OpticalDiscSnapshot;
  onClose: () => void;
  onSave: (req: OpticalUpdateMetaRequest) => Promise<unknown>;
}

const OpticalMetaEditorModal: React.FC<OpticalMetaEditorModalProps> = ({
  snapshot,
  onClose,
  onSave,
}) => {
  const [albumTitle, setAlbumTitle] = useState(snapshot.albumTitle || '');
  const [artist, setArtist] = useState(snapshot.artist || '');
  const [year, setYear] = useState(snapshot.year || '');
  const [label, setLabel] = useState(snapshot.label || '');
  const [catalogNo, setCatalogNo] = useState(snapshot.catalogNo || '');
  const [tracks, setTracks] = useState<TrackMetaDraft[]>(() =>
    snapshot.tracks.map((t) => ({
      trackNo: t.trackNo,
      discNo: t.discNo,
      durationSecs: t.durationSecs,
      isrc: t.isrc ?? null,
      title: t.title || '',
      artist: t.artist || '',
    })),
  );
  const [saving, setSaving] = useState(false);
  const modalRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (e.defaultPrevented) return;
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!saving) {
          onClose();
        }
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [saving, onClose]);

  const handleTrackFieldChange = useCallback(
    (trackNo: number, field: 'title' | 'artist', value: string) => {
      setTracks((prev) =>
        prev.map((item) =>
          item.trackNo === trackNo ? { ...item, [field]: value } : item,
        ),
      );
    },
    [],
  );

  const handleApplyAlbumArtistToAll = useCallback(() => {
    const trimmed = artist.trim();
    if (!trimmed) return;
    setTracks((prev) => prev.map((item) => ({ ...item, artist: trimmed })));
  }, [artist]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving || !snapshot.discId) return;

    const cleanAlbumTitle =
      albumTitle.trim() || snapshot.albumTitle || 'Audio CD';
    const cleanArtist = artist.trim() || snapshot.artist || '未知艺人';

    const req: OpticalUpdateMetaRequest = {
      discId: snapshot.discId,
      albumTitle: cleanAlbumTitle,
      artist: cleanArtist,
      year: year.trim() || null,
      label: label.trim() || null,
      catalogNo: catalogNo.trim() || null,
      trackTitles: tracks.map((t): [number, string, string] => [
        t.trackNo,
        t.title.trim() || `Track ${String(t.trackNo).padStart(2, '0')}`,
        t.artist.trim() || cleanArtist,
      ]),
    };

    setSaving(true);
    try {
      await onSave(req);
      onClose();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-labelledby="optical-meta-editor-title"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75"
      onClick={(e) => {
        if (e.target === e.currentTarget && !saving) {
          onClose();
        }
      }}
    >
      <form
        onSubmit={(e) => void handleSubmit(e)}
        className="w-full max-w-[840px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl overflow-hidden"
      >
        {/* Modal Header */}
        <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#101217] flex items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <PencilLine className="w-4 h-4 text-[#D4A853] shrink-0" />
            <h3
              id="optical-meta-editor-title"
              className="text-[15px] font-semibold text-[#ECEEF2] truncate"
            >
              编辑碟片信息
            </h3>
            {snapshot.discId && (
              <span className="text-[12px] font-mono tabular-nums text-[#6E7482] shrink-0">
                DiscID {snapshot.discId}
              </span>
            )}
          </div>
          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            aria-label="关闭碟片信息编辑器"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Scrollable Body */}
        <div className="flex-1 min-h-0 overflow-y-auto p-5 space-y-5">
          <p className="text-[12px] text-[#6E7482]">修改将保存在本地碟片信息库</p>

          {/* Album-Level Fields */}
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3.5">
            <div className="space-y-1.5">
              <label className="block text-[12px] font-medium text-[#9BA1AE]">
                专辑名称
              </label>
              <input
                type="text"
                required
                value={albumTitle}
                onChange={(e) => setAlbumTitle(e.target.value)}
                placeholder="输入专辑标题"
                className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>

            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <label className="block text-[12px] font-medium text-[#9BA1AE]">
                  专辑艺人
                </label>
                <button
                  type="button"
                  onClick={handleApplyAlbumArtistToAll}
                  disabled={!artist.trim()}
                  className="text-[11px] text-[#D4A853] hover:text-[#DFB968] disabled:opacity-40 transition-colors"
                >
                  同步至全部曲目艺人
                </button>
              </div>
              <input
                type="text"
                value={artist}
                onChange={(e) => setArtist(e.target.value)}
                placeholder="输入专辑主艺人 / 指挥 / 乐团"
                className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-3 gap-3.5">
            <div className="space-y-1.5">
              <label className="block text-[12px] font-medium text-[#9BA1AE]">
                发行年份
              </label>
              <input
                type="text"
                value={year}
                onChange={(e) => setYear(e.target.value)}
                placeholder="如 1995"
                className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>

            <div className="space-y-1.5">
              <label className="block text-[12px] font-medium text-[#9BA1AE]">
                厂牌
              </label>
              <input
                type="text"
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                placeholder="如 Deutsche Grammophon"
                className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>

            <div className="space-y-1.5">
              <label className="block text-[12px] font-medium text-[#9BA1AE]">
                唱片编号
              </label>
              <input
                type="text"
                value={catalogNo}
                onChange={(e) => setCatalogNo(e.target.value)}
                placeholder="如 447 400-2"
                className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>
          </div>

          {/* Per-Track Titles & Artists */}
          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-[13px] font-semibold text-[#ECEEF2]">
                分轨曲目
              </span>
              <span className="text-[12px] font-mono tabular-nums text-[#636978]">
                {tracks.length} 首
              </span>
            </div>

            <div className="rounded-xl bg-[#0C0D10] border border-white/[0.07] overflow-hidden">
              <div className="grid grid-cols-[46px_1fr_190px_62px] gap-2.5 px-3.5 py-2 border-b border-white/[0.07] bg-[#161920]/70 text-[11px] font-medium text-[#636978]">
                <span>轨号</span>
                <span>曲目名称</span>
                <span>曲目艺人</span>
                <span className="text-right">时长</span>
              </div>

              <div className="divide-y divide-white/[0.05] max-h-[300px] overflow-y-auto">
                {tracks.map((item) => {
                  const noText = String(item.trackNo).padStart(2, '0');
                  return (
                    <div
                      key={item.trackNo}
                      className="grid grid-cols-[46px_1fr_190px_62px] gap-2.5 items-center px-3.5 py-1.5"
                    >
                      <span className="font-mono text-[12px] tabular-nums text-[#636978]">
                        {item.discNo > 1 ? `D${item.discNo}·` : ''}
                        {noText}
                      </span>
                      <input
                        type="text"
                        value={item.title}
                        onChange={(e) =>
                          handleTrackFieldChange(
                            item.trackNo,
                            'title',
                            e.target.value,
                          )
                        }
                        placeholder={`Track ${noText}`}
                        className="w-full px-2.5 py-1.5 rounded-md bg-[#121419] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
                      />
                      <input
                        type="text"
                        value={item.artist}
                        onChange={(e) =>
                          handleTrackFieldChange(
                            item.trackNo,
                            'artist',
                            e.target.value,
                          )
                        }
                        placeholder={artist.trim() || '同专辑艺人'}
                        className="w-full px-2.5 py-1.5 rounded-md bg-[#121419] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                      />
                      <span className="text-right font-mono text-[12px] tabular-nums text-[#636978]">
                        {formatDuration(item.durationSecs)}
                      </span>
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#101217] flex items-center justify-end gap-2.5 shrink-0">
          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            className="px-4 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium transition-colors disabled:opacity-40"
          >
            取消
          </button>
          <button
            type="submit"
            disabled={saving || !snapshot.discId}
            className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
          >
            {saving ? (
              <Loader2 className="w-3.5 h-3.5 animate-spin" />
            ) : (
              <Save className="w-3.5 h-3.5" />
            )}
            <span>{saving ? '保存中...' : '保存碟片信息'}</span>
          </button>
        </div>
      </form>
    </div>
  );
};

// ============================================================================
// Full-Screen Cover & Booklet Lightbox Viewer
// ============================================================================

interface OpticalArtworkLightboxProps {
  items: readonly GalleryLightboxItem[];
  initialIndex: number;
  albumTitle: string;
  onClose: () => void;
}

const OpticalArtworkLightbox: React.FC<OpticalArtworkLightboxProps> = ({
  items,
  initialIndex,
  albumTitle,
  onClose,
}) => {
  const [index, setIndex] = useState(() =>
    Math.min(Math.max(0, initialIndex), Math.max(0, items.length - 1)),
  );
  const [zoomed, setZoomed] = useState(false);
  const modalRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setIndex((prev) =>
      Math.min(Math.max(0, prev), Math.max(0, items.length - 1)),
    );
  }, [items.length]);

  const goPrev = useCallback(() => {
    if (items.length <= 1) return;
    setZoomed(false);
    setIndex((prev) => (prev - 1 + items.length) % items.length);
  }, [items.length]);

  const goNext = useCallback(() => {
    if (items.length <= 1) return;
    setZoomed(false);
    setIndex((prev) => (prev + 1) % items.length);
  }, [items.length]);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (!isTopMostModal(modalRef.current)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      } else if (
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !isEditableEventTarget(e.target) &&
        (e.key === 'ArrowLeft' || e.key === '[')
      ) {
        e.preventDefault();
        e.stopPropagation();
        goPrev();
      } else if (
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !isEditableEventTarget(e.target) &&
        (e.key === 'ArrowRight' || e.key === ']')
      ) {
        e.preventDefault();
        e.stopPropagation();
        goNext();
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [onClose, goPrev, goNext]);

  if (items.length === 0) return null;
  const activeItem = items[index] ?? items[0];

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="高清封面与内页画册检视器"
      className="fixed inset-0 z-50 bg-[#08090C]/95 flex flex-col select-none"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          onClose();
        }
      }}
    >
      {/* Top Bar */}
      <div className="px-5 py-3.5 border-b border-white/[0.07] bg-[#0C0D10] flex items-center justify-between gap-4 shrink-0">
        <div className="flex items-center gap-3 min-w-0">
          <span className="px-2 py-0.5 rounded text-[11px] font-mono tabular-nums bg-[#D4A853]/14 text-[#D4A853] border border-[#D4A853]/30 shrink-0">
            {index + 1} / {items.length}
          </span>
          <div className="min-w-0">
            <p
              title={`${albumTitle || '光盘图像'} · ${activeItem.title}`}
              className="text-[13px] font-semibold text-[#ECEEF2] truncate"
            >
              {albumTitle || '光盘图像'} · {activeItem.title}
            </p>
            {activeItem.subtitle && (
              <p
                title={activeItem.subtitle}
                className="text-[11px] font-mono text-[#636978] truncate"
              >
                {activeItem.subtitle}
              </p>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2 shrink-0">
          <button
            type="button"
            onClick={() => setZoomed((z) => !z)}
            className="h-8 px-3 rounded-lg bg-white/[0.05] hover:bg-white/[0.1] text-[#ECEEF2] border border-white/[0.08] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors"
          >
            {zoomed ? (
              <>
                <ZoomOut className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>适应窗口</span>
              </>
            ) : (
              <>
                <ZoomIn className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>原尺寸放大</span>
              </>
            )}
          </button>

          <button
            type="button"
            onClick={onClose}
            aria-label="关闭大图检视"
            className="w-8 h-8 rounded-lg bg-white/[0.05] hover:bg-white/[0.1] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.08] inline-flex items-center justify-center transition-colors"
          >
            <X className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* Main Viewport */}
      <div
        className="relative flex-1 min-h-0 overflow-auto flex items-center justify-center p-6"
        onClick={(e) => {
          if (e.target === e.currentTarget) {
            onClose();
          }
        }}
      >
        {items.length > 1 && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              goPrev();
            }}
            aria-label="上一张"
            className="fixed left-5 top-1/2 -translate-y-1/2 z-10 w-10 h-10 rounded-full bg-[#121419]/90 hover:bg-[#161920] text-[#ECEEF2] border border-white/[0.12] shadow-2xl inline-flex items-center justify-center transition-colors"
          >
            <ChevronLeft className="w-5 h-5" />
          </button>
        )}

        <img
          src={activeItem.src}
          alt={activeItem.title}
          onClick={(e) => {
            e.stopPropagation();
            setZoomed((z) => !z);
          }}
          className={`rounded-xl border border-white/[0.1] shadow-2xl bg-[#0C0D10] transition-transform duration-200 ${
            zoomed
              ? 'max-w-none max-h-none w-auto h-auto cursor-zoom-out'
              : 'max-w-full max-h-full object-contain cursor-zoom-in'
          }`}
        />

        {items.length > 1 && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              goNext();
            }}
            aria-label="下一张"
            className="fixed right-5 top-1/2 -translate-y-1/2 z-10 w-10 h-10 rounded-full bg-[#121419]/90 hover:bg-[#161920] text-[#ECEEF2] border border-white/[0.12] shadow-2xl inline-flex items-center justify-center transition-colors"
          >
            <ChevronRight className="w-5 h-5" />
          </button>
        )}
      </div>

      {/* Filmstrip Thumbnails */}
      {items.length > 1 && (
        <div className="px-5 py-3 border-t border-white/[0.07] bg-[#0C0D10] flex items-center justify-center gap-2 overflow-x-auto shrink-0">
          {items.map((item, idx) => {
            const active = idx === index;
            return (
              <button
                key={item.key}
                type="button"
                onClick={() => {
                  setZoomed(false);
                  setIndex(idx);
                }}
                title={item.title}
                className={`relative w-12 h-12 rounded-lg overflow-hidden border shrink-0 transition-all ${
                  active
                    ? 'border-[#D4A853] ring-1 ring-[#D4A853]/60 opacity-100'
                    : 'border-white/[0.08] opacity-55 hover:opacity-90'
                }`}
              >
                <img
                  src={item.src}
                  alt={item.title}
                  className="w-full h-full object-cover"
                />
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
};

// ============================================================================
// Main OpticalPage Workspace
// ============================================================================

export const OpticalPage: React.FC = () => {
  // Atomic playback primitives (STRICT Redline #2 compliance)
  const activeTrackId = useAppStore((s) =>
    s.playback.isAudition ? null : (s.playback.currentTrack?.id ?? null),
  );
  const isPlaying = useAppStore((s) => s.playback.isPlaying);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const togglePlay = useAppStore((s) => s.togglePlay);

  // Optical store state & actions
  const opticalSnapshot = useAppStore((s) => s.opticalSnapshot);
  const opticalLoading = useAppStore((s) => s.opticalLoading);
  const opticalRipProgress = useAppStore((s) => s.opticalRipProgress);
  const refreshOpticalStatus = useAppStore((s) => s.refreshOpticalStatus);
  const selectOpticalDrive = useAppStore((s) => s.selectOpticalDrive);
  const ejectOpticalDisc = useAppStore((s) => s.ejectOpticalDisc);
  const playOpticalDisc = useAppStore((s) => s.playOpticalDisc);
  const playOpticalTracks = useAppStore((s) => s.playOpticalTracks);
  const updateOpticalDiscMeta = useAppStore((s) => s.updateOpticalDiscMeta);
  const refreshOpticalCoverOnline = useAppStore(
    (s) => s.refreshOpticalCoverOnline,
  );
  const openOpticalRipModal = useAppStore((s) => s.openOpticalRipModal);

  // Local UI state
  const [driveMenuOpen, setDriveMenuOpen] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [ejecting, setEjecting] = useState(false);
  const [refreshingCover, setRefreshingCover] = useState(false);
  const [coverBroken, setCoverBroken] = useState(false);
  const [coverManagerOpen, setCoverManagerOpen] = useState(false);
  const [metaEditorOpen, setMetaEditorOpen] = useState(false);
  const [lightboxState, setLightboxState] = useState<{
    open: boolean;
    initialIndex: number;
  }>({ open: false, initialIndex: 0 });
  const [trackQuery, setTrackQuery] = useState('');
  const deferredTrackQuery = useDeferredValue(trackQuery);

  const driveDropdownRef = useRef<HTMLDivElement | null>(null);
  const didInitialProbeRef = useRef(false);

  // Initial silent hydration probe if store has not probed yet
  useEffect(() => {
    if (didInitialProbeRef.current) return;
    didInitialProbeRef.current = true;
    if (!opticalSnapshot || !opticalSnapshot.updatedAt) {
      void refreshOpticalStatus(false);
    }
  }, [opticalSnapshot, refreshOpticalStatus]);

  // Close drive selector menu on outside click or Escape
  useEffect(() => {
    if (!driveMenuOpen) return;
    const handlePointerDown = (e: MouseEvent) => {
      if (
        driveDropdownRef.current &&
        e.target instanceof Node &&
        !driveDropdownRef.current.contains(e.target)
      ) {
        setDriveMenuOpen(false);
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setDriveMenuOpen(false);
      }
    };
    window.addEventListener('mousedown', handlePointerDown);
    window.addEventListener('keydown', handleKeyDown, true);
    return () => {
      window.removeEventListener('mousedown', handlePointerDown);
      window.removeEventListener('keydown', handleKeyDown, true);
    };
  }, [driveMenuOpen]);

  const drives = opticalSnapshot?.drives ?? [];
  const activeDriveLetter =
    opticalSnapshot?.activeDrive ?? drives[0]?.driveLetter ?? null;
  const activeDriveInfo = useMemo(
    () =>
      drives.find(
        (d) =>
          d.driveLetter.toUpperCase() ===
          (activeDriveLetter || '').toUpperCase(),
      ) ??
      drives[0] ??
      null,
    [drives, activeDriveLetter],
  );
  const activeDriveFriendlyName = useMemo(
    () => formatDriveLabel(activeDriveInfo, activeDriveLetter),
    [activeDriveInfo, activeDriveLetter],
  );

  const mediaState =
    opticalSnapshot?.state ?? (opticalLoading ? 'loading' : 'noDrive');
  const isDiscLoaded =
    Boolean(opticalSnapshot) &&
    (mediaState === 'audioCd' || mediaState === 'dataDisc');
  const isAudioCd = mediaState === 'audioCd';
  const isRipRunning = Boolean(
    opticalRipProgress?.running || opticalSnapshot?.ripping,
  );
  const hasDrive = drives.length > 0;
  const activeDiscId = opticalSnapshot?.discId ?? null;

  const coverSrc = useMemo(
    () =>
      resolveCoverSrc(
        opticalSnapshot?.coverPath ?? null,
        opticalSnapshot?.coverUpdatedAt ?? null,
      ),
    [opticalSnapshot?.coverPath, opticalSnapshot?.coverUpdatedAt],
  );

  useEffect(() => {
    setCoverBroken(false);
  }, [coverSrc]);

  const hasValidCover = Boolean(coverSrc && !coverBroken);

  // Build unified gallery items for large cover + booklet scans
  const galleryItems = useMemo<GalleryLightboxItem[]>(() => {
    if (!opticalSnapshot) return [];
    const list: GalleryLightboxItem[] = [];
    const coverNorm = normalizePathForCompare(opticalSnapshot.coverPath);

    if (coverSrc && !coverBroken) {
      list.push({
        key: `cover::${opticalSnapshot.coverPath || 'main'}`,
        src: coverSrc,
        title: '专辑高清主封面',
        subtitle: getPathBasename(opticalSnapshot.coverPath || ''),
        kind: 'cover',
      });
    }

    const booklets = opticalSnapshot.bookletImages ?? [];
    let bookletPage = 0;
    for (let i = 0; i < booklets.length; i += 1) {
      const rawPath = booklets[i];
      if (!rawPath) continue;
      if (coverNorm && normalizePathForCompare(rawPath) === coverNorm && list.length > 0) {
        continue;
      }
      const resolved = resolveCoverSrc(rawPath);
      if (!resolved) continue;
      bookletPage += 1;
      list.push({
        key: `booklet::${i}::${rawPath}`,
        src: resolved,
        title: `内页画册 ${bookletPage}`,
        subtitle: getPathBasename(rawPath),
        kind: 'booklet',
      });
    }

    return list;
  }, [
    opticalSnapshot,
    coverSrc,
    coverBroken,
  ]);

  const firstBookletGalleryIndex = useMemo(() => {
    const idx = galleryItems.findIndex((item) => item.kind === 'booklet');
    return idx >= 0 ? idx : 0;
  }, [galleryItems]);

  const allTracks = opticalSnapshot?.tracks ?? [];
  const allTrackNos = useMemo(
    () => allTracks.map((t) => t.trackNo),
    [allTracks],
  );

  const discTrackUniverseIds = useMemo<ReadonlySet<string>>(
    () => new Set(allTracks.map((t) => t.id)),
    [allTracks],
  );

  const filteredTracks = useMemo<OpticalTrack[]>(() => {
    const q = deferredTrackQuery.trim().toLowerCase();
    if (!q) return allTracks;
    return allTracks.filter((t) => {
      const noStr = String(t.trackNo).padStart(2, '0');
      return (
        t.title.toLowerCase().includes(q) ||
        t.artist.toLowerCase().includes(q) ||
        noStr.includes(q) ||
        (t.isrc && t.isrc.toLowerCase().includes(q)) ||
        t.format.toLowerCase().includes(q)
      );
    });
  }, [allTracks, deferredTrackQuery]);

  const trackSelection = useBatchSelection<OpticalTrack>({
    items: filteredTracks,
    getId: getOpticalTrackId,
    enabled: isDiscLoaded,
    universeIds: discTrackUniverseIds,
  });

  const {
    selectedSet,
    selectedCount,
    allVisibleSelected,
    someVisibleSelected,
    toggleItem,
    toggleAllVisible,
    invertVisible,
    clearSelection,
  } = trackSelection;

  // Reset transient overlays & selection whenever physical disc changes or ejects
  useEffect(() => {
    clearSelection();
    setTrackQuery('');
    setCoverManagerOpen(false);
    setMetaEditorOpen(false);
    setLightboxState({ open: false, initialIndex: 0 });
  }, [activeDiscId, clearSelection]);

  // Selected track numbers always sorted in ascending disc track order
  const selectedTrackNos = useMemo<number[]>(() => {
    if (selectedSet.size === 0) return [];
    return allTracks
      .filter((t) => selectedSet.has(t.id))
      .map((t) => t.trackNo);
  }, [allTracks, selectedSet]);

  const selectedSummaryText = useMemo(() => {
    if (selectedSet.size === 0) return '';
    let totalSecs = 0;
    let totalSectorBytes = 0;
    for (let i = 0; i < allTracks.length; i += 1) {
      const t = allTracks[i];
      if (selectedSet.has(t.id)) {
        totalSecs += t.durationSecs || 0;
        if (t.sectorCount > 0) {
          totalSectorBytes += t.sectorCount * 2352;
        }
      }
    }
    if (totalSectorBytes > 0) {
      return `${formatDuration(totalSecs)} · ${formatBytes(totalSectorBytes)}`;
    }
    return `总时长 ${formatDuration(totalSecs)}`;
  }, [allTracks, selectedSet]);

  // Handlers
  const handleRefresh = useCallback(
    async (forceReprobe = true) => {
      if (refreshing) return;
      setRefreshing(true);
      try {
        await refreshOpticalStatus(forceReprobe);
      } finally {
        setRefreshing(false);
      }
    },
    [refreshing, refreshOpticalStatus],
  );

  const handleSelectDrive = useCallback(
    async (driveLetter: string) => {
      setDriveMenuOpen(false);
      if (
        activeDriveLetter &&
        driveLetter.toUpperCase() === activeDriveLetter.toUpperCase()
      ) {
        return;
      }
      await selectOpticalDrive(driveLetter);
    },
    [activeDriveLetter, selectOpticalDrive],
  );

  const handleEject = useCallback(async () => {
    if (!hasDrive || ejecting) return;
    setEjecting(true);
    try {
      await ejectOpticalDisc();
    } finally {
      setEjecting(false);
    }
  }, [hasDrive, ejecting, ejectOpticalDisc]);

  const handleRefreshCoverOnline = useCallback(async () => {
    if (refreshingCover || !isDiscLoaded) return;
    setRefreshingCover(true);
    try {
      await refreshOpticalCoverOnline();
    } finally {
      setRefreshingCover(false);
    }
  }, [refreshingCover, isDiscLoaded, refreshOpticalCoverOnline]);

  const handlePlayWholeDisc = useCallback(() => {
    if (allTracks.length === 0) return;
    void playOpticalDisc();
  }, [allTracks.length, playOpticalDisc]);

  const handlePlayFromTrack = useCallback(
    (trackNo: number) => {
      void playOpticalDisc(trackNo);
    },
    [playOpticalDisc],
  );

  const handleTogglePlayCurrent = useCallback(() => {
    void togglePlay();
  }, [togglePlay]);

  const handlePlayNextSingle = useCallback(
    (trackNo: number) => {
      void playOpticalTracks([trackNo], 'next');
    },
    [playOpticalTracks],
  );

  const handleAppendSingle = useCallback(
    (trackNo: number) => {
      void playOpticalTracks([trackNo], 'append');
    },
    [playOpticalTracks],
  );

  const handleRipSingle = useCallback(
    (trackNo: number) => {
      openOpticalRipModal([trackNo]);
    },
    [openOpticalRipModal],
  );

  const handleToggleSelectRow = useCallback(
    (track: OpticalTrack, index: number, shiftKey: boolean) => {
      toggleItem(track.id, index, shiftKey);
    },
    [toggleItem],
  );

  const batchActions = useMemo<BatchActionItem[]>(
    () => [
      {
        key: 'playSelected',
        label: `播放所选 (${selectedCount})`,
        icon: Play,
        tone: 'primary',
        disabled: selectedTrackNos.length === 0,
        onClick: () => {
          void playOpticalTracks(selectedTrackNos, 'replace');
        },
      },
      {
        key: 'playNextSelected',
        label: '下一首连播',
        icon: ListStart,
        disabled: selectedTrackNos.length === 0,
        onClick: () => {
          void playOpticalTracks(selectedTrackNos, 'next');
        },
      },
      {
        key: 'appendSelected',
        label: '加入队尾',
        icon: ListEnd,
        disabled: selectedTrackNos.length === 0,
        onClick: () => {
          void playOpticalTracks(selectedTrackNos, 'append');
        },
      },
      {
        key: 'ripSelected',
        label: '抓轨所选曲目',
        icon: HardDriveDownload,
        disabled: selectedTrackNos.length === 0,
        onClick: () => {
          openOpticalRipModal(selectedTrackNos);
        },
      },
    ],
    [selectedCount, selectedTrackNos, playOpticalTracks, openOpticalRipModal],
  );

  const coverManagerTarget = useMemo<CoverManagerTarget | null>(() => {
    if (!coverManagerOpen || !opticalSnapshot || !opticalSnapshot.discId) {
      return null;
    }
    const discId = opticalSnapshot.discId;
    return {
      kind: 'optical',
      discId,
      album: {
        id: discId,
        title: opticalSnapshot.albumTitle || 'Audio CD',
        artist: opticalSnapshot.artist || '',
        coverPath: opticalSnapshot.coverPath ?? null,
        coverUpdatedAt: opticalSnapshot.coverUpdatedAt,
      },
    };
  }, [coverManagerOpen, opticalSnapshot]);

  const isBusyProbing =
    Boolean(opticalLoading) || refreshing || mediaState === 'loading';
  const activeDriveHasMedia = Boolean(
    activeDriveInfo?.mediaPresent || isDiscLoaded,
  );

  return (
    <div className="min-h-full flex flex-col bg-[#0C0D10] text-[#ECEEF2]">
      {/* 1. Top Studio Hardware Header */}
      <header className="sticky top-0 z-20 bg-[#0C0D10] border-b border-white/[0.07] px-6 py-4">
        <div className="flex flex-wrap items-center justify-between gap-3.5">
          {/* Left: Title + Active Drive Selector Dropdown */}
          <div className="flex items-center gap-3 flex-wrap min-w-0">
            <div
              className={`w-8 h-8 rounded-lg flex items-center justify-center border shrink-0 transition-colors ${
                isDiscLoaded
                  ? 'bg-[#D4A853]/14 border-[#D4A853]/35 text-[#D4A853]'
                  : hasDrive
                    ? 'bg-emerald-500/10 border-emerald-500/25 text-emerald-400'
                    : 'bg-white/[0.04] border-white/[0.08] text-[#9BA1AE]'
              }`}
            >
              <Disc3
                className={`w-4 h-4 ${
                  mediaState === 'loading' ? 'animate-spin' : ''
                }`}
              />
            </div>

            <h2 className="text-[18px] font-semibold text-[#ECEEF2] tracking-tight whitespace-nowrap">
              光驱转盘
            </h2>

            {hasDrive ? (
              <div ref={driveDropdownRef} className="relative">
                <button
                  type="button"
                  onClick={() => setDriveMenuOpen((open) => !open)}
                  aria-haspopup="listbox"
                  aria-expanded={driveMenuOpen}
                  title="切换或查看当前连接的物理光驱硬件"
                  className="h-8 px-3 rounded-lg bg-[#121419] hover:bg-[#161920] border border-white/[0.08] hover:border-white/[0.14] inline-flex items-center gap-2 text-[12px] text-[#ECEEF2] transition-colors max-w-[340px]"
                >
                  <span
                    className={`w-2 h-2 rounded-full shrink-0 ${
                      activeDriveHasMedia
                        ? 'bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.5)]'
                        : 'bg-[#636978]'
                    }`}
                  />
                  <span
                    title={activeDriveFriendlyName}
                    className="font-mono text-[12px] truncate"
                  >
                    {activeDriveFriendlyName}
                  </span>
                  {activeDriveInfo?.revision && (
                    <span className="hidden sm:inline-block font-mono text-[11px] tabular-nums text-[#6E7482] shrink-0">
                      FW {activeDriveInfo.revision}
                    </span>
                  )}
                  <ChevronDown
                    className={`w-3.5 h-3.5 text-[#9BA1AE] shrink-0 transition-transform ${
                      driveMenuOpen ? 'rotate-180' : ''
                    }`}
                  />
                </button>

                {driveMenuOpen && (
                  <div
                    role="listbox"
                    aria-label="已连接光驱列表"
                    className="absolute left-0 mt-1.5 w-[340px] max-w-[calc(100vw-3rem)] rounded-xl bg-[#121419] border border-white/[0.1] shadow-2xl py-1.5 z-30"
                  >
                    <div className="px-3 py-1.5 border-b border-white/[0.06] flex items-center justify-between text-[11px] text-[#636978]">
                      <span>已连接光驱</span>
                      <span className="font-mono tabular-nums">
                        {drives.length} 台设备
                      </span>
                    </div>
                    {drives.map((drv) => {
                      const isCurrentDrive =
                        drv.driveLetter.toUpperCase() ===
                        (activeDriveLetter || '').toUpperCase();
                      const drvLabel = formatDriveLabel(drv, drv.driveLetter);
                      return (
                        <button
                          key={drv.driveLetter}
                          type="button"
                          role="option"
                          aria-selected={isCurrentDrive}
                          onClick={() => void handleSelectDrive(drv.driveLetter)}
                          className={`w-full px-3 py-2.5 flex items-center justify-between gap-2.5 text-left transition-colors ${
                            isCurrentDrive
                              ? 'bg-[#D4A853]/[0.1] text-[#ECEEF2]'
                              : 'hover:bg-white/[0.04] text-[#9BA1AE] hover:text-[#ECEEF2]'
                          }`}
                        >
                          <div className="flex items-center gap-2.5 min-w-0">
                            <span
                              className={`w-2 h-2 rounded-full shrink-0 ${
                                drv.mediaPresent
                                  ? 'bg-emerald-400'
                                  : 'bg-[#636978]'
                              }`}
                            />
                            <div className="min-w-0">
                              <p
                                title={drvLabel}
                                className="text-[12px] font-mono font-medium truncate text-[#ECEEF2]"
                              >
                                {drvLabel}
                              </p>
                              <p className="text-[11px] tabular-nums text-[#636978] truncate">
                                {drv.mediaPresent ? '有碟就绪' : '碟仓空闲'}
                                {drv.revision ? ` · 固件 ${drv.revision}` : ''}
                              </p>
                            </div>
                          </div>
                          {isCurrentDrive && (
                            <Check className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                          )}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            ) : (
              <span className="px-2.5 py-1 rounded-md text-[11px] font-medium bg-white/[0.04] text-[#636978] border border-white/[0.07]">
                未检测到光驱硬件
              </span>
            )}
          </div>

          {/* Right Toolbar: [刷新识别] [无损抓轨入库 / Live Rip Pill] [弹出碟片] */}
          <div className="flex items-center gap-2 flex-wrap">
            <button
              type="button"
              disabled={isBusyProbing}
              onClick={() => void handleRefresh(true)}
              className="h-8 px-3 rounded-lg bg-[#121419] hover:bg-[#161920] text-[#ECEEF2] border border-white/[0.08] hover:border-white/[0.14] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 text-[#9BA1AE] ${
                  isBusyProbing ? 'animate-spin text-[#D4A853]' : ''
                }`}
              />
              <span>刷新识别</span>
            </button>

            {opticalRipProgress?.running ? (
              <button
                type="button"
                onClick={() => openOpticalRipModal(null)}
                title="点击查看实时双读扇区 CRC 抓轨进度或停止任务"
                className="h-8 px-3 rounded-lg bg-[#D4A853]/16 hover:bg-[#D4A853]/24 text-[#D4A853] border border-[#D4A853]/40 text-[12px] font-medium inline-flex items-center gap-2 tabular-nums transition-colors"
              >
                <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                <span className="font-mono font-semibold tabular-nums">
                  抓轨中 {Math.round(opticalRipProgress.progress)}%
                </span>
                {opticalRipProgress.tracksTotal > 0 && (
                  <span className="font-mono text-[11px] tabular-nums text-[#ECEEF2]/85">
                    {opticalRipProgress.tracksDone}/{opticalRipProgress.tracksTotal}
                  </span>
                )}
                {opticalRipProgress.speedMultiplier > 0 && (
                  <span className="font-mono text-[11px] tabular-nums text-[#ECEEF2]/80">
                    · {opticalRipProgress.speedMultiplier.toFixed(1)}x
                  </span>
                )}
              </button>
            ) : (
              <button
                type="button"
                disabled={!isDiscLoaded}
                onClick={() => openOpticalRipModal(null)}
                className="h-8 px-3 rounded-lg bg-[#121419] hover:bg-[#161920] text-[#ECEEF2] border border-white/[0.08] hover:border-[#D4A853]/40 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:pointer-events-none"
              >
                <HardDriveDownload className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>抓轨入库</span>
              </button>
            )}

            <button
              type="button"
              disabled={!hasDrive || ejecting}
              onClick={() => void handleEject()}
              className="h-8 px-3 rounded-lg bg-[#121419] hover:bg-[#161920] text-[#ECEEF2] border border-white/[0.08] hover:border-white/[0.14] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-40 disabled:pointer-events-none"
            >
              {ejecting ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
              ) : (
                <ArrowUpFromLine className="w-3.5 h-3.5 text-[#9BA1AE]" />
              )}
              <span>弹出碟片</span>
            </button>
          </div>
        </div>

        {/* Live Background Rip Telemetry Strip */}
        {opticalRipProgress?.running && (
          <div
            onClick={() => openOpticalRipModal(null)}
            role="button"
            tabIndex={0}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                openOpticalRipModal(null);
              }
            }}
            className="mt-3 rounded-xl bg-[#121419] hover:bg-[#161920] border border-[#D4A853]/30 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3 cursor-pointer transition-colors"
          >
            <div className="flex items-center gap-2.5 min-w-0">
              <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
              <span
                title={`正在无损抓轨：${opticalRipProgress.currentTrackNo > 0 ? `#${String(opticalRipProgress.currentTrackNo).padStart(2, '0')} ` : ''}${opticalRipProgress.currentTrackTitle || opticalRipProgress.message || '读取扇区中'}`}
                className="text-[12px] font-medium tabular-nums text-[#ECEEF2] truncate"
              >
                正在无损抓轨：
                {opticalRipProgress.currentTrackNo > 0
                  ? `#${String(opticalRipProgress.currentTrackNo).padStart(2, '0')} `
                  : ''}
                {opticalRipProgress.currentTrackTitle ||
                  opticalRipProgress.message ||
                  '读取扇区中'}
              </span>
            </div>

            <div className="flex items-center gap-3 text-[12px] font-mono tabular-nums shrink-0">
              {opticalRipProgress.verifiedSectors > 0 && (
                <span className="text-[#9BA1AE]">
                  已校验 {opticalRipProgress.verifiedSectors.toLocaleString()} 扇区
                </span>
              )}
              <span
                className={
                  opticalRipProgress.retriedSectors > 0
                    ? 'text-amber-300'
                    : 'text-emerald-300'
                }
              >
                {opticalRipProgress.retriedSectors > 0
                  ? `重读修正 ${opticalRipProgress.retriedSectors} 扇区`
                  : '0 误码重试'}
              </span>
              <span className="text-[#D4A853] font-semibold">
                {opticalRipProgress.progress.toFixed(1)}%
              </span>
            </div>
          </div>
        )}
      </header>

      {/* 2. Body Content by Optical Media State */}
      <div
        className={`flex-1 flex flex-col px-6 pt-6 ${
          selectedCount > 0 || abCompareActive ? 'pb-36' : 'pb-24'
        }`}
      >
        {/* STATE: noDrive */}
        {mediaState === 'noDrive' && (
          <div className="flex-1 flex items-center justify-center py-12">
            <div className="w-full max-w-[420px] rounded-xl bg-[#121419] border border-white/[0.06] p-8 flex flex-col items-center text-center">
              <HardDrive className="w-8 h-8 text-[#6E7482] mb-3" />

              <h3 className="text-[15px] font-semibold text-[#ECEEF2]">未检测到光驱</h3>

              <p className="mt-1.5 text-[12px] text-[#9BA1AE]">
                接入 USB 或内置光驱后点击重新检测
              </p>

              <button
                type="button"
                disabled={isBusyProbing}
                onClick={() => void handleRefresh(true)}
                className="mt-5 h-9 px-4 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-semibold inline-flex items-center gap-2 transition-colors disabled:opacity-50"
              >
                <RefreshCw
                  className={`w-3.5 h-3.5 ${isBusyProbing ? 'animate-spin' : ''}`}
                />
                <span>重新检测</span>
              </button>
            </div>
          </div>
        )}

        {/* STATE: empty */}
        {mediaState === 'empty' && (
          <div className="flex-1 flex items-center justify-center py-12">
            <div className="w-full max-w-[420px] rounded-xl bg-[#121419] border border-white/[0.06] p-8 flex flex-col items-center text-center">
              <Disc3 className="w-8 h-8 text-[#6E7482] mb-3" />

              <p className="text-[12px] font-mono text-[#6E7482] mb-2">
                {activeDriveFriendlyName}
              </p>

              <h3 className="text-[15px] font-semibold text-[#ECEEF2]">未检测到光盘</h3>

              <p className="mt-1.5 text-[12px] text-[#9BA1AE]">
                放入 CD 或数据光盘后将自动识别
              </p>

              <div className="mt-5 flex items-center justify-center gap-2.5 flex-wrap">
                <button
                  type="button"
                  disabled={isBusyProbing}
                  onClick={() => void handleRefresh(true)}
                  className="h-9 px-4 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 ${
                      isBusyProbing ? 'animate-spin' : ''
                    }`}
                  />
                  <span>重新检测</span>
                </button>

                <button
                  type="button"
                  disabled={!hasDrive || ejecting}
                  onClick={() => void handleEject()}
                  className="h-9 px-4 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  {ejecting ? (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  ) : (
                    <ArrowUpFromLine className="w-3.5 h-3.5 text-[#9BA1AE]" />
                  )}
                  <span>弹出仓门</span>
                </button>
              </div>
            </div>
          </div>
        )}

        {/* STATE: loading */}
        {mediaState === 'loading' && (
          <div className="space-y-5">
            <div className="rounded-xl bg-[#121419] border border-white/[0.06] p-6">
              <div className="flex flex-col md:flex-row items-start md:items-center gap-6">
                <div className="w-56 h-56 shrink-0 rounded-xl bg-[#0C0D10] border border-white/[0.08] flex flex-col items-center justify-center gap-3 animate-pulse">
                  <Disc3 className="w-10 h-10 text-[#D4A853] animate-spin" />
                  <span className="text-[12px] text-[#9BA1AE]">
                    正在读取光盘...
                  </span>
                </div>

                <div className="flex-1 min-w-0 space-y-3 w-full">
                  <div className="inline-flex items-center gap-2 text-[#D4A853] text-[13px] font-medium">
                    <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                    <span>正在读取曲目表与碟片信息</span>
                  </div>

                  <p className="text-[12px] font-mono text-[#6E7482]">
                    {activeDriveFriendlyName}
                  </p>

                  <div className="space-y-2.5 pt-1">
                    <div className="h-6 w-2/3 max-w-[360px] rounded-md bg-[#161920] animate-pulse" />
                    <div className="h-4 w-1/3 max-w-[200px] rounded-md bg-[#161920] animate-pulse" />
                    <div className="flex items-center gap-2 pt-2">
                      <div className="h-8 w-32 rounded-lg bg-[#161920] animate-pulse" />
                      <div className="h-8 w-28 rounded-lg bg-[#161920] animate-pulse" />
                    </div>
                  </div>
                </div>
              </div>
            </div>

            {/* Tracklist Skeleton */}
            <div className="rounded-xl bg-[#121419] border border-white/[0.06] overflow-hidden">
              <div className="px-4 py-3 border-b border-white/[0.06] flex items-center justify-between">
                <div className="h-4 w-32 rounded bg-white/[0.06] animate-pulse" />
                <div className="h-4 w-24 rounded bg-white/[0.05] animate-pulse" />
              </div>
              <div className="divide-y divide-white/[0.05]">
                {[0, 1, 2, 3, 4, 5].map((row) => (
                  <div
                    key={row}
                    className="px-4 py-3 flex items-center justify-between gap-4"
                  >
                    <div className="flex items-center gap-3 flex-1 min-w-0">
                      <div className="w-4 h-4 rounded bg-[#161920] animate-pulse shrink-0" />
                      <div className="w-7 h-4 rounded bg-[#161920] animate-pulse shrink-0" />
                      <div className="h-4 w-56 max-w-full rounded bg-[#161920] animate-pulse" />
                    </div>
                    <div className="hidden sm:block h-4 w-32 rounded bg-[#161920] animate-pulse" />
                    <div className="h-4 w-12 rounded bg-[#161920] animate-pulse" />
                  </div>
                ))}
              </div>
            </div>
          </div>
        )}

        {/* STATE: error */}
        {mediaState === 'error' && (
          <div className="flex-1 flex items-center justify-center py-12">
            <div className="w-full max-w-[480px] rounded-xl bg-[#121419] border border-rose-500/25 p-6">
              <div className="flex items-start gap-3.5">
                <AlertCircle className="w-5 h-5 text-rose-400 shrink-0 mt-0.5" />

                <div className="min-w-0 flex-1">
                  <div className="flex items-baseline gap-2.5 flex-wrap">
                    <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                      无法读取光盘
                    </h3>
                    {hasDrive && (
                      <span className="text-[12px] font-mono text-[#6E7482]">
                        {activeDriveFriendlyName}
                      </span>
                    )}
                  </div>

                  <p className="mt-1.5 text-[12px] text-[#9BA1AE]">
                    请检查盘面是否洁净完好，或弹出后重新放入
                  </p>

                  {opticalSnapshot?.errorMessage && (
                    <div className="mt-3 rounded-lg bg-[#0C0D10] border border-white/[0.07] px-3 py-2 font-mono text-[12px] text-rose-200/90 break-words">
                      {opticalSnapshot.errorMessage}
                    </div>
                  )}

                  <div className="mt-5 flex items-center gap-2.5 flex-wrap">
                    <button
                      type="button"
                      disabled={isBusyProbing}
                      onClick={() => void handleRefresh(true)}
                      className="h-9 px-4 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-semibold inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                    >
                      <RefreshCw
                        className={`w-3.5 h-3.5 ${
                          isBusyProbing ? 'animate-spin' : ''
                        }`}
                      />
                      <span>重试读取</span>
                    </button>

                    <button
                      type="button"
                      disabled={!hasDrive || ejecting}
                      onClick={() => void handleEject()}
                      className="h-9 px-4 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                    >
                      {ejecting ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                      ) : (
                        <ArrowUpFromLine className="w-3.5 h-3.5 text-[#9BA1AE]" />
                      )}
                      <span>弹出碟片</span>
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </div>
        )}

        {/* 3 & 4. LOADED DISC HERO SHOWCASE + MULTI-SELECT TRACKLIST */}
        {isDiscLoaded && opticalSnapshot && (
          <div className="space-y-5">
            {(() => {
              const discTypeLabel = resolveDiscTypeLabel(opticalSnapshot);
              const metaSourceBadge = resolveMetadataSourceBadge(
                opticalSnapshot.metadataSource,
                mediaState === 'dataDisc',
              );
              const formatBadgeText =
                (opticalSnapshot.formatBadge || '').trim() ||
                (isAudioCd
                  ? 'CD-DA · 16bit / 44.1kHz · 1411 kbps'
                  : 'Hi-Res Lossless');
              const trackTotal =
                opticalSnapshot.trackCount || opticalSnapshot.tracks.length;
              const bookletCount = opticalSnapshot.bookletImages?.length ?? 0;
              const ramCachedCount = allTracks.reduce(
                (acc, t) => acc + (t.ramCached ? 1 : 0),
                0,
              );
              const hasGenericTracks =
                allTracks.length > 0 &&
                allTracks.filter((t) =>
                  /^track\s*0*\d+$/i.test((t.title || '').trim()),
                ).length *
                  2 >=
                  allTracks.length;

              return (
                <section className="rounded-xl bg-[#121419] border border-white/[0.06] p-6">
                  <div className="flex flex-col md:flex-row items-start gap-6">
                    {/* Large 224x224 (w-56 h-56) Cover Art Frame */}
                    <div className="w-56 h-56 shrink-0 rounded-xl border border-white/[0.08] shadow-2xl bg-[#0C0D10] relative overflow-hidden group">
                      {hasValidCover && coverSrc ? (
                        <img
                          src={coverSrc}
                          alt={opticalSnapshot.albumTitle || '光盘封面'}
                          onError={() => setCoverBroken(true)}
                          className="w-full h-full object-cover transition-transform duration-300 group-hover:scale-[1.015]"
                        />
                      ) : opticalSnapshot.coverLoading ? (
                        <div className="w-full h-full flex flex-col items-center justify-center gap-2.5 px-4 text-center animate-pulse bg-[#0F1116]">
                          <Loader2 className="w-5 h-5 text-[#D4A853] animate-spin" />
                          <p className="text-[12px] font-medium text-[#ECEEF2]">
                            正在匹配封面...
                          </p>
                        </div>
                      ) : (
                        <div className="w-full h-full flex flex-col items-center justify-center gap-2 px-4 text-center bg-[#0C0D10]">
                          <DiscAlbum className="w-12 h-12 text-[#636978] opacity-55" />
                          <span className="text-[12px] font-medium text-[#9BA1AE]">
                            暂无封面
                          </span>
                          <span className="text-[11px] text-[#6E7482]">
                            悬停可搜索或更换封面
                          </span>
                        </div>
                      )}

                      {/* Subtle top-right live cover refresh indicator when cover already displayed */}
                      {hasValidCover &&
                        (opticalSnapshot.coverLoading || refreshingCover) && (
                          <div className="absolute top-2.5 right-2.5 px-2 py-0.5 rounded-md bg-[#0C0D10]/90 border border-[#D4A853]/35 text-[11px] text-[#D4A853] inline-flex items-center gap-1.5 pointer-events-none">
                            <Loader2 className="w-3 h-3 animate-spin" />
                            <span>匹配中</span>
                          </div>
                        )}

                      {/* Booklet count indicator on bottom-left when not hovered */}
                      {bookletCount > 0 && (
                        <div className="absolute bottom-2.5 left-2.5 px-2 py-0.5 rounded-md bg-[#0C0D10]/90 border border-white/[0.12] text-[11px] font-mono tabular-nums text-[#ECEEF2] inline-flex items-center gap-1 group-hover:opacity-0 transition-opacity pointer-events-none">
                          <BookOpen className="w-3 h-3 text-[#D4A853]" />
                          <span>画册 {bookletCount} 页</span>
                        </div>
                      )}

                      {/* Hover Overlay Actions on Large Cover */}
                      <div className="absolute inset-0 bg-[#0C0D10]/88 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity p-3.5 flex flex-col justify-end gap-2">
                        {galleryItems.length > 0 && (
                          <button
                            type="button"
                            onClick={() =>
                              setLightboxState({ open: true, initialIndex: 0 })
                            }
                            className="w-full h-8 px-2.5 rounded-lg bg-white/[0.08] hover:bg-white/[0.15] text-[#ECEEF2] border border-white/[0.12] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors"
                          >
                            <Expand className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                            <span className="tabular-nums">
                              {bookletCount > 0
                                ? `查看封面与画册 (${galleryItems.length})`
                                : '查看原图'}
                            </span>
                          </button>
                        )}

                        <button
                          type="button"
                          disabled={!opticalSnapshot.discId}
                          onClick={() => setCoverManagerOpen(true)}
                          className="w-full h-8 px-2.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          <ImagePlus className="w-3.5 h-3.5" />
                          <span>搜索或更换封面</span>
                        </button>

                        <button
                          type="button"
                          disabled={
                            refreshingCover || opticalSnapshot.coverLoading
                          }
                          onClick={() => void handleRefreshCoverOnline()}
                          className="w-full h-8 px-2.5 rounded-lg bg-[#161920]/95 hover:bg-white/[0.1] text-[#ECEEF2] border border-white/[0.1] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          <RefreshCw
                            className={`w-3.5 h-3.5 text-[#9BA1AE] ${
                              refreshingCover || opticalSnapshot.coverLoading
                                ? 'animate-spin text-[#D4A853]'
                                : ''
                            }`}
                          />
                          <span>重匹配封面与曲目</span>
                        </button>
                      </div>
                    </div>

                    {/* Disc Specs & Primary Actions */}
                    <div className="flex-1 min-w-0 flex flex-col justify-between gap-4">
                      <div className="space-y-3">
                        {/* At most 1 subtle disc-type tag + clean mono text separated by · */}
                        <div className="flex items-center gap-2 flex-wrap text-[12px]">
                          <span className="px-2 py-0.5 rounded text-[11px] font-medium bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/25">
                            {discTypeLabel}
                          </span>

                          <span className="font-mono tabular-nums text-[#9BA1AE]">
                            {formatBadgeText}
                          </span>

                          {opticalSnapshot.hasCdText && (
                            <>
                              <span className="text-[#6E7482]">·</span>
                              <span className="font-mono text-[#9BA1AE]">CD-TEXT</span>
                            </>
                          )}

                          <span className="text-[#6E7482]">·</span>
                          <span className="text-[#9BA1AE]">{metaSourceBadge.label}</span>

                          {opticalSnapshot.discId && (
                            <>
                              <span className="text-[#6E7482]">·</span>
                              <span
                                title={
                                  opticalSnapshot.freedbId
                                    ? `MusicBrainz DiscID: ${opticalSnapshot.discId} · FreeDB ID: ${opticalSnapshot.freedbId}`
                                    : `DiscID: ${opticalSnapshot.discId}`
                                }
                                className="font-mono tabular-nums text-[#6E7482] max-w-[240px] truncate"
                              >
                                DiscID {opticalSnapshot.discId}
                              </span>
                            </>
                          )}
                        </div>

                        {/* Title & Artist */}
                        <div className="space-y-1 min-w-0">
                          <h1
                            title={
                              opticalSnapshot.albumTitle ||
                              (isAudioCd ? 'Audio CD' : 'Hi-Res 数据光盘')
                            }
                            className="text-[20px] font-semibold text-[#ECEEF2] tracking-tight leading-snug break-words"
                          >
                            {opticalSnapshot.albumTitle ||
                              (isAudioCd ? 'Audio CD' : 'Hi-Res 数据光盘')}
                          </h1>
                          <p
                            title={opticalSnapshot.artist || '未知艺人'}
                            className="text-[15px] font-medium text-[#D4A853] break-words"
                          >
                            {opticalSnapshot.artist || '未知艺人'}
                          </p>
                        </div>

                        {/* Release Year, Label, Catalog No, Track Count, Total Duration, Raw Size */}
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 pt-0.5 text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                          {opticalSnapshot.year && (
                            <>
                              <span>{opticalSnapshot.year}</span>
                              <span className="text-[#6E7482]">·</span>
                            </>
                          )}

                          {opticalSnapshot.label && (
                            <>
                              <span className="font-sans">{opticalSnapshot.label}</span>
                              <span className="text-[#6E7482]">·</span>
                            </>
                          )}

                          {opticalSnapshot.catalogNo && (
                            <>
                              <span>{opticalSnapshot.catalogNo}</span>
                              <span className="text-[#6E7482]">·</span>
                            </>
                          )}

                          <span>{trackTotal} 首</span>
                          <span className="text-[#6E7482]">·</span>
                          <span>{formatDuration(opticalSnapshot.totalDurationSecs)}</span>
                          <span className="text-[#6E7482]">·</span>
                          <span>{formatBytes(opticalSnapshot.totalBytes)}</span>

                          {ramCachedCount > 0 && (
                            <>
                              <span className="text-[#6E7482]">·</span>
                              <span className="text-emerald-300/90">
                                已缓存 {ramCachedCount} 轨至内存
                              </span>
                            </>
                          )}
                        </div>
                      </div>

                      {/* Primary Action Row */}
                      <div className="pt-2 flex flex-wrap items-center gap-2.5">
                        <button
                          type="button"
                          disabled={allTracks.length === 0}
                          onClick={handlePlayWholeDisc}
                          className="h-9 px-4 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-semibold inline-flex items-center gap-2 shadow-sm transition-colors disabled:opacity-45"
                        >
                          <Play className="w-3.5 h-3.5 fill-current" />
                          <span>整碟播放</span>
                        </button>

                        <button
                          type="button"
                          disabled={allTrackNos.length === 0}
                          onClick={() =>
                            void playOpticalTracks(allTrackNos, 'append')
                          }
                          className="h-9 px-3.5 rounded-lg bg-[#161920] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          <ListPlus className="w-3.5 h-3.5 text-[#D4A853]" />
                          <span>全部追加队列</span>
                        </button>

                        <button
                          type="button"
                          disabled={allTracks.length === 0}
                          onClick={() => openOpticalRipModal(null)}
                          className="h-9 px-3.5 rounded-lg bg-[#161920] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] hover:border-[#D4A853]/35 text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          {isRipRunning ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                          ) : (
                            <HardDriveDownload className="w-3.5 h-3.5 text-[#D4A853]" />
                          )}
                          <span className="tabular-nums">
                            {opticalRipProgress?.running
                              ? `抓轨进度 (${Math.round(opticalRipProgress.progress)}%)`
                              : '抓轨入库'}
                          </span>
                        </button>

                        <button
                          type="button"
                          disabled={
                            refreshingCover || opticalSnapshot.coverLoading
                          }
                          onClick={() => void handleRefreshCoverOnline()}
                          title="在线重新匹配曲目信息与专辑封面"
                          className={`h-9 px-3.5 rounded-lg text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45 ${
                            hasGenericTracks
                              ? 'bg-[#D4A853]/14 hover:bg-[#D4A853]/22 text-[#D4A853] border border-[#D4A853]/40'
                              : 'bg-[#161920] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08]'
                          }`}
                        >
                          <RefreshCw
                            className={`w-3.5 h-3.5 ${
                              refreshingCover || opticalSnapshot.coverLoading
                                ? 'animate-spin text-[#D4A853]'
                                : hasGenericTracks
                                  ? 'text-[#D4A853]'
                                  : 'text-[#9BA1AE]'
                            }`}
                          />
                          <span>
                            {refreshingCover || opticalSnapshot.coverLoading
                              ? '匹配中...'
                              : '重匹配封面与曲目'}
                          </span>
                        </button>

                        <button
                          type="button"
                          disabled={!opticalSnapshot.discId}
                          onClick={() => setMetaEditorOpen(true)}
                          className="h-9 px-3.5 rounded-lg bg-[#161920] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-45"
                        >
                          <PencilLine className="w-3.5 h-3.5 text-[#9BA1AE]" />
                          <span>编辑碟片信息</span>
                        </button>

                        {bookletCount > 0 && (
                          <button
                            type="button"
                            onClick={() =>
                              setLightboxState({
                                open: true,
                                initialIndex: firstBookletGalleryIndex,
                              })
                            }
                            className="h-9 px-3.5 rounded-lg bg-[#161920] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.08] text-[13px] font-medium inline-flex items-center gap-1.5 tabular-nums transition-colors"
                          >
                            <BookOpen className="w-3.5 h-3.5 text-[#D4A853]" />
                            <span>内页画册 ({bookletCount})</span>
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                </section>
              );
            })()}

            {/* 4. Interactive Multi-Select Tracklist */}
            <section className="rounded-xl bg-[#121419] border border-white/[0.06] overflow-hidden">
              {/* Tracklist Toolbar */}
              <div className="px-4 py-3 border-b border-white/[0.06] flex flex-wrap items-center justify-between gap-3">
                <div className="flex items-baseline gap-2.5">
                  <h3 className="text-[15px] font-semibold text-[#ECEEF2]">
                    音轨列表
                  </h3>
                  <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
                    {filteredTracks.length === allTracks.length
                      ? `${allTracks.length} 首`
                      : `${filteredTracks.length} / ${allTracks.length} 首`}
                  </span>
                </div>

                {allTracks.length > 0 && (
                  <div className="relative w-full sm:w-[240px]">
                    <Search className="w-3.5 h-3.5 text-[#636978] absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
                    <input
                      type="text"
                      data-page-search-input="true"
                      value={trackQuery}
                      onChange={(e) => setTrackQuery(e.target.value)}
                      placeholder="筛选曲目 / 艺人 / ISRC..."
                      className="w-full h-8 pl-8 pr-7 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
                    />
                    {trackQuery && (
                      <button
                        type="button"
                        onClick={() => setTrackQuery('')}
                        aria-label="清空曲目筛选"
                        className="absolute right-2 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                      >
                        <X className="w-3.5 h-3.5" />
                      </button>
                    )}
                  </div>
                )}
              </div>

              {filteredTracks.length === 0 ? (
                <div className="py-14 px-6 text-center space-y-2">
                  <p className="text-[13px] font-medium text-[#ECEEF2]">
                    {allTracks.length === 0
                      ? '未检出可播放音轨'
                      : '没有匹配的音轨'}
                  </p>
                  {trackQuery && (
                    <button
                      type="button"
                      onClick={() => setTrackQuery('')}
                      className="text-[12px] text-[#D4A853] hover:text-[#DFB968]"
                    >
                      清除筛选条件
                    </button>
                  )}
                </div>
              ) : (
                <div className="overflow-x-auto">
                  <table className="w-full border-collapse text-left">
                    <thead>
                      <tr className="border-b border-white/[0.06] bg-[#0F1116] text-[11px] font-medium text-[#636978] select-none">
                        <th className="py-2.5 pl-4 pr-1.5 w-10 align-middle">
                          <button
                            type="button"
                            role="checkbox"
                            aria-checked={
                              allVisibleSelected
                                ? true
                                : someVisibleSelected
                                  ? 'mixed'
                                  : false
                            }
                            aria-label={
                              allVisibleSelected
                                ? '取消全选音轨'
                                : '全选当前可见音轨'
                            }
                            onClick={toggleAllVisible}
                            className={`w-4 h-4 rounded-[4px] border flex items-center justify-center transition-colors ${
                              allVisibleSelected
                                ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                                : someVisibleSelected
                                  ? 'bg-[#D4A853]/25 border-[#D4A853] text-[#D4A853]'
                                  : 'bg-[#0C0D10] border-white/[0.16] hover:border-[#D4A853]/70 text-transparent'
                            }`}
                          >
                            {allVisibleSelected ? (
                              <Check className="w-2.5 h-2.5 stroke-[3]" />
                            ) : someVisibleSelected ? (
                              <Minus className="w-2.5 h-2.5 stroke-[3]" />
                            ) : null}
                          </button>
                        </th>
                        <th className="py-2.5 px-2.5 w-14 align-middle font-mono">
                          #
                        </th>
                        <th className="py-2.5 px-3 align-middle">曲目 / 艺人</th>
                        <th className="py-2.5 px-3 align-middle hidden lg:table-cell">
                          {isAudioCd ? '扇区区间' : '文件路径'}
                        </th>
                        <th className="py-2.5 px-3 align-middle hidden sm:table-cell">
                          音频规格
                        </th>
                        <th className="py-2.5 px-3 align-middle text-right">
                          时长
                        </th>
                        <th className="py-2.5 pl-2 pr-4 align-middle text-right w-[148px]">
                          操作
                        </th>
                      </tr>
                    </thead>

                    <tbody>
                      {filteredTracks.map((track, idx) => (
                        <OpticalTrackRow
                          key={track.id}
                          track={track}
                          index={idx}
                          isAudioCd={isAudioCd}
                          fallbackArtist={opticalSnapshot.artist}
                          isSelected={selectedSet.has(track.id)}
                          isCurrent={activeTrackId === track.id}
                          isPlaying={isPlaying}
                          onToggleSelect={handleToggleSelectRow}
                          onPlayTrack={handlePlayFromTrack}
                          onTogglePlayCurrent={handleTogglePlayCurrent}
                          onPlayNext={handlePlayNextSingle}
                          onAppendQueue={handleAppendSingle}
                          onRipSingle={handleRipSingle}
                        />
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>
          </div>
        )}
      </div>

      {/* Bottom-Docked BatchActionBar when selectedCount > 0 */}
      <BatchActionBar
        count={selectedCount}
        unitLabel="首音轨"
        summaryText={selectedSummaryText}
        allSelected={allVisibleSelected}
        onToggleSelectAll={toggleAllVisible}
        onInvertSelection={invertVisible}
        onClear={clearSelection}
        actions={batchActions}
      />

      {/* Mounted Modals & Lightbox */}
      <CoverManagerModal
        target={coverManagerTarget}
        onClose={() => setCoverManagerOpen(false)}
      />

      <OpticalRipModal />

      {metaEditorOpen && isDiscLoaded && opticalSnapshot && (
        <OpticalMetaEditorModal
          snapshot={opticalSnapshot}
          onClose={() => setMetaEditorOpen(false)}
          onSave={updateOpticalDiscMeta}
        />
      )}

      {lightboxState.open && galleryItems.length > 0 && (
        <OpticalArtworkLightbox
          items={galleryItems}
          initialIndex={lightboxState.initialIndex}
          albumTitle={opticalSnapshot?.albumTitle || '光盘封面与画册'}
          onClose={() => setLightboxState({ open: false, initialIndex: 0 })}
        />
      )}
    </div>
  );
};

export default OpticalPage;
