import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog';
import { openUrl } from '@tauri-apps/plugin-opener';
import {
  TAURI_EVENTS,
  type AbCompareState,
  type AlbumBookletAssets,
  type AlbumCoverUpdateResult,
  type AlbumDetail,
  type AlbumDrReport,
  type AlbumIntegrityReport,
  type AlbumPlayStat,
  type AppSettings,
  type AppUpdateCheckResult,
  type AppUpdateProgressEvent,
  type AudioDeviceInfo,
  type AuditionTrack,
  type AutoFetchCoversSummary,
  type BackupRestoreSummary,
  type BaiduAuthStatus,
  type BaiduConfig,
  type BaiduOAuthStartResult,
  type BaiduSharePreview,
  type BatchCoverRematchRequest,
  type BatchCoverRematchSummary,
  type BatchDeleteSummary,
  type BatchEnqueueProgressEvent,
  type BatchEnqueueResult,
  type BatchPurityItem,
  type BatchPurityProgressEvent,
  type BatchPurityReport,
  type BatchRenamePreviewItem,
  type BatchRenameRequest,
  type BatchRenameResult,
  type CatalogPage,
  type CatalogSection,
  type CloudStreamPlayRequest,
  type CoverAutoProgressEvent,
  type CoverRematchProgressEvent,
  type CueSplitPreview,
  type CueSplitProgressEvent,
  type CueSplitResult,
  type DacCapabilities,
  type DapBatchCoverRematchRequest,
  type DapBatchProgressEvent,
  type DapBatchResult,
  type DapBatchTagRequest,
  type DapCacheProgressEvent,
  type DapCacheStats,
  type DapDedupCleanupRequest,
  type DapDedupCleanupResult,
  type DapDeleteRequest,
  type DapDeleteResult,
  type DapDeviceInfo,
  type DapDiffSummary,
  type DapEnrichProgressEvent,
  type DapFolderEntry,
  type DapFullDedupReport,
  type DapImportToLocalResult,
  type DapJunkCleanupResult,
  type DapJunkProgressEvent,
  type DapLibrarySnapshot,
  type DapModifyResult,
  type DapStatusEvent,
  type DapSyncProgressEvent,
  type DapSyncRequest,
  type DapSyncResult,
  type DapTrack,
  type DapUpdateAlbumRequest,
  type DapUpdateTrackRequest,
  type DedupCleanupRequest,
  type DedupCleanupResult,
  type DedupScanProgressEvent,
  type DownloadTask,
  type DuplicateEditionGroup,
  type EditionDiffReport,
  type EditionDiffRequest,
  type EnqueueTaskRequest,
  type FullLibraryDedupReport,
  type GracefulStopMode,
  type IntegrityProgressEvent,
  type JournalExportResult,
  type JournalMergeSummary,
  type JournalSyncResult,
  type LanDiscoveredDap,
  type LanFavoritesSyncResult,
  type LanHandoffResult,
  type LanNowPlayingSnapshot,
  type LanPairRequest,
  type LanTransportCommand,
  type LibraryDeleteResult,
  type LibraryFolderBrowseResult,
  type LibraryPlayHistorySnapshot,
  type LibraryPruneResult,
  type LibraryRootHealth,
  type LibraryScanProgressEvent,
  type LibraryScanSummary,
  type LocalAlbum,
  type LocalTrack,
  type LoopMode,
  type M3uImportResult,
  type MasterPurityReport,
  type NewReleaseNotice,
  type OnlineCoverCandidate,
  type OpticalDiscSnapshot,
  type OpticalRipProgressEvent,
  type OpticalRipRequest,
  type OpticalRipResult,
  type OpticalUpdateMetaRequest,
  type PcLanServerStatus,
  type PipelineBatchResult,
  type PipelineUpdatedEvent,
  type PlaybackProgressEvent,
  type PlaybackState,
  type Playlist,
  type PlaylistBatchResult,
  type RemoteBookletCatalog,
  type RemoteLyricsResponse,
  type RepackageExecuteRequest,
  type RepackageExecuteResult,
  type RepackagePreview,
  type RepackageProgressEvent,
  type RipLogItem,
  type SacdExportProgressEvent,
  type SacdExportResult,
  type SacdIsoInfo,
  type SiteAuthStatus,
  type SmartPlaylistEvaluation,
  type SmartPlaylistRecord,
  type SmartPlaylistUpsertRequest,
  type StereoTelemetrySnapshot,
  type TagFilenameApplyRequest,
  type TagFilenameApplyResult,
  type TagFilenamePreviewRequest,
  type TagFilenamePreviewResult,
  type TrackBookmark,
  type TrackBookmarkUpsertRequest,
  type TrackMediaAssets,
  type UpdateLocalAlbumMetaRequest,
  type WaveformEnvelope,
} from '../types/ipc';

export interface ParsedIpcError {
  code: string;
  message: string;
  isSiteAuthRequired: boolean;
  isWrongPassword: boolean;
  isBaiduLoginRequired: boolean;
  isAudioUnavailable: boolean;
  isLanPinRequired: boolean;
}

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function parseIpcError(err: unknown): ParsedIpcError {
  let code = 'Internal';
  let message = '操作失败，请稍后重试';

  if (typeof err === 'string') {
    message = err;
    code = err;
  } else if (err && typeof err === 'object') {
    const obj = err as Record<string, unknown>;
    if (typeof obj.code === 'string') code = obj.code;
    else if (typeof obj.kind === 'string') code = obj.kind;
    else if (typeof obj.type === 'string') code = obj.type;
    if (typeof obj.message === 'string' && obj.message.trim()) {
      message = obj.message;
    } else if (err instanceof Error && err.message) {
      message = err.message;
    }
  }

  const combined = `${code} ${message}`.toLowerCase();
  const isBaiduLoginRequired =
    code === 'BaiduAuthRequired' ||
    combined.includes('needbaidulogin') ||
    combined.includes('baiduauthrequired') ||
    combined.includes('百度网盘未登录') ||
    (combined.includes('百度网盘') &&
      (combined.includes('未登录') || combined.includes('已过期')));

  const isSiteAuthRequired =
    code === 'SiteAuthRequired' ||
    combined.includes('siteauthrequired') ||
    combined.includes('/user/?action=login') ||
    (code !== 'BaiduAuthRequired' &&
      !isBaiduLoginRequired &&
      (combined.includes('未登录') || combined.includes('登录已过期')));

  const isWrongPassword =
    code === 'WrongArchivePassword' ||
    combined.includes('wrongarchivepassword') ||
    combined.includes('解压密码错误');

  const isAudioUnavailable =
    code === 'AudioEngineUnavailable' ||
    combined.includes('audioengineunavailable') ||
    combined.includes('libmpv');

  const isLanPinRequired =
    code === 'LAN_PIN_REQUIRED' ||
    combined.includes('lan_pin_required') ||
    combined.includes('lanpinrequired') ||
    combined.includes('配对码验证失败');

  const cleanMessage =
    message
      .replace(/^(?:Error|InternalError|Internal|IoError|NetworkError|AudioError|Anyhow):\s*/i, '')
      .trim() || '操作失败，请稍后重试';

  return {
    code,
    message: cleanMessage,
    isSiteAuthRequired,
    isWrongPassword,
    isBaiduLoginRequired,
    isAudioUnavailable,
    isLanPinRequired,
  };
}

// ============================================================================
// Formatting & Path Utilities
// ============================================================================

export function resolveCoverSrc(
  pathOrUrl?: string | null,
  cacheBust?: number | string | null,
): string | null {
  if (!pathOrUrl) return null;
  const trimmed = pathOrUrl.trim();
  if (!trimmed) return null;
  if (
    trimmed.startsWith('http://') ||
    trimmed.startsWith('https://') ||
    trimmed.startsWith('data:') ||
    trimmed.startsWith('blob:')
  ) {
    return trimmed;
  }
  let resolved = trimmed;
  if (!trimmed.startsWith('asset:') && isTauriRuntime()) {
    try {
      resolved = convertFileSrc(trimmed);
    } catch {
      resolved = trimmed;
    }
  }
  if (cacheBust !== undefined && cacheBust !== null && cacheBust !== 0 && cacheBust !== '') {
    const sep = resolved.includes('?') ? '&' : '?';
    resolved = `${resolved}${sep}v=${encodeURIComponent(String(cacheBust))}`;
  }
  return resolved;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let idx = 0;
  let value = bytes;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const digits = idx === 0 ? 0 : idx === 1 ? 0 : value >= 100 ? 1 : 2;
  return `${value.toFixed(digits)} ${units[idx]}`;
}

export function formatSpeed(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '0 KB/s';
  if (bytesPerSec < 1024 * 1024) {
    return `${(bytesPerSec / 1024).toFixed(0)} KB/s`;
  }
  return `${(bytesPerSec / (1024 * 1024)).toFixed(1)} MB/s`;
}

export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return '00:00';
  const total = Math.floor(seconds);
  const hrs = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  if (hrs > 0) {
    return `${hrs}:${pad(mins)}:${pad(secs)}`;
  }
  return `${pad(mins)}:${pad(secs)}`;
}

export function formatEta(seconds?: number | null): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return '--:--';
  if (seconds < 60) return `${Math.ceil(seconds)}秒`;
  if (seconds < 3600) {
    const m = Math.floor(seconds / 60);
    const s = Math.floor(seconds % 60);
    return `${m}分${String(s).padStart(2, '0')}秒`;
  }
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  return `${h}小时${m}分`;
}

export function formatBitrate(bitrateKbps?: number | null): string | null {
  if (!bitrateKbps || !Number.isFinite(bitrateKbps) || bitrateKbps <= 0) return null;
  if (bitrateKbps >= 10000) return `${(bitrateKbps / 1000).toFixed(1)} Mbps`;
  return `${Math.round(bitrateKbps)} kbps`;
}

const KNOWN_PCM_KHZ_RE_SRC = '(?:22\\.05|32|44\\.1|48|88\\.2|96|176\\.4|192|352\\.8|384|705\\.6|768)';
const PCM_BIT_DEPTH_RE_SRC = '(?:16|20|24|32)';

