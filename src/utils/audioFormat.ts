const AUDIO_BACKEND_PREFIX_RE = /^(wasapi|openal|sdl|coreaudio|alsa|pulse)\//i;

const RAW_GUID_PATTERNS: readonly RegExp[] = [
  /^\{[0-9a-f.-]+\}(\.\{[0-9a-f-]+\})?$/i,
  /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i,
  /\{[0-9a-f]{8}\.[0-9a-f]{4}\./i,
];

interface EditionRule {
  readonly badge: string;
  readonly pattern: RegExp;
  readonly redundantInBadge?: RegExp;
}

const EDITION_RULES: readonly EditionRule[] = [
  {
    badge: 'SHM-SACD',
    pattern: /(?<![a-z0-9])shm[\s_-]?sacd(?![a-z0-9])/i,
    redundantInBadge: /shm[\s_-]?sacd/i,
  },
  {
    badge: 'SACD',
    pattern: /(?<![a-z0-9])sacd(?![a-z0-9])/i,
  },
  {
    badge: 'XRCD24',
    pattern: /(?<![a-z0-9])xrcd[\s_-]?24(?![a-z0-9])/i,
    redundantInBadge: /xrcd[\s_-]?24/i,
  },
  {
    badge: 'XRCD',
    pattern: /(?<![a-z0-9])xrcd(?![a-z0-9])/i,
  },
  {
    badge: 'K2HD',
    pattern: /(?<![a-z0-9])k2hd(?![a-z0-9])/i,
  },
  {
    badge: 'SHM-CD',
    pattern: /(?<![a-z0-9])shm[\s_-]?cd(?![a-z0-9])/i,
    redundantInBadge: /shm[\s_-]?cd/i,
  },
  {
    badge: 'MQA',
    pattern: /(?<![a-z0-9])mqa(?![a-z0-9])/i,
  },
  {
    badge: 'JP首版',
    pattern:
      /日本?首版|日版首版|(?<![a-z0-9])jp[\s._-]?(?:1st|first)(?:[\s._-]*press(?:ing)?)?(?![a-z0-9])/i,
    redundantInBadge:
      /jp\s*首版|日本?首版|日版首版|(?<![a-z0-9])jp[\s._-]?(?:1st|first)(?![a-z0-9])/i,
  },
  {
    badge: '首版',
    pattern: /首版|(?<![a-z0-9])(?:1st|first)[\s._-]*press(?:ing)?(?![a-z0-9])/i,
    redundantInBadge:
      /首版|(?<![a-z0-9])(?:1st|first)[\s._-]*press(?:ing)?(?![a-z0-9])/i,
  },
  {
    badge: '母带版',
    pattern:
      /母带版|[[(（【]\s*母带\s*[\])）】]|[[(（【][^\]）)】]*?(?<![a-z0-9])master(?![a-z0-9])[^\]）)】]*?[\])）】]|(?<![a-z0-9])(?:studio|original|analog|tape|hi-?res|hd|24[\s/-]*(?:44|48|88|96|176|192|352|384))[\s._-]+master(?![a-z0-9])|(?<![a-z0-9])master[\s._-]+(?:edition|tape|recording|version|release)(?![a-z0-9])/i,
    redundantInBadge: /母带|(?<![a-z0-9])master(?![a-z0-9])/i,
  },
  {
    badge: 'AIFF',
    pattern: /(?<![a-z0-9])aiff(?![a-z0-9])/i,
  },
  {
    badge: 'DSD256',
    pattern: /(?<![a-z0-9])dsd[\s_-]?256(?![a-z0-9])/i,
    redundantInBadge: /dsd[\s_-]?256/i,
  },
  {
    badge: 'DSD128',
    pattern: /(?<![a-z0-9])dsd[\s_-]?128(?![a-z0-9])/i,
    redundantInBadge: /dsd[\s_-]?128/i,
  },
  {
    badge: '24-192',
    pattern: /(?<![a-z0-9])24[\s_-]*(?:bit)?[\s/_-]+192(?:\s*k(?:hz)?)?(?![a-z0-9])/i,
    redundantInBadge: /24\s*(?:bit)?\s*[/_ -]\s*192(?:\s*k(?:hz)?)?/i,
  },
  {
    badge: '24-96',
    pattern: /(?<![a-z0-9])24[\s_-]*(?:bit)?[\s/_-]+96(?:\s*k(?:hz)?)?(?![a-z0-9])/i,
    redundantInBadge: /24\s*(?:bit)?\s*[/_ -]\s*96(?:\s*k(?:hz)?)?/i,
  },
];

function extractPathBasename(pathOrName?: string | null): string {
  if (!pathOrName) return '';
  const trimmed = pathOrName.trim().replace(/[\\/]+$/, '');
  if (!trimmed) return '';
  const parts = trimmed.split(/[\\/]+/);
  return parts[parts.length - 1] ?? '';
}

export function isRawDeviceGuid(raw?: string | null): boolean {
  if (!raw) return false;
  const stripped = raw.trim().replace(AUDIO_BACKEND_PREFIX_RE, '').trim();
  return RAW_GUID_PATTERNS.some((pattern) => pattern.test(stripped));
}

export function formatFriendlyDeviceName(raw?: string | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.toLowerCase() === 'auto') return null;
  const stripped = trimmed.replace(AUDIO_BACKEND_PREFIX_RE, '').trim();
  if (!stripped || stripped.toLowerCase() === 'auto' || isRawDeviceGuid(stripped)) {
    return null;
  }
  return stripped;
}

