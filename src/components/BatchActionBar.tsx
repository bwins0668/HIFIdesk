import React, { useEffect, useState } from 'react';
import { Loader2 } from 'lucide-react';
import { useAppStore } from '../store/useAppStore';

export interface BatchActionItem {
  key: string;
  label: string;
  icon?: React.ComponentType<{ className?: string }>;
  tone?: 'primary' | 'default' | 'danger';
  disabled?: boolean;
  loading?: boolean;
  title?: string;
  confirmMessage?: string;
  onClick: () => void;
}

export interface BatchActionBarProps {
  count: number;
  unitLabel?: string; // default '项'
  summaryText?: string;
  allSelected?: boolean;
  onToggleSelectAll?: () => void;
  onInvertSelection?: () => void;
  onClear: () => void;
  actions: readonly BatchActionItem[];
  className?: string;
}

function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (target.isContentEditable) return true;
  return false;
}

export const BatchActionBar: React.FC<BatchActionBarProps> = ({
  count,
  unitLabel = '项',
  summaryText,
  allSelected,
  onToggleSelectAll,
  onInvertSelection,
  onClear,
  actions,
  className,
}) => {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const abCompareStaged = useAppStore((s) => Boolean(s.abCompare.slotA || s.abCompare.slotB));
  const isAbDockVisible = abCompareActive || abCompareStaged;
  const [confirmingKey, setConfirmingKey] = useState<string | null>(null);

  useEffect(() => {
    if (count <= 0 && confirmingKey !== null) {
      setConfirmingKey(null);
    }
  }, [count, confirmingKey]);

  useEffect(() => {
    if (count <= 0) return;

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (isTypingTarget(e.target)) return;
      const st = useAppStore.getState();
      if (
        st.queueDrawerOpen ||
        st.nowPlayingOpen ||
        st.detailOpen ||
        document.querySelector(
          '[data-top-modal="true"], [role="dialog"], [aria-modal="true"], .fixed.inset-0:not(.pointer-events-none)',
        )
      ) {
        return;
      }

      e.preventDefault();
      e.stopPropagation();
      if (confirmingKey !== null) {
        setConfirmingKey(null);
      } else {
        onClear();
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [count, confirmingKey, onClear]);

  if (count <= 0) {
    return null;
  }

  const activeConfirmKey =
    confirmingKey &&
    actions.some(
      (action) =>
        action.key === confirmingKey &&
        !action.disabled &&
        !action.loading &&
        Boolean(action.confirmMessage),
    )
      ? confirmingKey
      : null;

  const trimmedSummary = summaryText?.trim();
  const hasCustomPosition = Boolean(
    className && /\b(static|sticky|relative|fixed|bottom-|top-)\b/.test(className),
  );
  const dockPositionClass = hasCustomPosition
    ? ''
    : `fixed left-[260px] right-6 z-30 transition-[bottom] duration-200 ${
        isAbDockVisible ? 'bottom-[148px]' : 'bottom-[92px]'
      } `;

  return (
    <div
      role="region"
      aria-label="批量操作栏"
      className={`${dockPositionClass}rounded-xl bg-[#121419]/[0.97] backdrop-blur-xl border border-[#D4A853]/30 shadow-[0_12px_32px_rgba(0,0,0,0.55)] px-4 py-2.5 flex flex-wrap items-center justify-between gap-3${
        className ? ` ${className}` : ''
      }`}
    >
      {/* Left: Selection telemetry pill + quick selection controls */}
      <div className="flex flex-wrap items-center gap-2 min-w-0">
        <span className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-[#D4A853]/[0.14] border border-[#D4A853]/35 text-[#D4A853] text-[12px] font-medium tabular-nums whitespace-nowrap">
          <span>已选</span>
          <span className="font-mono font-semibold tabular-nums">{count}</span>
          <span>{unitLabel}</span>
        </span>

        {trimmedSummary && (
          <span className="px-1 text-[12px] font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
            {trimmedSummary}
          </span>
        )}

        <span
          className="h-3.5 w-px bg-white/[0.08] mx-0.5 shrink-0"
          aria-hidden="true"
        />

        {onToggleSelectAll && (
          <button
            type="button"
            onClick={onToggleSelectAll}
            aria-pressed={Boolean(allSelected)}
            className={`px-2 py-1 rounded-md text-[12px] font-medium transition-colors whitespace-nowrap ${
              allSelected
                ? 'text-[#D4A853] bg-[#D4A853]/[0.1] hover:bg-[#D4A853]/[0.16]'
                : 'text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05]'
            }`}
          >
            {allSelected ? '取消全选' : '全选'}
          </button>
        )}

        {onInvertSelection && (
          <button
            type="button"
            onClick={onInvertSelection}
            className="px-2 py-1 rounded-md text-[12px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] transition-colors whitespace-nowrap"
          >
            反选
          </button>
        )}

        <button
          type="button"
          onClick={() => {
            setConfirmingKey(null);
            onClear();
          }}
          className="px-2 py-1 rounded-md text-[12px] font-medium text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.05] transition-colors whitespace-nowrap"
        >
          取消选择 (Esc)
        </button>
      </div>

      {/* Right: Batch action cluster with inline two-step confirmation chips */}
      {actions.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5">
          {actions.map((action) => {
            const tone = action.tone ?? 'default';
            const isDisabled = Boolean(action.disabled || action.loading);
            const hasConfirm = Boolean(action.confirmMessage);

            if (activeConfirmKey === action.key) {
              const promptLabel =
                action.confirmMessage?.trim() || `确认${action.label}？`;
              const isDangerConfirm = tone === 'danger';

              return (
                <div
                  key={action.key}
                  role="group"
                  aria-label={promptLabel}
                  className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-[#161920] border text-[12px] ${
                    isDangerConfirm
                      ? 'border-rose-500/35 text-rose-200'
                      : 'border-[#D4A853]/40 text-[#ECEEF2]'
                  }`}
                >
                  <span className="font-medium whitespace-nowrap">
                    {promptLabel}
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      setConfirmingKey(null);
                      action.onClick();
                    }}
                    className={`px-2 py-0.5 rounded-md text-[12px] font-semibold transition-colors whitespace-nowrap ${
                      isDangerConfirm
                        ? 'bg-rose-500/20 text-rose-200 border border-rose-500/35 hover:bg-rose-500/30'
                        : 'bg-[#D4A853] text-[#111215] hover:bg-[#DFB968]'
                    }`}
                  >
                    确认
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmingKey(null)}
                    className="px-2 py-0.5 rounded-md text-[12px] font-medium bg-white/[0.05] text-[#9BA1AE] border border-white/[0.08] hover:text-[#ECEEF2] hover:bg-white/[0.1] transition-colors whitespace-nowrap"
                  >
                    取消
                  </button>
                </div>
              );
            }

            const toneClasses =
              tone === 'primary'
                ? 'bg-[#D4A853] text-[#111215] hover:bg-[#DFB968] font-semibold'
                : tone === 'danger'
                  ? 'bg-rose-500/[0.12] bg-rose-500/12 text-rose-300 border border-rose-500/30 hover:bg-rose-500/20 font-medium'
                  : 'bg-white/[0.05] text-[#ECEEF2] border border-white/[0.08] hover:bg-white/[0.1] font-medium';

            const Icon = action.icon;

            return (
              <button
                key={action.key}
                type="button"
                disabled={isDisabled}
                title={action.title ?? action.label}
                onClick={() => {
                  if (isDisabled) return;
                  if (hasConfirm) {
                    setConfirmingKey(action.key);
                  } else {
                    setConfirmingKey(null);
                    action.onClick();
                  }
                }}
                className={`h-[30px] px-2.5 rounded-lg text-[12px] inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:pointer-events-none ${toneClasses}`}
              >
                {action.loading ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin shrink-0" />
                ) : Icon ? (
                  <Icon className="w-3.5 h-3.5 shrink-0" />
                ) : null}
                <span>{action.label}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
};

export default BatchActionBar;