function parseSampleRateTokenToHz(rawNum: string, unit?: string | null): number {
  const value = Number(rawNum);
  if (!Number.isFinite(value) || value <= 0) return 0;
  const u = (unit || '').toLowerCase();
  if (u === 'hz') return Math.round(value);
  if (u === 'khz' || u === 'k') return Math.round(value * 1000);
  if (value >= 8000) return Math.round(value);
  return Math.round(value * 1000);
}

function formatKhzCanonical(sampleRateHz: number): string {
  const khz = sampleRateHz / 1000;
  if (Math.abs(khz - Math.round(khz)) < 0.001) {
    return `${Math.round(khz)} kHz`;
  }
  return `${Number(khz.toFixed(2))} kHz`;
}

function parseEmbeddedAudioSpec(rawFormat?: string | null): {
  codec: string;
  sampleRateHz: number;
  bitDepth: number;
  bitrateText: string | null;
  isDsd: boolean;
  dsdTier: string | null;
  dsdMhz: string | null;
} {
  const trimmed = (rawFormat || '').trim();
  if (!trimmed) {
    return {
      codec: '',
      sampleRateHz: 0,
      bitDepth: 0,
      bitrateText: null,
      isDsd: false,
      dsdTier: null,
      dsdMhz: null,
    };
  }

  let working = trimmed;
  let embeddedBitrateText: string | null = null;
  const preserveLead = (lead: string) =>
    lead === '(' || lead === '[' || lead === '【' ? lead : ' ';

  // Extract and strip embedded bitrate (e.g., "320 kbps", "5.6 Mbps")
  working = working.replace(
    /(^|[\s|·/\\,(\[【-])(\d+(?:\.\d+)?)\s*(kbps|mbps)(?=$|[\s|·/\\,)\]】])/gi,
    (_m, lead: string, num: string, unit: string) => {
      if (!embeddedBitrateText) {
        const val = Number(num);
        if (Number.isFinite(val) && val > 0) {
          embeddedBitrateText =
            unit.toLowerCase() === 'mbps'
              ? `${Number(val.toFixed(1))} Mbps`
              : formatBitrate(val);
        }
      }
      return preserveLead(lead);
    },
  );

  const upper = working.toUpperCase();
  const dsdTierMatch = upper.match(/(?<![A-Z0-9])DSD\s*(64|128|256|512|1024)(?![A-Z0-9])/i);
  const mhzMatch = upper.match(/(\d+(?:\.\d+)?)\s*MHZ(?![A-Z0-9])/i);
  const hasDsdToken =
    Boolean(dsdTierMatch) ||
    /(?<![A-Z0-9])(?:DSD|DSF|DFF)(?![A-Z0-9])/i.test(upper) ||
    (Boolean(mhzMatch) && Number(mhzMatch![1]) >= 2.7);

  if (hasDsdToken) {
    let dsdTier = 'DSD64';
    let dsdMhz = '2.8 MHz';
    const tierNum = dsdTierMatch ? Number(dsdTierMatch[1]) : 0;
    const mhzVal = mhzMatch ? Number(mhzMatch[1]) : 0;

    if (tierNum === 1024 || mhzVal >= 44) {
      dsdTier = 'DSD1024';
      dsdMhz = '45.1 MHz';
    } else if (tierNum === 512 || mhzVal >= 22) {
      dsdTier = 'DSD512';
      dsdMhz = '22.5 MHz';
    } else if (tierNum === 256 || mhzVal >= 11) {
      dsdTier = 'DSD256';
      dsdMhz = '11.2 MHz';
    } else if (tierNum === 128 || mhzVal >= 5.5) {
      dsdTier = 'DSD128';
      dsdMhz = '5.6 MHz';
    }

    return {
      codec: dsdTier,
      sampleRateHz: 0,
      bitDepth: 1,
      bitrateText: embeddedBitrateText,
      isDsd: true,
      dsdTier,
      dsdMhz,
    };
  }

  let parsedSrHz = 0;
  let parsedBd = 0;

  // Explicit bit-depth then sample-rate ("24bit/96kHz", "24-bit / 96 kHz", "16b/44.1k", "24bit 96kHz")
  working = working.replace(
    new RegExp(
      `(^|[\\s|·/\\\\,(\\[【_-])(${PCM_BIT_DEPTH_RE_SRC})\\s*(?:-?\\s*bits?|b)\\s*[/\\\\\\-_|·,\\s]+\\s*(\\d+(?:\\.\\d+)?)\\s*(khz|hz|k)(?=$|[\\s|·/\\\\,)\\]】])`,
      'gi',
    ),
    (_m, lead: string, bdStr: string, srStr: string, unit: string) => {
      if (!parsedBd) parsedBd = Number(bdStr) || 0;
      if (!parsedSrHz) parsedSrHz = parseSampleRateTokenToHz(srStr, unit);
      return preserveLead(lead);
    },
  );

  // Explicit sample-rate then bit-depth ("96kHz/24bit", "96 kHz / 24-bit", "44.1kHz 16bit")
  working = working.replace(
    new RegExp(
      `(^|[\\s|·/\\\\,(\\[【_-])(\\d+(?:\\.\\d+)?)\\s*(khz|hz|k)\\s*[/\\\\\\-_|·,\\s]+\\s*(${PCM_BIT_DEPTH_RE_SRC})\\s*(?:-?\\s*bits?|b)(?=$|[\\s|·/\\\\,)\\]】])`,
      'gi',
    ),
    (_m, lead: string, srStr: string, unit: string, bdStr: string) => {
      if (!parsedSrHz) parsedSrHz = parseSampleRateTokenToHz(srStr, unit);
      if (!parsedBd) parsedBd = Number(bdStr) || 0;
      return preserveLead(lead);
    },
  );

  // Shorthand bit/rate ("16/44.1", "24/96", "24-192", "24_96", "24/192kHz")
  working = working.replace(
    new RegExp(
      `(^|[\\s|·/\\\\,(\\[【_-])(${PCM_BIT_DEPTH_RE_SRC})(?:\\s*(?:-?\\s*bits?|b))?\\s*[/\\\\\\-_]\\s*(${KNOWN_PCM_KHZ_RE_SRC})(?:\\s*(khz|k))?(?=$|[\\s|·/\\\\,)\\]】])`,
      'gi',
    ),
    (_m, lead: string, bdStr: string, srStr: string, unit?: string) => {
      if (!parsedBd) parsedBd = Number(bdStr) || 0;
      if (!parsedSrHz) parsedSrHz = parseSampleRateTokenToHz(srStr, unit || 'khz');
      return preserveLead(lead);
    },
  );

  // Reversed shorthand rate/bit ("96/24", "192-24", "44.1/16", "96kHz/24")
  working = working.replace(
    new RegExp(
      `(^|[\\s|·/\\\\,(\\[【_-])(${KNOWN_PCM_KHZ_RE_SRC})(?:\\s*(khz|k))?\\s*[/\\\\\\-_]\\s*(${PCM_BIT_DEPTH_RE_SRC})(?:\\s*(?:-?\\s*bits?|b))?(?=$|[\\s|·/\\\\,)\\]】])`,
      'gi',
    ),
    (_m, lead: string, srStr: string, unit: string | undefined, bdStr: string) => {
      if (!parsedSrHz) parsedSrHz = parseSampleRateTokenToHz(srStr, unit || 'khz');
      if (!parsedBd) parsedBd = Number(bdStr) || 0;
      return preserveLead(lead);
    },
  );

  // Standalone explicit sample-rate ("96kHz", "44.1 kHz", "48000Hz")
  working = working.replace(
    /(^|[\s|·/\\,(\[【_-])(\d+(?:\.\d+)?)\s*(khz|hz)(?=$|[\s|·/\\,)\]】])/gi,
    (_m, lead: string, srStr: string, unit: string) => {
      if (!parsedSrHz) parsedSrHz = parseSampleRateTokenToHz(srStr, unit);
      return preserveLead(lead);
    },
  );

  // Standalone explicit bit-depth ("24bit", "16-bit")
  working = working.replace(
    new RegExp(
      `(^|[\\s|·/\\\\,(\\[【_-])(${PCM_BIT_DEPTH_RE_SRC})\\s*-?\\s*bits?(?=$|[\\s|·/\\\\,)\\]】])`,
      'gi',
    ),
    (_m, lead: string, bdStr: string) => {
      if (!parsedBd) parsedBd = Number(bdStr) || 0;
      return preserveLead(lead);
    },
  );

  const cleanedCodec = working
    .replace(/([(\[【])[\s,|·/_-]+/g, '$1')
    .replace(/[\s,|·/_-]+([)\]】])/g, '$1')
    .replace(/\(\s*\)|\[\s*\]|【\s*】/g, ' ')
    .replace(/(?:^|\s)[|·/\\,_]+(?=\s|$)/g, ' ')
    .replace(/^[\s|·/\\,_-]+|[\s|·/\\,_-]+$/g, '')
    .replace(/\s+/g, ' ')
    .trim();

  const upperCodec = cleanedCodec.toUpperCase();
  const codec = upperCodec === 'HI-RES' ? 'Hi-Res' : upperCodec;

  return {
    codec,
    sampleRateHz: parsedSrHz,
    bitDepth: parsedBd,
    bitrateText: embeddedBitrateText,
    isDsd: false,
    dsdTier: null,
    dsdMhz: null,
  };
}

