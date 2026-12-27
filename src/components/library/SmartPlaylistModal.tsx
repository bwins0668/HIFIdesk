import React, { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Check, Loader2, SlidersHorizontal, X } from 'lucide-react';
import type {
  SmartPlaylistRecord,
  SmartPlaylistRules,
  SmartPlaylistUpsertRequest,
} from '../../types/ipc';
import { useAppStore } from '../../store/useAppStore';

export interface SmartPlaylistModalProps {
  open: boolean;
  editingPlaylist: SmartPlaylistRecord | null;
  onClose: () => void;
  onSaved?: (saved: SmartPlaylistRecord) => void;
}

const FORMAT_OPTIONS = ['FLAC', 'WAV', 'AIFF', 'DSD', 'SACD', 'ALAC'] as const;

const SAMPLE_RATE_OPTIONS: ReadonlyArray<{ value: number | null; label: string }> = [
  { value: null, label: '不限' },
  { value: 48000, label: '48k' },
  { value: 96000, label: '96k' },
  { value: 192000, label: '192k' },
  { value: 2822400, label: 'DSD' },
];

const BIT_DEPTH_OPTIONS: ReadonlyArray<{ value: number | null; label: string }> = [
  { value: null, label: '不限' },
  { value: 24, label: '24-bit' },
];

const MIN_DR_OPTIONS: ReadonlyArray<{ value: number | null; label: string }> = [
  { value: null, label: '不限' },
  { value: 10, label: 'DR10+' },
  { value: 12, label: 'DR12+' },
  { value: 14, label: 'DR14+' },
];

type SmartSortOrder = 'recent' | 'drDesc' | 'qualityDesc' | 'mostPlayed';