export function sanitizeFallbackReason(raw?: string | null): string | null {
  if (!raw || !raw.trim()) return null;
  const cleaned = raw
    .replace(
      /(wasapi|openal|sdl|coreaudio|alsa|pulse)\/\{[0-9a-f.-]+\}(\.\{[0-9a-f-]+\})?/gi,
      '指定音频设备',
    )
    .replace(/\{[0-9a-f.-]+\}\.\{[0-9a-f-]+\}/gi, '指定音频设备')
    .replace(
      /\{?[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\}?/gi,
      '指定音频设备',
    )
    .trim();
  return cleaned || null;
}

export function formatRateLabel(sampleRate?: number | null): string | null {
  if (!sampleRate || !Number.isFinite(sampleRate) || sampleRate <= 0) return null;
  if (sampleRate >= 2_800_000) {
    return `${(sampleRate / 1_000_000).toFixed(1)} MHz`;
  }
  if (sampleRate % 1000 === 0) {
    return `${sampleRate / 1000} kHz`;
  }
  return `${(sampleRate / 1000).toFixed(1)} kHz`;
}

export function extractAlbumEditionTag(
  title?: string | null,
  folderPathOrName?: string | null,
  formatBadge?: string | null,
): string | null {
  const folderBasename = extractPathBasename(folderPathOrName);
  const cleanTitle = (title ?? '').trim();
  const haystack = [folderBasename, cleanTitle].filter(Boolean).join(' ');
  if (!haystack) return null;

  const badge = (formatBadge ?? '').trim();
  const badgeLower = badge.toLowerCase();

  for (const rule of EDITION_RULES) {
    if (!rule.pattern.test(haystack)) continue;
    if (
      badgeLower &&
      (badgeLower.includes(rule.badge.toLowerCase()) ||
        (rule.redundantInBadge ? rule.redundantInBadge.test(badge) : false))
    ) {
      continue;
    }
    return rule.badge;
  }

  return null;
}

export const TOP_MODAL_SELECTOR =
  '[data-top-modal="true"], [role="dialog"][aria-modal="true"]' as const;

export interface CueTrackTimingLike {
  cuePath?: string | null;
  startSecs?: number | null;
  endSecs?: number | null;
  durationSecs?: number | null;
}

export function isVirtualCueTrack(track?: CueTrackTimingLike | null): boolean {
  const raw = track?.cuePath?.trim();
  if (!raw) return false;
  return !raw.toLowerCase().startsWith('sacd-iso://');
}

export function resolveEffectiveTrackDuration(
  track?: CueTrackTimingLike | null,
  reportedDurationSecs?: number | null,
  isAudition = false,
): number {
  const safeReported =
    typeof reportedDurationSecs === 'number' &&
    Number.isFinite(reportedDurationSecs) &&
    reportedDurationSecs > 0
      ? reportedDurationSecs
      : 0;

  if (isAudition || !track) {
    return safeReported;
  }

  const safeTrackDur =
    typeof track.durationSecs === 'number' &&
    Number.isFinite(track.durationSecs) &&
    track.durationSecs > 0
      ? track.durationSecs
      : 0;
  const safeStart =
    typeof track.startSecs === 'number' &&
    Number.isFinite(track.startSecs) &&
    track.startSecs > 0
      ? track.startSecs
      : 0;
  const hasValidEnd =
    typeof track.endSecs === 'number' &&
    Number.isFinite(track.endSecs) &&
    track.endSecs > safeStart;
  const cueSpan = hasValidEnd ? (track.endSecs as number) - safeStart : 0;

  if (isVirtualCueTrack(track)) {
    if (cueSpan > 0) {
      return safeTrackDur > 0 ? Math.min(safeTrackDur, cueSpan) : cueSpan;
    }
    if (safeTrackDur > 0) {
      return safeTrackDur;
    }
    return safeReported;
  }

  if (cueSpan > 0 && safeTrackDur <= 0 && safeReported <= 0) {
    return cueSpan;
  }

  return safeReported || safeTrackDur;
}

export function clampTrackSeekPosition(
  targetSecs: number,
  effectiveDurationSecs: number,
  strictZeroWhenUnknown = false,
): number {
  if (!Number.isFinite(targetSecs) || targetSecs <= 0) {
    return 0;
  }
  if (Number.isFinite(effectiveDurationSecs) && effectiveDurationSecs > 0) {
    return Math.min(effectiveDurationSecs, Math.max(0, targetSecs));
  }
  if (strictZeroWhenUnknown) {
    return 0;
  }
  return Math.max(0, targetSecs);
}

const GRACEFUL_STOP_TIMER_MINUTES: Record<string, number> = {
  timer15: 15,
  timer30: 30,
  timer60: 60,
  timer90: 90,
};

export function formatGracefulStopLabel(
  mode?: string | null,
  targetAt?: number | null,
  waitTrackEnd?: boolean,
): string | null {
  const normalized = (mode ?? '').trim();
  if (!normalized || normalized === 'off') return null;
  if (normalized === 'afterTrack') return '本曲后停';
  if (normalized === 'afterAlbum') return '本专后停';

  const fallbackMinutes = GRACEFUL_STOP_TIMER_MINUTES[normalized];
  if (fallbackMinutes !== undefined) {
    if (typeof targetAt === 'number' && Number.isFinite(targetAt) && targetAt > 0) {
      const targetSecs = targetAt > 1e12 ? targetAt / 1000 : targetAt;
      const remainingSecs = Math.ceil(targetSecs - Date.now() / 1000);
      if (remainingSecs <= 0) {
        return waitTrackEnd === false ? '00:00' : '待曲终停';
      }
      const mins = Math.floor(remainingSecs / 60);
      const secs = remainingSecs % 60;
      return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
    }
    return `${fallbackMinutes} 分钟`;
  }

  return null;
}