export function formatAudioSpec(
  sampleRate?: number | null,
  bitDepth?: number | null,
  format?: string | null,
  bitrateKbps?: number | null,
): string {
  const parsed = parseEmbeddedAudioSpec(format);
  const sr = sampleRate && sampleRate > 0 ? sampleRate : parsed.sampleRateHz;
  const bd = bitDepth && bitDepth > 0 ? bitDepth : parsed.bitDepth;
  const bitrateText = formatBitrate(bitrateKbps) ?? parsed.bitrateText;

  const appendBitrate = (base: string): string => {
    if (!bitrateText) return base;
    return `${base} · ${bitrateText}`;
  };

  if (sr >= 2_800_000 || parsed.isDsd) {
    let dsdTier = parsed.dsdTier || 'DSD64';
    let mhz = parsed.dsdMhz || '2.8 MHz';
    if (sr >= 45_000_000) {
      dsdTier = 'DSD1024';
      mhz = '45.1 MHz';
    } else if (sr >= 22_000_000) {
      dsdTier = 'DSD512';
      mhz = '22.5 MHz';
    } else if (sr >= 11_000_000) {
      dsdTier = 'DSD256';
      mhz = '11.2 MHz';
    } else if (sr >= 5_600_000) {
      dsdTier = 'DSD128';
      mhz = '5.6 MHz';
    } else if (sr >= 2_800_000) {
      dsdTier = 'DSD64';
      mhz = '2.8 MHz';
    }
    return appendBitrate(`${dsdTier} · ${mhz}`);
  }

  const parts: string[] = [];
  if (parsed.codec) {
    parts.push(parsed.codec);
  }
  if (bd > 0 && sr > 0) {
    parts.push(`${bd}-bit / ${formatKhzCanonical(sr)}`);
  } else if (sr > 0) {
    parts.push(formatKhzCanonical(sr));
  } else if (bd > 0) {
    parts.push(`${bd}-bit`);
  }
  if (bitrateText) {
    parts.push(bitrateText);
  }
  return parts.join(' · ') || 'Hi-Res';
}

export function normalizeCardFormatSpec(rawBadge?: string | null): string {
  const trimmed = (rawBadge || '').trim();
  if (!trimmed) return '';
  return formatAudioSpec(0, 0, trimmed);
}

export function isHiResSpec(
  sampleRate?: number | null,
  bitDepth?: number | null,
  format?: string | null,
): boolean {
  const parsed = parseEmbeddedAudioSpec(format);
  if (parsed.isDsd) return true;
  const sr = sampleRate && sampleRate > 0 ? sampleRate : parsed.sampleRateHz;
  const bd = bitDepth && bitDepth > 0 ? bitDepth : parsed.bitDepth;
  if (bd >= 24) return true;
  if (sr >= 88200) return true;
  return false;
}