const SORT_OPTIONS: ReadonlyArray<{ value: SmartSortOrder; label: string }> = [
  { value: 'recent', label: '最近添加' },
  { value: 'drDesc', label: 'DR 从高到低' },
  { value: 'qualityDesc', label: '规格从高到低' },
  { value: 'mostPlayed', label: '播放次数' },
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

function normalizeSortOrder(raw?: string | null): SmartSortOrder {
  if (raw === 'drDesc' || raw === 'qualityDesc' || raw === 'mostPlayed' || raw === 'recent') {
    return raw;
  }
  return 'recent';
}

function normalizeSampleRate(raw?: number | null): number | null {
  if (!raw || !Number.isFinite(raw) || raw <= 0) return null;
  if (raw >= 2822400) return 2822400;
  if (raw >= 192000) return 192000;
  if (raw >= 96000) return 96000;
  if (raw >= 48000) return 48000;
  return null;
}

function normalizeMinBitDepth(raw?: number | null): number | null {
  if (!raw || !Number.isFinite(raw)) return null;
  return raw >= 24 ? 24 : null;
}

function normalizeMinDr(raw?: number | null): number | null {
  if (!raw || !Number.isFinite(raw) || raw <= 0) return null;
  if (raw >= 14) return 14;
  if (raw >= 12) return 12;
  if (raw >= 10) return 10;
  return null;
}

export const SmartPlaylistModal: React.FC<SmartPlaylistModalProps> = ({
  open,
  editingPlaylist,
  onClose,
  onSaved,
}) => {
  const upsertSmartPlaylist = useAppStore((s) => s.upsertSmartPlaylist);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const mountedRef = useRef(true);

  const [name, setName] = useState('');
  const [formats, setFormats] = useState<string[]>([]);
  const [minSampleRate, setMinSampleRate] = useState<number | null>(null);
  const [minBitDepth, setMinBitDepth] = useState<number | null>(null);
  const [minDr, setMinDr] = useState<number | null>(null);
  const [composerKeyword, setComposerKeyword] = useState('');
  const [labelKeyword, setLabelKeyword] = useState('');
  const [yearFromText, setYearFromText] = useState('');
  const [yearToText, setYearToText] = useState('');
  const [favoritesOnly, setFavoritesOnly] = useState(false);
  const [unplayedOnly, setUnplayedOnly] = useState(false);
  const [sortOrder, setSortOrder] = useState<SmartSortOrder>('recent');
  const [validationError, setValidationError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (!open) return;
    if (editingPlaylist) {
      const r = editingPlaylist.rules ?? {};
      setName(editingPlaylist.name || '');
      setFormats(
        Array.isArray(r.formats)
          ? r.formats
              .map((f) => f.trim().toUpperCase())
              .filter((f) => (FORMAT_OPTIONS as readonly string[]).includes(f))
          : [],
      );
      setMinSampleRate(normalizeSampleRate(r.minSampleRate));
      setMinBitDepth(normalizeMinBitDepth(r.minBitDepth));
      setMinDr(normalizeMinDr(r.minDr));
      setComposerKeyword(r.composerKeyword?.trim() || '');
      setLabelKeyword(r.labelKeyword?.trim() || '');
      setYearFromText(r.yearFrom && r.yearFrom > 0 ? String(r.yearFrom) : '');
      setYearToText(r.yearTo && r.yearTo > 0 ? String(r.yearTo) : '');
      setFavoritesOnly(Boolean(r.favoritesOnly));
      setUnplayedOnly(Boolean(r.unplayedOnly));
      setSortOrder(normalizeSortOrder(editingPlaylist.sortOrder));
    } else {
      setName('');
      setFormats([]);
      setMinSampleRate(null);
      setMinBitDepth(null);
      setMinDr(null);
      setComposerKeyword('');
      setLabelKeyword('');
      setYearFromText('');
      setYearToText('');
      setFavoritesOnly(false);
      setUnplayedOnly(false);
      setSortOrder('recent');
    }
    setValidationError(null);
    setSaving(false);
  }, [open, editingPlaylist]);

  useEffect(() => {
    if (!open) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (!isTopMostModal(modalRef.current)) return;
      e.preventDefault();
      e.stopPropagation();
      if (!saving) {
        onClose();
      }
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [open, saving, onClose]);

  const toggleFormat = (fmt: string) => {
    setFormats((prev) =>
      prev.includes(fmt) ? prev.filter((item) => item !== fmt) : [...prev, fmt],
    );
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving) return;

    const trimmedName = name.trim();
    if (!trimmedName) {
      setValidationError('请输入专题名称');
      return;
    }

    const parseYearInput = (raw: string): number | null | 'invalid' => {
      const cleaned = raw.trim();
      if (!cleaned) return null;
      if (!/^\d{4}$/.test(cleaned)) return 'invalid';
      const num = Number.parseInt(cleaned, 10);
      if (!Number.isFinite(num) || num < 1800 || num > 2100) return 'invalid';
      return num;
    };

    const parsedYearFrom = parseYearInput(yearFromText);
    if (parsedYearFrom === 'invalid') {
      setValidationError('起始年份格式无效，请输入 4 位年份（例如 1958）');
      return;
    }
    const parsedYearTo = parseYearInput(yearToText);
    if (parsedYearTo === 'invalid') {
      setValidationError('结束年份格式无效，请输入 4 位年份（例如 2025）');
      return;
    }
    if (parsedYearFrom !== null && parsedYearTo !== null && parsedYearFrom > parsedYearTo) {
      setValidationError('起始年份不能大于结束年份');
      return;
    }

    setValidationError(null);
    setSaving(true);

    const rules: SmartPlaylistRules = {
      formats,
      minSampleRate,
      minBitDepth,
      minDr,
      masterHiresOrDsd: false,
      composerKeyword: composerKeyword.trim() || null,
      labelKeyword: labelKeyword.trim() || null,
      yearFrom: parsedYearFrom,
      yearTo: parsedYearTo,
      favoritesOnly,
      unplayedOnly,
    };

    const req: SmartPlaylistUpsertRequest = {
      id: editingPlaylist?.id ?? null,
      name: trimmedName,
      rules,
      sortOrder,
    };

    try {
      const saved = await upsertSmartPlaylist(req);
      if (!mountedRef.current) return;
      if (saved) {
        onSaved?.(saved);
        onClose();
      }
    } finally {
      if (mountedRef.current) {
        setSaving(false);
      }
    }
  };

  if (!open || typeof document === 'undefined') return null;

  const isEditing = Boolean(editingPlaylist);

  return createPortal(
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-labelledby="smart-playlist-modal-title"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !saving) {
          onClose();
        }
      }}
    >
      <form
        onSubmit={(e) => void handleSubmit(e)}
        className="w-full max-w-[560px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.07] shadow-2xl overflow-hidden"
      >
        {/* Header */}
        <div className="px-5 py-4 border-b border-white/[0.07] bg-[#0C0D10]/70 flex items-center justify-between gap-3 shrink-0">
          <div className="flex items-center gap-2.5 min-w-0">
            <SlidersHorizontal className="w-4 h-4 text-[#D4A853] shrink-0" />
            <div className="min-w-0">
              <h3
                id="smart-playlist-modal-title"
                className="text-[15px] font-semibold text-[#ECEEF2] leading-snug truncate"
              >
                {isEditing ? '编辑动态专题' : '新建动态专题'}
              </h3>
              <p className="text-[12px] text-[#9BA1AE] leading-tight mt-0.5">
                按规格、动态范围、作曲家与厂牌自动匹配本地曲库
              </p>
            </div>
          </div>

          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            aria-label="关闭动态专题编辑框"
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors disabled:opacity-40 shrink-0"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Form Body */}
        <div className="p-5 space-y-4 overflow-y-auto">
          {validationError && (
            <div className="px-3.5 py-2.5 rounded-lg bg-rose-500/10 border border-rose-500/25 text-[12px] text-rose-200">
              {validationError}
            </div>
          )}

          {/* Collection Name */}
          <div className="space-y-1.5">
            <label
              htmlFor="smart-playlist-name-input"
              className="block text-[12px] font-medium text-[#ECEEF2]"
            >
              专题名称
            </label>
            <input
              id="smart-playlist-name-input"
              type="text"
              autoFocus
              value={name}
              disabled={saving}
              onChange={(e) => {
                setName(e.target.value);
                if (validationError) setValidationError(null);
              }}
              placeholder="例如：ECM 高动态爵士、24/96 古典精选"
              className="w-full px-3 py-2 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[13px] text-[#ECEEF2] placeholder:text-[#636978]"
            />
          </div>

          {/* Audio Formats Multi-Select Pills */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[12px] font-medium text-[#ECEEF2]">音频格式</span>
              <span className="text-[11px] text-[#636978]">
                {formats.length === 0 ? '不限格式' : `已选 ${formats.length} 项`}
              </span>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              {FORMAT_OPTIONS.map((fmt) => {
                const active = formats.includes(fmt);
                return (
                  <button
                    key={fmt}
                    type="button"
                    disabled={saving}
                    onClick={() => toggleFormat(fmt)}
                    aria-pressed={active}
                    className={`px-3 py-1.5 rounded-lg border text-[12px] font-mono tabular-nums font-medium transition-colors disabled:opacity-50 ${
                      active
                        ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#D4A853]'
                        : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.14]'
                    }`}
                  >
                    {fmt}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Minimum Sample Rate */}
          <div className="space-y-1.5">
            <span className="block text-[12px] font-medium text-[#ECEEF2]">最低采样率</span>
            <div className="grid grid-cols-5 gap-1.5">
              {SAMPLE_RATE_OPTIONS.map((opt) => {
                const active = minSampleRate === opt.value;
                return (
                  <button
                    key={opt.label}
                    type="button"
                    disabled={saving}
                    onClick={() => setMinSampleRate(opt.value)}
                    aria-pressed={active}
                    className={`py-1.5 rounded-lg border text-[12px] font-mono tabular-nums font-medium transition-colors disabled:opacity-50 ${
                      active
                        ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#D4A853]'
                        : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.14]'
                    }`}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Minimum Bit Depth & Minimum DR */}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <div className="space-y-1.5">
              <span className="block text-[12px] font-medium text-[#ECEEF2]">最低位深</span>
              <div className="grid grid-cols-2 gap-1.5">
                {BIT_DEPTH_OPTIONS.map((opt) => {
                  const active = minBitDepth === opt.value;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      disabled={saving}
                      onClick={() => setMinBitDepth(opt.value)}
                      aria-pressed={active}
                      className={`py-1.5 rounded-lg border text-[12px] font-mono tabular-nums font-medium transition-colors disabled:opacity-50 ${
                        active
                          ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#D4A853]'
                          : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.14]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="space-y-1.5">
              <span className="block text-[12px] font-medium text-[#ECEEF2]">最低 DR</span>
              <div className="grid grid-cols-4 gap-1.5">
                {MIN_DR_OPTIONS.map((opt) => {
                  const active = minDr === opt.value;
                  return (
                    <button
                      key={opt.label}
                      type="button"
                      disabled={saving}
                      onClick={() => setMinDr(opt.value)}
                      aria-pressed={active}
                      className={`py-1.5 rounded-lg border text-[11px] font-mono tabular-nums font-medium transition-colors disabled:opacity-50 ${
                        active
                          ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#D4A853]'
                          : 'bg-[#161920] border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.14]'
                      }`}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          {/* Composer & Label Keywords */}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <div className="space-y-1.5">
              <label
                htmlFor="smart-playlist-composer-input"
                className="block text-[12px] font-medium text-[#ECEEF2]"
              >
                作曲家关键字
              </label>
              <input
                id="smart-playlist-composer-input"
                type="text"
                value={composerKeyword}
                disabled={saving}
                onChange={(e) => setComposerKeyword(e.target.value)}
                placeholder="例如 Bach、Mahler、肖邦"
                className="w-full px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>

            <div className="space-y-1.5">
              <label
                htmlFor="smart-playlist-label-input"
                className="block text-[12px] font-medium text-[#ECEEF2]"
              >
                厂牌关键字
              </label>
              <input
                id="smart-playlist-label-input"
                type="text"
                value={labelKeyword}
                disabled={saving}
                onChange={(e) => setLabelKeyword(e.target.value)}
                placeholder="例如 ECM、Decca、DG、Blue Note"
                className="w-full px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2] placeholder:text-[#636978]"
              />
            </div>
          </div>

          {/* Year Range & Sort Order */}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <div className="space-y-1.5">
              <span className="block text-[12px] font-medium text-[#ECEEF2]">年份区间</span>
              <div className="flex items-center gap-2">
                <input
                  type="text"
                  inputMode="numeric"
                  maxLength={4}
                  value={yearFromText}
                  disabled={saving}
                  onChange={(e) => {
                    setYearFromText(e.target.value.replace(/[^\d]/g, ''));
                    if (validationError) setValidationError(null);
                  }}
                  placeholder="起（如 1958）"
                  aria-label="起始年份"
                  className="w-full px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978] placeholder:font-sans"
                />
                <span className="text-[12px] text-[#636978] shrink-0">~</span>
                <input
                  type="text"
                  inputMode="numeric"
                  maxLength={4}
                  value={yearToText}
                  disabled={saving}
                  onChange={(e) => {
                    setYearToText(e.target.value.replace(/[^\d]/g, ''));
                    if (validationError) setValidationError(null);
                  }}
                  placeholder="止（如 2025）"
                  aria-label="结束年份"
                  className="w-full px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono tabular-nums text-[#ECEEF2] placeholder:text-[#636978] placeholder:font-sans"
                />
              </div>
            </div>

            <div className="space-y-1.5">
              <label
                htmlFor="smart-playlist-sort-select"
                className="block text-[12px] font-medium text-[#ECEEF2]"
              >
                排序方式
              </label>
              <select
                id="smart-playlist-sort-select"
                value={sortOrder}
                disabled={saving}
                onChange={(e) => setSortOrder(normalizeSortOrder(e.target.value))}
                className="w-full px-3 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] focus:border-[#D4A853]/60 focus:outline-none text-[12px] text-[#ECEEF2]"
              >
                {SORT_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value} className="bg-[#121419] text-[#ECEEF2]">
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          {/* Favorites & Unplayed Checkboxes */}
          <div className="pt-1 flex flex-wrap items-center gap-4">
            <label className="inline-flex items-center gap-2 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={favoritesOnly}
                disabled={saving}
                onChange={(e) => setFavoritesOnly(e.target.checked)}
                className="sr-only"
              />
              <span
                className={`w-4 h-4 rounded border flex items-center justify-center transition-colors ${
                  favoritesOnly
                    ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                    : 'bg-[#0C0D10] border-white/20 text-transparent'
                }`}
              >
                <Check className="w-3 h-3 stroke-[3]" />
              </span>
              <span className="text-[12px] text-[#ECEEF2]">仅收藏</span>
            </label>

            <label className="inline-flex items-center gap-2 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={unplayedOnly}
                disabled={saving}
                onChange={(e) => setUnplayedOnly(e.target.checked)}
                className="sr-only"
              />
              <span
                className={`w-4 h-4 rounded border flex items-center justify-center transition-colors ${
                  unplayedOnly
                    ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                    : 'bg-[#0C0D10] border-white/20 text-transparent'
                }`}
              >
                <Check className="w-3 h-3 stroke-[3]" />
              </span>
              <span className="text-[12px] text-[#ECEEF2]">仅未播放</span>
            </label>
          </div>
        </div>

        {/* Footer */}
        <div className="px-5 py-3.5 border-t border-white/[0.07] bg-[#0C0D10]/70 flex items-center justify-end gap-2 shrink-0">
          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            className="px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-[#ECEEF2] border border-white/[0.07] text-[12px] font-medium transition-colors disabled:opacity-40"
          >
            取消
          </button>
          <button
            type="submit"
            disabled={saving || !name.trim()}
            className="px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
          >
            {saving ? (
              <Loader2 className="w-3.5 h-3.5 animate-spin" />
            ) : (
              <Check className="w-3.5 h-3.5" />
            )}
            <span>{saving ? '保存中...' : isEditing ? '保存规则' : '创建专题'}</span>
          </button>
        </div>
      </form>
    </div>,
    document.body,
  );
};