export function sanitizeWindowsName(input: string): string {
  return input
    .replace(/[<>:"/\\|?*\x00-\x1f]/g, '_')
    .replace(/\s+/g, ' ')
    .replace(/[. ]+$/g, '')
    .trim();
}

export function renderFolderTemplate(
  template: string,
  meta?: { artist?: string; album?: string; format?: string },
): string {
  const artist = sanitizeWindowsName(meta?.artist || '陈奕迅');
  const album = sanitizeWindowsName(meta?.album || 'H3M (24bit Master)');
  const format = sanitizeWindowsName(meta?.format || 'FLAC 24bit-96kHz');
  const rendered = (template || '{artist} - {album} [{format}]')
    .replace(/\{artist\}/gi, artist)
    .replace(/\{album\}/gi, album)
    .replace(/\{format\}/gi, format);
  return sanitizeWindowsName(rendered) || 'Untitled Album';
}

export function formatRelativeTime(unixSecs?: number | string | null): string {
  if (unixSecs == null || unixSecs === 0 || unixSecs === '') return '未同步';
  let ms: number;
  if (typeof unixSecs === 'number') {
    ms = unixSecs > 1e12 ? unixSecs : unixSecs * 1000;
  } else {
    const asNum = Number(unixSecs);
    if (Number.isFinite(asNum) && asNum > 0) {
      ms = asNum > 1e12 ? asNum : asNum * 1000;
    } else {
      ms = Date.parse(unixSecs);
    }
  }
  if (!Number.isFinite(ms) || ms <= 0) return '未同步';

  const now = new Date();
  const diffSec = Math.max(0, Math.floor((now.getTime() - ms) / 1000));
  if (diffSec < 60) return '刚刚';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)} 分钟前`;

  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  const todayStart = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const yesterdayStart = new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() - 1,
  ).getTime();
  const targetDayStart = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();

  if (targetDayStart >= todayStart) {
    return `${Math.max(1, Math.floor(diffSec / 3600))} 小时前`;
  }
  if (targetDayStart === yesterdayStart) {
    return `昨天 ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
  if (d.getFullYear() === now.getFullYear()) {
    return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

export function getVipBadgeLabel(vipType: number): {
  label: string;
  tone: 'gold' | 'amber' | 'neutral';
} {
  if (vipType >= 2) return { label: 'SVIP 超级会员', tone: 'gold' };
  if (vipType === 1) return { label: 'VIP 会员', tone: 'amber' };
  return { label: '普通账号', tone: 'neutral' };
}

// ============================================================================
// Native Dialog & External Link Helpers
// ============================================================================

export async function pickFolder(title = '选择目录', defaultPath?: string): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: true,
    multiple: false,
    title,
    defaultPath: defaultPath || undefined,
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickAudioFiles(title = '选择本地音乐文件'): Promise<string[]> {
  if (!isTauriRuntime()) return [];
  const selected = await openDialog({
    directory: false,
    multiple: true,
    title,
    filters: [
      {
        name: 'Hi-Res 音频文件',
        extensions: [
          'flac',
          'wav',
          'dsf',
          'dff',
          'ape',
          'alac',
          'm4a',
          'aiff',
          'aif',
          'wv',
          'mp3',
          'ogg',
          'opus',
          'cue',
        ],
      },
      { name: '所有文件', extensions: ['*'] },
    ],
  });
  if (Array.isArray(selected)) {
    return selected.filter((item): item is string => typeof item === 'string' && item.length > 0);
  }
  return [];
}

export async function pickImageFile(title = '选择封面图片'): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: false,
    multiple: false,
    title,
    filters: [{ name: '图片文件', extensions: ['jpg', 'jpeg', 'png', 'webp'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickLrcFile(title = '选择歌词文件'): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: false,
    multiple: false,
    title,
    filters: [{ name: '歌词文件', extensions: ['lrc', 'txt'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickJsonFile(title = '导入站点规则 JSON'): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: false,
    multiple: false,
    title,
    filters: [{ name: 'JSON 规则文件', extensions: ['json'] }],
  });
  if (typeof selected === 'string') return selected;
  return null;
}

export async function pickSaveJsonPath(defaultPath = 'site_rules.json'): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  return saveDialog({
    title: '导出站点规则 JSON',
    defaultPath,
    filters: [{ name: 'JSON 规则文件', extensions: ['json'] }],
  });
}

export async function pickSaveM3u8Path(defaultName = 'playlist.m3u8'): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const cleaned = sanitizeWindowsName(defaultName) || 'playlist';
  const defaultPath = cleaned.toLowerCase().endsWith('.m3u8') ? cleaned : `${cleaned}.m3u8`;
  const selected = await saveDialog({
    title: '导出 M3U8 歌单',
    defaultPath,
    filters: [{ name: 'M3U8 播放列表', extensions: ['m3u8', 'm3u'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickOpenM3u8File(): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: false,
    multiple: false,
    title: '导入 M3U / M3U8 歌单',
    filters: [{ name: 'M3U / M3U8 播放列表', extensions: ['m3u8', 'm3u'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickSaveBackupPath(defaultName?: string): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const today = new Date();
  const y = today.getFullYear();
  const m = String(today.getMonth() + 1).padStart(2, '0');
  const d = String(today.getDate()).padStart(2, '0');
  const fallback = `hiresdesk-backup-${y}${m}${d}.json`;
  const cleaned = defaultName ? sanitizeWindowsName(defaultName) : '';
  const defaultPath = cleaned
    ? cleaned.toLowerCase().endsWith('.json')
      ? cleaned
      : `${cleaned}.json`
    : fallback;
  const selected = await saveDialog({
    title: '导出配置与歌单备份',
    defaultPath,
    filters: [{ name: 'HiResDesk 备份文件', extensions: ['json'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function pickOpenBackupFile(): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await openDialog({
    directory: false,
    multiple: false,
    title: '导入配置与歌单备份',
    filters: [{ name: 'HiResDesk 备份文件', extensions: ['json'] }],
  });
  return typeof selected === 'string' ? selected : null;
}

export async function openExternalUrl(url: string): Promise<void> {
  if (isTauriRuntime()) {
    try {
      await openUrl(url);
      return;
    } catch {
      // Fallback
    }
  }
  window.open(url, '_blank', 'noopener,noreferrer');
}

// ============================================================================
// Tauri Command Client (100% aligned with src-tauri/src/lib.rs & #8)
// ============================================================================

export const tauriApi = {
  // --- Site Catalog ---
  siteAuthStatus(): Promise<SiteAuthStatus> {
    return invoke<SiteAuthStatus>('site_auth_status');
  },

  siteLogin(phone: string, password: string, remember = true): Promise<SiteAuthStatus> {
    return invoke<SiteAuthStatus>('site_login', { phone, password, remember });
  },

  siteOpenWebviewLogin(): Promise<SiteAuthStatus> {
    return invoke<SiteAuthStatus>('site_open_webview_login');
  },

  siteLogout(): Promise<void> {
    return invoke<void>('site_logout');
  },

  siteFetchCatalog(params: {
    section: CatalogSection;
    query?: string | null;
    filterParamName?: string | null;
    filterParamValue?: string | null;
    labelId?: string | null;
    forceRefresh?: boolean;
  }): Promise<CatalogPage> {
    return invoke<CatalogPage>('site_fetch_catalog', {
      section: params.section,
      filterParamName: params.filterParamName ?? null,
      filterParamValue: params.filterParamValue ?? null,
      query: params.query ?? null,
      labelId: params.labelId ?? null,
      forceRefresh: params.forceRefresh ?? false,
    });
  },

  siteFetchNextPage(section: CatalogSection, cursorUrl: string): Promise<CatalogPage> {
    return invoke<CatalogPage>('site_fetch_next_page', { section, cursorUrl });
  },

  siteFetchAlbumDetail(albumId: string, forceRefresh = false): Promise<AlbumDetail> {
    return invoke<AlbumDetail>('site_fetch_album_detail', { albumId, forceRefresh });
  },

  siteCheckNewReleases(): Promise<NewReleaseNotice | null> {
    return invoke<NewReleaseNotice | null>('site_check_new_releases');
  },

  siteExportRules(): Promise<string> {
    return invoke<string>('site_export_rules');
  },

  siteImportRules(rulesJson: string): Promise<void> {
    return invoke<void>('site_import_rules', { rulesJson });
  },

  siteResetRules(): Promise<string> {
    return invoke<string>('site_reset_rules');
  },

  // --- Baidu Netdisk & Pipeline ---
  baiduGetStatus(): Promise<BaiduAuthStatus> {
    return invoke<BaiduAuthStatus>('baidu_get_status');
  },

  baiduGetConfig(): Promise<BaiduConfig> {
    return invoke<BaiduConfig>('baidu_get_config');
  },

  baiduSaveConfig(params: {
    appKey: string;
    secretKey?: string | null;
    appDirName: string;
  }): Promise<BaiduConfig> {
    return invoke<BaiduConfig>('baidu_save_config', {
      appKey: params.appKey,
      secretKey: params.secretKey ?? null,
      appDirName: params.appDirName,
    });
  },

  baiduStartOauth(useOob = false): Promise<BaiduOAuthStartResult> {
    return invoke<BaiduOAuthStartResult>('baidu_start_oauth', { useOob });
  },

  baiduCompleteOauthCode(code: string, redirectUri?: string | null): Promise<BaiduAuthStatus> {
    return invoke<BaiduAuthStatus>('baidu_complete_oauth_code', {
      code,
      redirectUri: redirectUri ?? null,
    });
  },

  baiduOpenWebLogin(): Promise<BaiduAuthStatus> {
    return invoke<BaiduAuthStatus>('baidu_open_web_login');
  },

  baiduOneClickConnect(): Promise<BaiduAuthStatus> {
    return invoke<BaiduAuthStatus>('baidu_one_click_connect');
  },

  baiduDisconnect(): Promise<void> {
    return invoke<void>('baidu_disconnect');
  },

  baiduListShareFiles(
    shareUrl: string,
    sharePwd?: string | null,
  ): Promise<BaiduSharePreview> {
    return invoke<BaiduSharePreview>('baidu_list_share_files', {
      shareUrl,
      sharePwd: sharePwd ?? null,
    });
  },

  pipelineEnqueue(req: EnqueueTaskRequest): Promise<DownloadTask> {
    return invoke<DownloadTask>('pipeline_enqueue', { req });
  },

  pipelineListTasks(): Promise<DownloadTask[]> {
    return invoke<DownloadTask[]>('pipeline_list_tasks');
  },

  pipelinePause(taskId: string): Promise<void> {
    return invoke<void>('pipeline_pause', { taskId });
  },

  pipelineResume(taskId: string): Promise<void> {
    return invoke<void>('pipeline_resume', { taskId });
  },

  pipelineRetry(taskId: string): Promise<void> {
    return invoke<void>('pipeline_retry', { taskId });
  },

  pipelineCancel(taskId: string): Promise<void> {
    return invoke<void>('pipeline_cancel', { taskId });
  },

  pipelineSubmitPassword(taskId: string, password: string): Promise<void> {
    return invoke<void>('pipeline_submit_password', { taskId, password });
  },

  pipelineClearCompleted(): Promise<number | void> {
    return invoke<number | void>('pipeline_clear_completed');
  },

  pipelinePauseAll(): Promise<number> {
    return invoke<number>('pipeline_pause_all');
  },

  pipelineResumeAll(): Promise<number> {
    return invoke<number>('pipeline_resume_all');
  },

  pipelineRetryAllFailed(): Promise<PipelineBatchResult> {
    return invoke<PipelineBatchResult>('pipeline_retry_all_failed');
  },

  pipelineBatchControl(taskIds: string[], action: string): Promise<PipelineBatchResult> {
    return invoke<PipelineBatchResult>('pipeline_batch_control', { taskIds, action });
  },

  pipelinePrioritizeTasks(taskIds: string[]): Promise<PipelineBatchResult> {
    return invoke<PipelineBatchResult>('pipeline_prioritize_tasks', { taskIds });
  },

  pipelineBatchSetDapSync(taskIds: string[], syncToDap: boolean): Promise<PipelineBatchResult> {
    return invoke<PipelineBatchResult>('pipeline_batch_set_dap_sync', { taskIds, syncToDap });
  },

  pipelineBatchSubmitPassword(
    password: string,
    taskIds?: string[] | null,
  ): Promise<PipelineBatchResult> {
    return invoke<PipelineBatchResult>('pipeline_batch_submit_password', {
      password,
      taskIds: taskIds ?? null,
    });
  },

  // --- Local Library ---
  libraryListAlbums(params?: {
    formatFilter?: string | null;
    query?: string | null;
    favoritesOnly?: boolean;
  }): Promise<LocalAlbum[]> {
    return invoke<LocalAlbum[]>('library_list_albums', {
      formatFilter: params?.formatFilter ?? null,
      query: params?.query ?? null,
      favoritesOnly: params?.favoritesOnly ?? false,
    });
  },

  libraryGetAlbumTracks(albumId: string): Promise<LocalTrack[]> {
    return invoke<LocalTrack[]>('library_get_album_tracks', { albumId });
  },

  libraryScanAll(): Promise<LibraryScanSummary> {
    return invoke<LibraryScanSummary>('library_scan_all');
  },

  libraryAddFolder(folderPath: string): Promise<LibraryScanSummary> {
    return invoke<LibraryScanSummary>('library_add_folder', { folderPath });
  },

  libraryToggleAlbumFavorite(albumId: string): Promise<boolean> {
    return invoke<boolean>('library_toggle_album_favorite', { albumId });
  },

  libraryToggleTrackFavorite(trackId: string): Promise<boolean> {
    return invoke<boolean>('library_toggle_track_favorite', { trackId });
  },

  libraryListFavoriteTracks(): Promise<LocalTrack[]> {
    return invoke<LocalTrack[]>('library_list_favorite_tracks');
  },

  libraryListPlaylists(): Promise<Playlist[]> {
    return invoke<Playlist[]>('library_list_playlists');
  },

  libraryCreatePlaylist(name: string): Promise<Playlist> {
    return invoke<Playlist>('library_create_playlist', { name });
  },

  libraryDeletePlaylist(playlistId: string): Promise<void> {
    return invoke<void>('library_delete_playlist', { playlistId });
  },

  libraryAddToPlaylist(playlistId: string, trackId: string): Promise<void> {
    return invoke<void>('library_add_to_playlist', { playlistId, trackId });
  },

  libraryRemoveFromPlaylist(playlistId: string, trackId: string): Promise<void> {
    return invoke<void>('library_remove_from_playlist', { playlistId, trackId });
  },

  libraryGetPlaylistTracks(playlistId: string): Promise<LocalTrack[]> {
    return invoke<LocalTrack[]>('library_get_playlist_tracks', { playlistId });
  },

  libraryDeleteAlbum(albumId: string, deleteFiles: boolean): Promise<LibraryDeleteResult> {
    return invoke<LibraryDeleteResult>('library_delete_album', { albumId, deleteFiles });
  },

  libraryDeleteTrack(trackId: string, deleteFiles: boolean): Promise<LibraryDeleteResult> {
    return invoke<LibraryDeleteResult>('library_delete_track', { trackId, deleteFiles });
  },

  librarySearchOnlineCovers(
    artist: string,
    album: string,
    customQuery?: string | null,
  ): Promise<OnlineCoverCandidate[]> {
    return invoke<OnlineCoverCandidate[]>('library_search_online_covers', {
      artist,
      album,
      customQuery: customQuery ?? null,
    });
  },

  librarySetAlbumCoverUrl(
    albumId: string,
    imageUrl: string,
    embedToTracks: boolean,
  ): Promise<AlbumCoverUpdateResult> {
    return invoke<AlbumCoverUpdateResult>('library_set_album_cover_url', {
      albumId,
      imageUrl,
      embedToTracks,
    });
  },

  librarySetAlbumCoverFile(
    albumId: string,
    sourceFilePath: string,
    embedToTracks: boolean,
  ): Promise<AlbumCoverUpdateResult> {
    return invoke<AlbumCoverUpdateResult>('library_set_album_cover_file', {
      albumId,
      sourceFilePath,
      embedToTracks,
    });
  },

  libraryExtractEmbeddedCover(albumId: string): Promise<AlbumCoverUpdateResult> {
    return invoke<AlbumCoverUpdateResult>('library_extract_embedded_cover', { albumId });
  },

  libraryAutoFetchMissingCovers(forceRetry = false): Promise<AutoFetchCoversSummary> {
    return invoke<AutoFetchCoversSummary>('library_auto_fetch_missing_covers', { forceRetry });
  },

  librarySearchPrecisionCovers(
    albumId: string | null,
    artist: string,
    album: string,
    customQuery?: string | null,
  ): Promise<OnlineCoverCandidate[]> {
    return invoke<OnlineCoverCandidate[]>('library_search_precision_covers', {
      albumId,
      artist,
      album,
      customQuery: customQuery ?? null,
    });
  },

  libraryRematchAlbumCover(
    albumId: string,
    embedToTracks: boolean,
  ): Promise<AlbumCoverUpdateResult> {
    return invoke<AlbumCoverUpdateResult>('library_rematch_album_cover', {
      albumId,
      embedToTracks,
    });
  },

  libraryBatchRematchCovers(
    req: BatchCoverRematchRequest,
  ): Promise<BatchCoverRematchSummary> {
    return invoke<BatchCoverRematchSummary>('library_batch_rematch_covers', { req });
  },

  libraryCancelCoverRematch(): Promise<boolean> {
    return invoke<boolean>('library_cancel_cover_rematch');
  },

  libraryUpdateAlbumMeta(req: UpdateLocalAlbumMetaRequest): Promise<LocalAlbum> {
    return invoke<LocalAlbum>('library_update_album_meta', { req });
  },

  libraryCancelScan(): Promise<void> {
    return invoke<void>('library_cancel_scan');
  },

  libraryPruneMissing(): Promise<LibraryPruneResult> {
    return invoke<LibraryPruneResult>('library_prune_missing');
  },

  libraryListAllTracks(
    query?: string | null,
    limit?: number | null,
  ): Promise<LocalTrack[]> {
    return invoke<LocalTrack[]>('library_list_all_tracks', {
      query: query ?? null,
      limit: limit ?? null,
    });
  },

  libraryGetTrackMediaAssets(filePath: string): Promise<TrackMediaAssets> {
    return invoke<TrackMediaAssets>('library_get_track_media_assets', { filePath });
  },

  libraryBrowseFolders(folderPath?: string | null): Promise<LibraryFolderBrowseResult> {
    return invoke<LibraryFolderBrowseResult>('library_browse_folders', {
      folderPath: folderPath ?? null,
    });
  },

  libraryPlayFolder(folderPath: string): Promise<PlaybackState> {
    return invoke<PlaybackState>('library_play_folder', { folderPath });
  },

  libraryGetPlayHistory(): Promise<LibraryPlayHistorySnapshot> {
    return invoke<LibraryPlayHistorySnapshot>('library_get_play_history');
  },

  libraryFetchOnlineLyrics(params: {
    trackId: string;
    title: string;
    artist: string;
    album: string;
    durationSecs: number;
    force?: boolean;
  }): Promise<TrackMediaAssets> {
    return invoke<TrackMediaAssets>('library_fetch_online_lyrics', {
      trackId: params.trackId,
      title: params.title,
      artist: params.artist,
      album: params.album,
      durationSecs: params.durationSecs,
      force: params.force ?? false,
    });
  },

  librarySetLyricOffset(trackKey: string, offsetMs: number): Promise<number> {
    return invoke<number>('library_set_lyric_offset', { trackKey, offsetMs });
  },

  libraryImportLocalLrc(trackId: string, lrcPath: string): Promise<TrackMediaAssets> {
    return invoke<TrackMediaAssets>('library_import_local_lrc', { trackId, lrcPath });
  },

  librarySaveCachedLrcToDir(trackId: string): Promise<string> {
    return invoke<string>('library_save_cached_lrc_to_dir', { trackId });
  },

  libraryScanAlbumBooklets(folderPath: string): Promise<AlbumBookletAssets> {
    return invoke<AlbumBookletAssets>('library_scan_album_booklets', { folderPath });
  },

  libraryReadRipLogs(targetPath: string): Promise<RipLogItem[]> {
    return invoke<RipLogItem[]>('library_read_rip_logs', { targetPath });
  },

  libraryExportPlaylistM3u8(playlistId: string, destPath: string): Promise<number> {
    return invoke<number>('library_export_playlist_m3u8', { playlistId, destPath });
  },

  libraryImportPlaylistM3u8(srcPath: string): Promise<M3uImportResult> {
    return invoke<M3uImportResult>('library_import_playlist_m3u8', { srcPath });
  },

  libraryInspectTrackPurity(filePath: string): Promise<MasterPurityReport> {
    return invoke<MasterPurityReport>('library_inspect_track_purity', { filePath });
  },

  libraryListPlayStats(): Promise<AlbumPlayStat[]> {
    return invoke<AlbumPlayStat[]>('library_list_play_stats');
  },

  libraryBatchDeleteAlbums(albumIds: string[], deleteFiles: boolean): Promise<BatchDeleteSummary> {
    return invoke<BatchDeleteSummary>('library_batch_delete_albums', { albumIds, deleteFiles });
  },

  libraryBatchDeleteTracks(trackIds: string[], deleteFiles: boolean): Promise<BatchDeleteSummary> {
    return invoke<BatchDeleteSummary>('library_batch_delete_tracks', { trackIds, deleteFiles });
  },

  libraryBatchSetAlbumsFavorite(albumIds: string[], favorite: boolean): Promise<number> {
    return invoke<number>('library_batch_set_albums_favorite', { albumIds, favorite });
  },

  libraryBatchSetTracksFavorite(trackIds: string[], favorite: boolean): Promise<number> {
    return invoke<number>('library_batch_set_tracks_favorite', { trackIds, favorite });
  },

  libraryPreviewBatchRename(req: BatchRenameRequest): Promise<BatchRenamePreviewItem[]> {
    return invoke<BatchRenamePreviewItem[]>('library_preview_batch_rename', { req });
  },

  libraryExecuteBatchRename(req: BatchRenameRequest): Promise<BatchRenameResult> {
    return invoke<BatchRenameResult>('library_execute_batch_rename', { req });
  },

  libraryScanDuplicateEditions(): Promise<DuplicateEditionGroup[]> {
    return invoke<DuplicateEditionGroup[]>('library_scan_duplicate_editions');
  },

  libraryScanFullDedup(includeSimilar: boolean): Promise<FullLibraryDedupReport> {
    return invoke<FullLibraryDedupReport>('library_scan_full_dedup', { includeSimilar });
  },

  libraryCancelDedupScan(): Promise<void> {
    return invoke<void>('library_cancel_dedup_scan');
  },

  libraryExecuteDedupCleanup(req: DedupCleanupRequest): Promise<DedupCleanupResult> {
    return invoke<DedupCleanupResult>('library_execute_dedup_cleanup', { req });
  },

  libraryRunBatchPurity(
    albumIds?: string[] | null,
    samplePerAlbum = true,
  ): Promise<BatchPurityReport> {
    return invoke<BatchPurityReport>('library_run_batch_purity', {
      albumIds: albumIds ?? null,
      samplePerAlbum,
    });
  },

  libraryCancelBatchPurity(): Promise<void> {
    return invoke<void>('library_cancel_batch_purity');
  },

  libraryExportBatchPurityCsv(items: BatchPurityItem[], outputPath: string): Promise<string> {
    return invoke<string>('library_export_batch_purity_csv', { items, outputPath });
  },

  libraryInspectRootsHealth(): Promise<LibraryRootHealth[]> {
    return invoke<LibraryRootHealth[]>('library_inspect_roots_health');
  },

  libraryBatchAddToPlaylist(playlistId: string, trackIds: string[]): Promise<number> {
    return invoke<number>('library_batch_add_to_playlist', { playlistId, trackIds });
  },

  libraryBatchRemoveFromPlaylist(playlistId: string, trackIds: string[]): Promise<number> {
    return invoke<number>('library_batch_remove_from_playlist', { playlistId, trackIds });
  },

  libraryRenamePlaylist(playlistId: string, newName: string): Promise<Playlist> {
    return invoke<Playlist>('library_rename_playlist', { playlistId, newName });
  },

  libraryReorderPlaylistTracks(playlistId: string, orderedTrackIds: string[]): Promise<number> {
    return invoke<number>('library_reorder_playlist_tracks', { playlistId, orderedTrackIds });
  },

  libraryDeduplicatePlaylist(playlistId: string): Promise<number> {
    return invoke<number>('library_deduplicate_playlist', { playlistId });
  },

  libraryBatchDeletePlaylists(playlistIds: string[]): Promise<number> {
    return invoke<number>('library_batch_delete_playlists', { playlistIds });
  },

  libraryBatchExportPlaylistsM3u8(
    playlistIds: string[],
    destDir: string,
  ): Promise<PlaylistBatchResult> {
    return invoke<PlaylistBatchResult>('library_batch_export_playlists_m3u8', {
      playlistIds,
      destDir,
    });
  },

  libraryMeasureAlbumDr(albumId: string): Promise<AlbumDrReport> {
    return invoke<AlbumDrReport>('library_measure_album_dr', { albumId });
  },

  librarySaveAlbumDrReport(albumId: string, outputPath?: string | null): Promise<string> {
    return invoke<string>('library_save_album_dr_report', {
      albumId,
      outputPath: outputPath ?? null,
    });
  },

  libraryPreviewRepackage(albumId: string): Promise<RepackagePreview> {
    return invoke<RepackagePreview>('library_preview_repackage', { albumId });
  },

  libraryExecuteRepackage(request: RepackageExecuteRequest): Promise<RepackageExecuteResult> {
    return invoke<RepackageExecuteResult>('library_execute_repackage', { request });
  },

  libraryCancelRepackage(): Promise<boolean> {
    return invoke<boolean>('library_cancel_repackage');
  },

  libraryPreviewTagFilename(
    request: TagFilenamePreviewRequest,
  ): Promise<TagFilenamePreviewResult> {
    return invoke<TagFilenamePreviewResult>('library_preview_tag_filename', { request });
  },

  libraryApplyTagFilename(
    request: TagFilenameApplyRequest,
  ): Promise<TagFilenameApplyResult> {
    return invoke<TagFilenameApplyResult>('library_apply_tag_filename', { request });
  },

  libraryBackfillClassicalMeta(): Promise<number> {
    return invoke<number>('library_backfill_classical_meta');
  },

  libraryVerifyAlbumIntegrity(albumId: string): Promise<AlbumIntegrityReport> {
    return invoke<AlbumIntegrityReport>('library_verify_album_integrity', { albumId });
  },

  libraryCancelIntegrityVerify(): Promise<boolean> {
    return invoke<boolean>('library_cancel_integrity_verify');
  },

  librarySetAlbumOfficialDr(albumId: string, officialDr: number): Promise<boolean> {
    return invoke<boolean>('library_set_album_official_dr', { albumId, officialDr });
  },

  smartPlaylistsList(): Promise<SmartPlaylistRecord[]> {
    return invoke<SmartPlaylistRecord[]>('smart_playlists_list');
  },

  smartPlaylistEvaluate(smartId: string): Promise<SmartPlaylistEvaluation> {
    return invoke<SmartPlaylistEvaluation>('smart_playlist_evaluate', { smartId });
  },

  smartPlaylistUpsert(request: SmartPlaylistUpsertRequest): Promise<SmartPlaylistRecord> {
    return invoke<SmartPlaylistRecord>('smart_playlist_upsert', { request });
  },

  smartPlaylistDelete(smartId: string): Promise<boolean> {
    return invoke<boolean>('smart_playlist_delete', { smartId });
  },

  libraryCompareEditions(req: EditionDiffRequest): Promise<EditionDiffReport> {
    return invoke<EditionDiffReport>('library_compare_editions', { req });
  },

  trackBookmarksList(trackId: string): Promise<TrackBookmark[]> {
    return invoke<TrackBookmark[]>('track_bookmarks_list', { trackId });
  },

  trackBookmarkUpsert(req: TrackBookmarkUpsertRequest): Promise<TrackBookmark> {
    return invoke<TrackBookmark>('track_bookmark_upsert', { req });
  },

  trackBookmarkDelete(bookmarkId: string): Promise<boolean> {
    return invoke<boolean>('track_bookmark_delete', { bookmarkId });
  },

  // --- Audio Player (`libmpv`) ---
  playerGetState(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_get_state');
  },

  playerPlayAlbum(albumId: string, startTrackId?: string | null): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_play_album', {
      albumId,
      startTrackId: startTrackId ?? null,
    });
  },

  playerPlayTrack(trackId: string, queueTrackIds?: string[] | null): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_play_track', {
      trackId,
      queueTrackIds: queueTrackIds ?? null,
    });
  },

  playerPlayAudition(track: AuditionTrack): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_play_audition', { track });
  },

  playerPlayCloudTrack(req: CloudStreamPlayRequest): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_play_cloud_track', { req });
  },

  playerTogglePlay(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_toggle_play');
  },

  playerSeek(positionSecs: number): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_seek', { positionSecs });
  },

  playerNext(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_next');
  },

  playerPrev(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_prev');
  },

  playerSetVolume(volume: number): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_volume', { volume });
  },

  playerSetMuted(muted: boolean): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_muted', { muted });
  },

  playerSetLoopMode(mode: LoopMode): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_loop_mode', { mode });
  },

  playerListDevices(): Promise<AudioDeviceInfo[]> {
    return invoke<AudioDeviceInfo[]>('player_list_devices');
  },

  playerSetDevice(deviceId: string): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_device', { deviceId });
  },

  playerSetWasapiExclusive(exclusive: boolean): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_wasapi_exclusive', { exclusive });
  },

  playerSetBitPerfect(enabled: boolean): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_bit_perfect', { enabled });
  },

  playerApplyAudiophileSettings(opts: {
    autoSwitchUsbDac: boolean;
    dacLockDelayMs: number;
    dsdTargetSampleRate: number;
  }): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_apply_audiophile_settings', {
      autoSwitchUsbDac: opts.autoSwitchUsbDac,
      dacLockDelayMs: opts.dacLockDelayMs,
      dsdTargetSampleRate: opts.dsdTargetSampleRate,
    });
  },

  playerGetWaveform(filePath: string, barCount?: number): Promise<WaveformEnvelope> {
    return invoke<WaveformEnvelope>('player_get_waveform', {
      filePath,
      barCount: barCount ?? 64,
    });
  },

  playerSetDsdMode(mode: string): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_dsd_mode', { mode });
  },

  playerPlayNext(
    trackIds: string[],
    tracks?: LocalTrack[] | null,
  ): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_play_next', {
      trackIds,
      tracks: tracks ?? null,
    });
  },

  playerAppendQueue(
    trackIds: string[],
    tracks?: LocalTrack[] | null,
  ): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_append_queue', {
      trackIds,
      tracks: tracks ?? null,
    });
  },

  playerRemoveQueueIndex(index: number): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_remove_queue_index', { index });
  },

  playerMoveQueueItem(fromIndex: number, toIndex: number): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_move_queue_item', { fromIndex, toIndex });
  },

  playerClearQueue(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_clear_queue');
  },

  playerRemoveQueueIndices(indices: number[]): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_remove_queue_indices', { indices });
  },

  playerPromoteQueueIndices(indices: number[]): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_promote_queue_indices', { indices });
  },

  playerDeduplicateQueue(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_deduplicate_queue');
  },

  playerClearPlayedQueue(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_clear_played_queue');
  },

  playerGroupQueueClockDomain(): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_group_queue_clock_domain');
  },

  playerSetGracefulStop(
    mode: GracefulStopMode | (string & {}),
    waitTrackEnd?: boolean,
  ): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_graceful_stop', {
      mode,
      waitTrackEnd: waitTrackEnd ?? null,
    });
  },

  playerSetRamPreload(maxMb: number): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_ram_preload', { maxMb });
  },

  playerProbeDacCapabilities(deviceId?: string | null): Promise<DacCapabilities> {
    return invoke<DacCapabilities>('player_probe_dac_capabilities', {
      deviceId: deviceId ?? null,
    });
  },

  playerSetChannelGuard(enabled: boolean): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_channel_guard', { enabled });
  },

  playerSetReleaseExclusiveOnPause(enabled: boolean): Promise<PlaybackState> {
    return invoke<PlaybackState>('player_set_release_exclusive_on_pause', { enabled });
  },

  audioSampleLevelPhase(positionSecs?: number | null): Promise<StereoTelemetrySnapshot> {
    return invoke<StereoTelemetrySnapshot>('audio_sample_level_phase', {
      positionSecs: positionSecs ?? null,
    });
  },

  async playerPlayTracks(tracks: LocalTrack[], startIndex = 0): Promise<PlaybackState> {
    if (!tracks || tracks.length === 0) {
      return this.playerGetState();
    }
    const clampedStart = Math.max(
      0,
      Math.min(tracks.length - 1, Math.floor(startIndex || 0)),
    );
    await this.playerClearQueue();
    if (clampedStart === 0) {
      return this.playerAppendQueue(
        tracks.map((t) => t.id),
        tracks,
      );
    }
    const tailFromStart = tracks.slice(clampedStart);
    const headBeforeStart = tracks.slice(0, clampedStart);
    let state = await this.playerAppendQueue(
      tailFromStart.map((t) => t.id),
      tailFromStart,
    );
    state = await this.playerAppendQueue(
      headBeforeStart.map((t) => t.id),
      headBeforeStart,
    );
    const tailLen = tailFromStart.length;
    for (let i = 0; i < headBeforeStart.length; i += 1) {
      state = await this.playerMoveQueueItem(tailLen + i, i);
    }
    return state;
  },

  playerQueueNext(
    trackIds?: string[] | null,
    tracks?: LocalTrack[] | null,
  ): Promise<PlaybackState> {
    const resolvedIds =
      trackIds && trackIds.length > 0 ? trackIds : (tracks ?? []).map((t) => t.id);
    return this.playerPlayNext(resolvedIds, tracks ?? null);
  },

  playerQueueAppend(
    trackIds?: string[] | null,
    tracks?: LocalTrack[] | null,
  ): Promise<PlaybackState> {
    const resolvedIds =
      trackIds && trackIds.length > 0 ? trackIds : (tracks ?? []).map((t) => t.id);
    return this.playerAppendQueue(resolvedIds, tracks ?? null);
  },

  // --- Physical Optical Drive Transport ---
  opticalGetStatus(forceReprobe = false): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_get_status', { forceReprobe });
  },

  opticalSelectDrive(driveLetter: string): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_select_drive', { driveLetter });
  },

  opticalEjectDisc(driveLetter?: string | null): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_eject_disc', {
      driveLetter: driveLetter ?? null,
    });
  },

  opticalLoadTray(driveLetter?: string | null): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_load_tray', {
      driveLetter: driveLetter ?? null,
    });
  },

  opticalGetPlayableTracks(trackNumbers?: number[] | null): Promise<LocalTrack[]> {
    return invoke<LocalTrack[]>('optical_get_playable_tracks', {
      trackNumbers: trackNumbers ?? null,
    });
  },

  opticalUpdateDiscMeta(input: OpticalUpdateMetaRequest): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_update_disc_meta', { input });
  },

  opticalRefreshOnlineCover(force = true): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_refresh_online_cover', { force });
  },

  opticalSetCoverUrl(discId: string, imageUrl: string): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_set_cover_url', { discId, imageUrl });
  },

  opticalSetCoverFile(discId: string, sourceFilePath: string): Promise<OpticalDiscSnapshot> {
    return invoke<OpticalDiscSnapshot>('optical_set_cover_file', {
      discId,
      sourceFilePath,
    });
  },

  opticalStartRip(request: OpticalRipRequest): Promise<OpticalRipResult> {
    return invoke<OpticalRipResult>('optical_start_rip', { request });
  },

  opticalCancelRip(): Promise<boolean> {
    return invoke<boolean>('optical_cancel_rip');
  },

  // --- SACD ISO & CUE Lossless Reference Tools ---
  sacdInspectIso(isoPath: string): Promise<SacdIsoInfo> {
    return invoke<SacdIsoInfo>('sacd_inspect_iso', { isoPath });
  },

  sacdExtractDsf(
    isoPath: string,
    outputDir?: string | null,
    trackNumbers?: number[] | null,
  ): Promise<SacdExportResult> {
    return invoke<SacdExportResult>('sacd_extract_dsf', {
      isoPath,
      outputDir: outputDir ?? null,
      trackNumbers: trackNumbers ?? null,
    });
  },

  sacdCancelExtract(): Promise<void> {
    return invoke<void>('sacd_cancel_extract');
  },

  cuePreviewSplit(cuePath: string): Promise<CueSplitPreview> {
    return invoke<CueSplitPreview>('cue_preview_split', { cuePath });
  },

  cueExecuteSplit(
    cuePath: string,
    outputDir?: string | null,
    autoImport?: boolean,
  ): Promise<CueSplitResult> {
    return invoke<CueSplitResult>('cue_execute_split', {
      cuePath,
      outputDir: outputDir ?? null,
      autoImport: autoImport ?? true,
    });
  },

  cueCancelSplit(): Promise<void> {
    return invoke<void>('cue_cancel_split');
  },

  // --- Master Reference A/B Comparator ---
  abCompareGetState(): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_get_state');
  },

  abCompareSetSlot(slot: 'A' | 'B', trackId: string): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_set_slot', { slot, trackId });
  },

  abCompareSwitch(targetSlot?: string | null): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_switch', {
      targetSlot: targetSlot ?? null,
    });
  },

  abCompareSetBlindMode(blind: boolean, reveal?: boolean): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_set_blind_mode', {
      blind,
      reveal: reveal ?? false,
    });
  },

  abCompareClear(): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_clear');
  },

  abCompareStartAbx(targetTrials?: number | null): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_start_abx', {
      targetTrials: targetTrials ?? null,
    });
  },

  abCompareListenAbx(target: 'A' | 'B' | 'X'): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_listen_abx', { target });
  },

  abCompareSubmitAbxGuess(guess: 'A' | 'B'): Promise<AbCompareState> {
    return invoke<AbCompareState>('ab_compare_submit_abx_guess', { guess });
  },

  // --- Catalog Batch Enqueue & Mini Transport Window ---
  catalogEnqueueBatch(
    albumIds: string[],
    targetDir?: string | null,
    syncToDap?: boolean,
  ): Promise<BatchEnqueueResult> {
    return invoke<BatchEnqueueResult>('catalog_enqueue_batch', {
      albumIds,
      targetDir: targetDir ?? null,
      syncToDap: syncToDap ?? false,
    });
  },

  windowSetMiniMode(mini: boolean): Promise<boolean> {
    return invoke<boolean>('window_set_mini_mode', { mini });
  },

  windowStartDragging(): Promise<void> {
    return invoke<void>('window_start_dragging');
  },

  // --- Portable Player / DAP ---
  dapListDevices(): Promise<DapDeviceInfo[]> {
    return invoke<DapDeviceInfo[]>('dap_list_devices');
  },

  dapGetSnapshot(): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_get_snapshot');
  },

  dapSelectDevice(deviceId: string): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_select_device', { deviceId });
  },

  dapScanLibrary(deviceId?: string | null): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_scan_library', {
      deviceId: deviceId ?? null,
    });
  },

  dapFixUsbConflict(): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_fix_usb_conflict');
  },

  dapBindCustomFolder(folderPath: string): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_bind_custom_folder', { folderPath });
  },

  dapUnbindCustomFolder(folderPath: string): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_unbind_custom_folder', { folderPath });
  },

  dapBrowseFolder(
    deviceId: string,
    storageId: string,
    parentObjectId?: string | null,
  ): Promise<DapFolderEntry[]> {
    return invoke<DapFolderEntry[]>('dap_browse_folder', {
      deviceId,
      storageId,
      parentObjectId: parentObjectId ?? null,
    });
  },

  dapCreateFolder(
    deviceId: string,
    storageId: string,
    parentObjectId: string | null,
    folderName: string,
  ): Promise<DapFolderEntry> {
    return invoke<DapFolderEntry>('dap_create_folder', {
      deviceId,
      storageId,
      parentObjectId,
      folderName,
    });
  },

  dapUpdateTrack(req: DapUpdateTrackRequest): Promise<DapModifyResult> {
    return invoke<DapModifyResult>('dap_update_track', { req });
  },

  dapUpdateAlbum(req: DapUpdateAlbumRequest): Promise<DapModifyResult> {
    return invoke<DapModifyResult>('dap_update_album', { req });
  },

  dapDeleteItems(req: DapDeleteRequest): Promise<DapDeleteResult> {
    return invoke<DapDeleteResult>('dap_delete_items', { req });
  },

  dapSyncToPlayer(req: DapSyncRequest): Promise<DapSyncResult> {
    return invoke<DapSyncResult>('dap_sync_to_player', { req });
  },

  dapPlayTrack(deviceId: string, trackId: string): Promise<PlaybackState> {
    return invoke<PlaybackState>('dap_play_track', { deviceId, trackId });
  },

  dapPlayAlbum(
    deviceId: string,
    albumId: string,
    startTrackId?: string | null,
  ): Promise<PlaybackState> {
    return invoke<PlaybackState>('dap_play_album', {
      deviceId,
      albumId,
      startTrackId: startTrackId ?? null,
    });
  },

  dapPlayQueue(
    deviceId: string,
    trackIds: string[],
    startTrackId: string,
  ): Promise<PlaybackState> {
    return invoke<PlaybackState>('dap_play_queue', {
      deviceId,
      trackIds,
      startTrackId,
    });
  },

  dapSetAlbumCover(
    deviceId: string,
    albumId: string,
    opts: { imageUrl?: string | null; sourceFilePath?: string | null; embedToTracks: boolean },
  ): Promise<AlbumCoverUpdateResult> {
    return invoke<AlbumCoverUpdateResult>('dap_set_album_cover', {
      deviceId,
      albumId,
      imageUrl: opts.imageUrl ?? null,
      sourceFilePath: opts.sourceFilePath ?? null,
      embedToTracks: opts.embedToTracks,
    });
  },

  dapGetCacheStats(): Promise<DapCacheStats> {
    return invoke<DapCacheStats>('dap_get_cache_stats');
  },

  dapClearCache(): Promise<DapCacheStats> {
    return invoke<DapCacheStats>('dap_clear_cache');
  },

  dapImportToLocal(deviceId: string, objectIds: string[]): Promise<DapImportToLocalResult> {
    return invoke<DapImportToLocalResult>('dap_import_to_local', {
      deviceId,
      objectIds,
    });
  },

  dapCleanJunkFiles(deviceId: string): Promise<DapJunkCleanupResult> {
    return invoke<DapJunkCleanupResult>('dap_clean_junk_files', { deviceId });
  },

  dapTriggerEnrich(deviceId?: string | null, forceOnlineCovers = false): Promise<void> {
    return invoke<void>('dap_trigger_enrich', {
      deviceId: deviceId ?? null,
      forceOnlineCovers,
    });
  },

  dapCancelJunkCleanup(): Promise<void> {
    return invoke<void>('dap_cancel_junk_cleanup');
  },

  dapComputeDiff(preferredStorageId?: string | null): Promise<DapDiffSummary> {
    return invoke<DapDiffSummary>('dap_compute_diff', {
      preferredStorageId: preferredStorageId ?? null,
    });
  },

  dapBatchSyncAlbums(
    albumIds: string[],
    opts?: {
      deviceId?: string | null;
      storageId?: string | null;
      targetRootDir?: string | null;
      overwriteExisting?: boolean;
    },
  ): Promise<DapBatchResult> {
    return invoke<DapBatchResult>('dap_batch_sync_albums', {
      albumIds,
      deviceId: opts?.deviceId ?? null,
      storageId: opts?.storageId ?? null,
      targetRootDir: opts?.targetRootDir ?? null,
      overwriteExisting: opts?.overwriteExisting ?? false,
    });
  },

  dapBatchImportItems(
    deviceId: string,
    objectIds: string[],
    destDir: string,
  ): Promise<DapBatchResult> {
    return invoke<DapBatchResult>('dap_batch_import_items', { deviceId, objectIds, destDir });
  },

  dapBatchUpdateAlbumsArtist(req: DapBatchTagRequest): Promise<DapBatchResult> {
    return invoke<DapBatchResult>('dap_batch_update_albums_artist', { req });
  },

  dapCancelBatch(): Promise<void> {
    return invoke<void>('dap_cancel_batch');
  },

  dapScanFullDedup: (deviceId?: string | null, includeSimilar = true) =>
    invoke<DapFullDedupReport>('dap_scan_full_dedup', {
      deviceId: deviceId ?? null,
      includeSimilar,
    }),

  dapExecuteDedupCleanup: (request: DapDedupCleanupRequest) =>
    invoke<DapDedupCleanupResult>('dap_execute_dedup_cleanup', { request }),

  dapSearchPrecisionCovers: (
    deviceId: string,
    albumId: string | null,
    artist: string,
    album: string,
    customQuery?: string | null,
  ) =>
    invoke<OnlineCoverCandidate[]>('dap_search_precision_covers', {
      deviceId,
      albumId,
      artist,
      album,
      customQuery: customQuery ?? null,
    }),

  dapRematchAlbumCover: (
    deviceId: string,
    albumId: string,
    writeToDeviceFolder = true,
    embedToTracks = false,
  ) =>
    invoke<AlbumCoverUpdateResult>('dap_rematch_album_cover', {
      deviceId,
      albumId,
      writeToDeviceFolder,
      embedToTracks,
    }),

  dapBatchRematchCovers: (request: DapBatchCoverRematchRequest) =>
    invoke<BatchCoverRematchSummary>('dap_batch_rematch_covers', { request }),

  dapCancelCoverRematch: () => invoke<boolean>('dap_cancel_cover_rematch'),

  dapDiscoverLanDevices(): Promise<LanDiscoveredDap[]> {
    return invoke<LanDiscoveredDap[]>('dap_discover_lan_devices');
  },

  dapPairLanDevice(req: LanPairRequest): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_pair_lan_device', { req });
  },

  dapDisconnectLanDevice(deviceId: string): Promise<DapLibrarySnapshot> {
    return invoke<DapLibrarySnapshot>('dap_disconnect_lan_device', { deviceId });
  },

  dapSyncPlaylistToPlayer(
    playlistId: string,
    deviceId?: string | null,
  ): Promise<DapSyncResult> {
    return invoke<DapSyncResult>('dap_sync_playlist_to_player', {
      playlistId,
      deviceId: deviceId ?? null,
    });
  },

  dapLoadLanAlbumTracks(deviceId: string, albumId: string): Promise<DapTrack[]> {
    return invoke<DapTrack[]>('dap_load_lan_album_tracks', { deviceId, albumId });
  },

  dapSyncFavoritesWithPlayer(deviceId?: string | null): Promise<LanFavoritesSyncResult> {
    return invoke<LanFavoritesSyncResult>('dap_sync_favorites_with_player', {
      deviceId: deviceId ?? null,
    });
  },

  dapRemoteSendTransport(
    command: LanTransportCommand,
    deviceId?: string | null,
  ): Promise<LanNowPlayingSnapshot> {
    return invoke<LanNowPlayingSnapshot>('dap_remote_send_transport', {
      command,
      deviceId: deviceId ?? null,
    });
  },

  dapSyncJournalWithPlayer(deviceId?: string | null): Promise<JournalSyncResult> {
    return invoke<JournalSyncResult>('dap_sync_journal_with_player', {
      deviceId: deviceId ?? null,
    });
  },

  dapRemoteGetLyrics(
    trackId: string,
    deviceId?: string | null,
  ): Promise<RemoteLyricsResponse> {
    return invoke<RemoteLyricsResponse>('dap_remote_get_lyrics', {
      trackId,
      deviceId: deviceId ?? null,
    });
  },

  dapRemoteGetBooklet(
    albumId: string,
    deviceId?: string | null,
  ): Promise<RemoteBookletCatalog> {
    return invoke<RemoteBookletCatalog>('dap_remote_get_booklet', {
      albumId,
      deviceId: deviceId ?? null,
    });
  },

  // --- PC LAN Media Server ---
  pcLanGetStatus(): Promise<PcLanServerStatus> {
    return invoke<PcLanServerStatus>('pc_lan_get_status');
  },

  pcLanSetEnabled(enabled: boolean): Promise<PcLanServerStatus> {
    return invoke<PcLanServerStatus>('pc_lan_set_enabled', { enabled });
  },

  pcLanRegeneratePin(): Promise<PcLanServerStatus> {
    return invoke<PcLanServerStatus>('pc_lan_regenerate_pin');
  },

  // --- Seamless LAN Handoff ---
  handoffGetPlayerNowPlaying(deviceId?: string | null): Promise<LanNowPlayingSnapshot> {
    return invoke<LanNowPlayingSnapshot>('handoff_get_player_now_playing', {
      deviceId: deviceId ?? null,
    });
  },

  handoffPushToPlayer(deviceId?: string | null): Promise<LanHandoffResult> {
    return invoke<LanHandoffResult>('handoff_push_to_player', {
      deviceId: deviceId ?? null,
    });
  },

  handoffPullFromPlayer(deviceId?: string | null): Promise<LanHandoffResult> {
    return invoke<LanHandoffResult>('handoff_pull_from_player', {
      deviceId: deviceId ?? null,
    });
  },

  // --- Settings, Backup & System ---
  settingsGet(): Promise<AppSettings> {
    return invoke<AppSettings>('settings_get');
  },

  settingsSave(settings: AppSettings): Promise<AppSettings> {
    return invoke<AppSettings>('settings_save', { settings });
  },

  systemOpenFolder(path: string): Promise<void> {
    return invoke<void>('system_open_folder', { path });
  },

  systemOpenFile(path: string): Promise<void> {
    return invoke<void>('system_open_file', { path });
  },

  systemSetMediaKeys(enabled: boolean): Promise<boolean> {
    return invoke<boolean>('system_set_media_keys', { enabled });
  },

  backupExportBundle(destPath: string): Promise<number> {
    return invoke<number>('backup_export_bundle', { destPath });
  },

  backupImportBundle(srcPath: string): Promise<BackupRestoreSummary> {
    return invoke<BackupRestoreSummary>('backup_import_bundle', { srcPath });
  },

  journalExportSnapshot(destPath: string): Promise<JournalExportResult> {
    return invoke<JournalExportResult>('journal_export_snapshot', { destPath });
  },

  journalImportSnapshot(srcPath: string): Promise<JournalMergeSummary> {
    return invoke<JournalMergeSummary>('journal_import_snapshot', { srcPath });
  },

  updaterCheck(): Promise<AppUpdateCheckResult> {
    return invoke<AppUpdateCheckResult>('updater_check');
  },

  updaterCheckAndInstall(): Promise<AppUpdateCheckResult> {
    return invoke<AppUpdateCheckResult>('updater_check_and_install');
  },

  // --- Event Subscriptions ---
  onPipelineUpdated(
    handler: (payload: PipelineUpdatedEvent | DownloadTask) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<PipelineUpdatedEvent | DownloadTask>(
      TAURI_EVENTS.PIPELINE_UPDATED,
      (event) => handler(event.payload),
    );
  },

  onPlayerState(handler: (state: PlaybackState) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<PlaybackState>(TAURI_EVENTS.PLAYER_STATE, (event) => handler(event.payload));
  },

  onPlayerProgress(cb: (ev: PlaybackProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<PlaybackProgressEvent>(TAURI_EVENTS.PLAYER_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onNewReleases(handler: (notice: NewReleaseNotice) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<NewReleaseNotice>(TAURI_EVENTS.SITE_NEW_RELEASES, (event) =>
      handler(event.payload),
    );
  },

  onBaiduOAuthUpdated(handler: (status: BaiduAuthStatus) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<BaiduAuthStatus>(TAURI_EVENTS.BAIDU_OAUTH_UPDATED, (event) =>
      handler(event.payload),
    );
  },

  onDapStatusChanged(handler: (event: DapStatusEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapStatusEvent>(TAURI_EVENTS.DAP_STATUS_CHANGED, (event) =>
      handler(event.payload),
    );
  },

  onDapLibraryUpdated(handler: (snapshot: DapLibrarySnapshot) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapLibrarySnapshot>(TAURI_EVENTS.DAP_LIBRARY_UPDATED, (event) =>
      handler(event.payload),
    );
  },

  onDapEnrichProgress(cb: (ev: DapEnrichProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapEnrichProgressEvent>(TAURI_EVENTS.DAP_ENRICH_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onDapSyncProgress(handler: (progress: DapSyncProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapSyncProgressEvent>(TAURI_EVENTS.DAP_SYNC_PROGRESS, (event) =>
      handler(event.payload),
    );
  },

  onDapJunkProgress(cb: (payload: DapJunkProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<Partial<DapJunkProgressEvent>>(TAURI_EVENTS.DAP_JUNK_PROGRESS, (event) => {
      const raw = event.payload ?? {};
      const deleted = Number(raw.deleted ?? raw.deletedCount ?? 0) || 0;
      const failed = Number(raw.failed ?? 0) || 0;
      const total = Number(raw.total ?? 0) || 0;
      const done =
        typeof raw.done === 'number' && Number.isFinite(raw.done) ? raw.done : deleted + failed;
      const progress =
        typeof raw.progress === 'number' && Number.isFinite(raw.progress)
          ? raw.progress
          : total > 0
            ? Math.min(100, Math.max(0, (done / total) * 100))
            : raw.running
              ? 0
              : 100;
      cb({
        running: Boolean(raw.running),
        deleted,
        total,
        failed,
        cancelled: Boolean(raw.cancelled),
        message: typeof raw.message === 'string' ? raw.message : '',
        deviceId: raw.deviceId,
        done,
        deletedCount: deleted,
        progress,
      });
    });
  },

  onDapCacheProgress(cb: (payload: DapCacheProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapCacheProgressEvent>(TAURI_EVENTS.DAP_CACHE_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onLibraryAutoRefreshed(cb: () => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<unknown>(TAURI_EVENTS.LIBRARY_AUTO_REFRESHED, () => cb());
  },

  onLibraryCoverUpdated(
    handler: (result: AlbumCoverUpdateResult) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<AlbumCoverUpdateResult>(TAURI_EVENTS.LIBRARY_COVER_UPDATED, (event) =>
      handler(event.payload),
    );
  },

  onLibraryCoverProgress(
    handler: (progress: CoverAutoProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<CoverAutoProgressEvent>(TAURI_EVENTS.LIBRARY_COVER_PROGRESS, (event) =>
      handler(event.payload),
    );
  },

  onLibraryCoverRematchProgress(
    handler: (progress: CoverRematchProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<CoverRematchProgressEvent>(
      TAURI_EVENTS.LIBRARY_COVER_REMATCH_PROGRESS,
      (event) => handler(event.payload),
    );
  },

  onLibraryDedupProgress(
    handler: (progress: DedupScanProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DedupScanProgressEvent>(TAURI_EVENTS.LIBRARY_DEDUP_PROGRESS, (event) =>
      handler(event.payload),
    );
  },

  onLibraryScanProgress(
    handler: (progress: LibraryScanProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<LibraryScanProgressEvent>(TAURI_EVENTS.LIBRARY_SCAN_PROGRESS, (event) =>
      handler(event.payload),
    );
  },

  onUpdaterProgress(
    handler: (progress: AppUpdateProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<AppUpdateProgressEvent>(TAURI_EVENTS.UPDATER_PROGRESS, (event) =>
      handler(event.payload),
    );
  },

  onPlayerError(handler: (message: string) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<string>(TAURI_EVENTS.PLAYER_ERROR, (event) => handler(event.payload));
  },

  onSacdExportProgress(cb: (ev: SacdExportProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<SacdExportProgressEvent>(TAURI_EVENTS.SACD_EXPORT_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onCueSplitProgress(cb: (ev: CueSplitProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<CueSplitProgressEvent>(TAURI_EVENTS.CUE_SPLIT_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onCatalogBatchProgress(cb: (ev: BatchEnqueueProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<BatchEnqueueProgressEvent>(TAURI_EVENTS.CATALOG_BATCH_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onBatchPurityProgress(cb: (ev: BatchPurityProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<BatchPurityProgressEvent>(
      TAURI_EVENTS.LIBRARY_BATCH_PURITY_PROGRESS,
      (event) => cb(event.payload),
    );
  },

  onDapBatchProgress(cb: (ev: DapBatchProgressEvent) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<DapBatchProgressEvent>(TAURI_EVENTS.DAP_BATCH_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onOpticalStatusChanged(
    handler: (snapshot: OpticalDiscSnapshot) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<OpticalDiscSnapshot>(TAURI_EVENTS.OPTICAL_STATUS_CHANGED, (event) =>
      handler(event.payload),
    );
  },

  onOpticalRipProgress(
    cb: (ev: OpticalRipProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<OpticalRipProgressEvent>(TAURI_EVENTS.OPTICAL_RIP_PROGRESS, (event) =>
      cb(event.payload),
    );
  },

  onRepackageProgress(
    cb: (event: RepackageProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<RepackageProgressEvent>('library:repackage-progress', (e) => cb(e.payload));
  },

  onIntegrityProgress(
    cb: (event: IntegrityProgressEvent) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return Promise.resolve(() => {});
    return listen<IntegrityProgressEvent>('library:integrity-progress', (e) => cb(e.payload));
  },
};
