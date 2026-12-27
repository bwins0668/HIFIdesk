import React, { useState } from 'react';
import { ArrowLeftRight, Eye, EyeOff, GitCompare, RotateCcw, X } from 'lucide-react';
import { formatDuration } from '../api/tauri';
import { useAppStore } from '../store/useAppStore';
import type { LocalTrack } from '../types/ipc';
import {
  clampTrackSeekPosition,
  resolveEffectiveTrackDuration,
} from '../utils/audioFormat';

interface AbCompareSlotView {
  track: LocalTrack;
  editionLabel: string;
  specBadge: string;
  ramReady: boolean;
}

function buildSlotLabel(slot: AbCompareSlotView, preferEdition: boolean): string {
  const title = slot.track?.title?.trim() ?? '';
  const edition = slot.editionLabel?.trim() ?? '';
  if (preferEdition && edition) {
    return edition;
  }
  if (title && edition) {
    if (edition.toLowerCase().includes(title.toLowerCase())) {
      return edition;
    }
    if (title.toLowerCase().includes(edition.toLowerCase())) {
      return title;
    }
    return `${title} · ${edition}`;
  }
  return edition || title || '未命名曲目';
}

function buildSlotTooltip(
  slotKey: 'A' | 'B',
  slot: AbCompareSlotView,
  canSwitch: boolean,
  revealedChannel: 'X' | 'Y' | null,
): string {
  const parts = [`[${slotKey} 版]`];
  if (revealedChannel) {
    parts.push(`(原盲听通道 ${revealedChannel})`);
  }
  if (slot.track?.title?.trim()) {
    parts.push(slot.track.title.trim());
  }
  if (slot.track?.artist?.trim()) {
    parts.push(slot.track.artist.trim());
  }
  if (slot.editionLabel?.trim()) {
    parts.push(slot.editionLabel.trim());
  }
  if (slot.specBadge?.trim()) {
    parts.push(slot.specBadge.trim());
  }
  if (slot.ramReady) {
    parts.push('已预载至内存');
  }
  if (!canSwitch) {
    parts.push('等待选择另一对比版本');
  }
  return parts.join(' · ');
}

function formatPValue(pValue: number | null | undefined): string {
  if (pValue == null || !Number.isFinite(pValue)) return '';
  if (pValue < 0.001) return `p = ${pValue.toFixed(4)}`;
  return `p = ${pValue.toFixed(3)}`;
}

const AbLockedTimeChip = React.memo(() => {
  const positionSecs = useAppStore((s) => s.playbackProgress.positionSecs);
  const progressDurationSecs = useAppStore((s) => s.playbackProgress.durationSecs);
  const currentTrack = useAppStore((s) => s.playback.currentTrack);
  const isAudition = useAppStore((s) => s.playback.isAudition);

  const effectiveDuration = resolveEffectiveTrackDuration(
    currentTrack,
    progressDurationSecs,
    isAudition,
  );
  const clampedPos = clampTrackSeekPosition(positionSecs, effectiveDuration);

  return (
    <span
      title="时间轴同步位置"
      className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0"
    >
      {formatDuration(clampedPos)}
    </span>
  );
});
AbLockedTimeChip.displayName = 'AbLockedTimeChip';

export const AbCompareBar: React.FC = () => {
  const abCompare = useAppStore((s) => s.abCompare);
  const switchAbCompare = useAppStore((s) => s.switchAbCompare);
  const setAbCompareBlindMode = useAppStore((s) => s.setAbCompareBlindMode);
  const startAbxCompare = useAppStore((s) => s.startAbxCompare);
  const listenAbxCompare = useAppStore((s) => s.listenAbxCompare);
  const submitAbxGuess = useAppStore((s) => s.submitAbxGuess);
  const clearAbCompare = useAppStore((s) => s.clearAbCompare);
  const openEditionDiffModal = useAppStore((s) => s.openEditionDiffModal);

  const [selectedTrials, setSelectedTrials] = useState<5 | 10>(5);
  const [busyAction, setBusyAction] = useState<
    'switch' | 'blind' | 'reveal' | 'abxStart' | 'abxListen' | 'abxGuess' | 'abxExit' | 'clear' | null
  >(null);

  if (!abCompare || (!abCompare.active && !abCompare.slotA && !abCompare.slotB)) {
    return null;
  }

  const slotA = abCompare.slotA;
  const slotB = abCompare.slotB;
  const bothReady = Boolean(slotA && slotB);
  const isAbxActive = Boolean(abCompare.abxActive);
  const isAbxCompleted = Boolean(abCompare.abxCompleted);
  const isBlindMasked = Boolean(!isAbxActive && abCompare.blindMode && !abCompare.blindRevealed);
  const isBlindRevealed = Boolean(!isAbxActive && abCompare.blindMode && abCompare.blindRevealed);

  const currentSlotUpper = (abCompare.currentSlot || '').toUpperCase();
  const displayChannelUpper = (abCompare.displayChannel || '').toUpperCase();
  const abxListeningUpper = (abCompare.abxListeningTarget || '').toUpperCase();
  const activeBlindChannel: 'X' | 'Y' | '' =
    displayChannelUpper === 'X' || displayChannelUpper === 'Y'
      ? displayChannelUpper
      : abCompare.blindSwapped
        ? currentSlotUpper === 'A'
          ? 'Y'
          : currentSlotUpper === 'B'
            ? 'X'
            : ''
        : currentSlotUpper === 'A'
          ? 'X'
          : currentSlotUpper === 'B'
            ? 'Y'
            : '';

  const sameTrackTitle = Boolean(
    slotA?.track?.title &&
      slotB?.track?.title &&
      slotA.track.title.trim().toLowerCase() === slotB.track.title.trim().toLowerCase(),
  );

  const handleSwitch = async (targetSlot?: 'A' | 'B' | 'X' | 'Y') => {
    if (!bothReady || busyAction !== null) return;
    setBusyAction('switch');
    try {
      await switchAbCompare(targetSlot);
    } finally {
      setBusyAction(null);
    }
  };

  const handleToggleBlind = async () => {
    if ((!bothReady && !abCompare.blindMode) || busyAction !== null) return;
    setBusyAction('blind');
    try {
      await setAbCompareBlindMode(!abCompare.blindMode, false);
    } finally {
      setBusyAction(null);
    }
  };

  const handleRevealBlind = async () => {
    if (!isBlindMasked || busyAction !== null) return;
    setBusyAction('reveal');
    try {
      await setAbCompareBlindMode(true, true);
    } finally {
      setBusyAction(null);
    }
  };

  const handleStartAbx = async (trials?: number) => {
    if (!bothReady || busyAction !== null) return;
    setBusyAction('abxStart');
    try {
      await startAbxCompare(trials ?? selectedTrials);
    } finally {
      setBusyAction(null);
    }
  };

  const handleListenAbx = async (target: 'A' | 'B' | 'X') => {
    if (!isAbxActive || busyAction !== null) return;
    setBusyAction('abxListen');
    try {
      await listenAbxCompare(target);
    } finally {
      setBusyAction(null);
    }
  };

  const handleSubmitAbxGuess = async (guess: 'A' | 'B') => {
    if (!isAbxActive || isAbxCompleted || busyAction !== null) return;
    setBusyAction('abxGuess');
    try {
      await submitAbxGuess(guess);
    } finally {
      setBusyAction(null);
    }
  };

  const handleExitAbx = async () => {
    if (busyAction !== null) return;
    setBusyAction('abxExit');
    try {
      await setAbCompareBlindMode(false, false);
    } finally {
      setBusyAction(null);
    }
  };

  const handleClear = async () => {
    if (busyAction !== null) return;
    setBusyAction('clear');
    try {
      await clearAbCompare();
    } finally {
      setBusyAction(null);
    }
  };

  const handleOpenEditionDiff = () => {
    if (!slotA || !slotB) return;
    openEditionDiffModal({
      trackAId: slotA.track.id,
      fileAPath: slotA.track.filePath,
      labelA: slotA.editionLabel,
      trackBId: slotB.track.id,
      fileBPath: slotB.track.filePath,
      labelB: slotB.editionLabel,
    });
  };

  const renderTrialCountToggle = () => (
    <div
      role="radiogroup"
      aria-label="ABX 测试轮数"
      className="h-[30px] inline-flex items-center p-0.5 rounded-lg bg-[#0C0D10] border border-white/[0.08] shrink-0"
    >
      {([5, 10] as const).map((count) => {
        const active = selectedTrials === count;
        return (
          <button
            key={count}
            type="button"
            role="radio"
            aria-checked={active}
            disabled={busyAction !== null}
            onClick={() => setSelectedTrials(count)}
            className={`px-2 h-full rounded-md text-[11px] font-mono tabular-nums font-medium transition-colors disabled:opacity-50 whitespace-nowrap ${
              active
                ? 'bg-[#161920] text-[#D4A853]'
                : 'text-[#9BA1AE] hover:text-[#ECEEF2]'
            }`}
          >
            {count} 轮
          </button>
        );
      })}
    </div>
  );

  // ============================================================================
  // Mode 2: Double-Blind ABX Bar (Compact Single-Row Layout)
  // ============================================================================
  if (isAbxActive) {
    const targetTrials = abCompare.abxTargetTrials || selectedTrials;
    const currentTrial = Math.min(targetTrials, Math.max(1, abCompare.abxTrialIndex || 1));
    const completedTrials = abCompare.abxCompletedTrials || 0;
    const correctCount = abCompare.abxCorrectCount || 0;
    const pValueText = formatPValue(abCompare.abxPValue);
    const verdictLabel = (abCompare.abxVerdictLabel || '').trim();
    const abxHistory = Array.isArray(abCompare.abxHistory) ? abCompare.abxHistory : [];
    const verdictToneClass =
      abCompare.abxPValue != null && abCompare.abxPValue < 0.05
        ? 'text-emerald-300'
        : abCompare.abxPValue != null && abCompare.abxPValue < 0.1
          ? 'text-amber-300'
          : 'text-[#9BA1AE]';

    const refSlotTooltip = (target: 'A' | 'B' | 'X') => {
      if (target === 'X') {
        return '试听未知样本 X（隐藏版本与规格）';
      }
      const slot = target === 'A' ? slotA : slotB;
      if (!slot) return `试听参考 ${target}`;
      const label = buildSlotLabel(slot, sameTrackTitle);
      return `试听参考 ${target} · ${label}${slot.specBadge ? ` · ${slot.specBadge}` : ''}`;
    };

    return (
      <section
        aria-label="盲听 ABX 控制条"
        className="shrink-0 select-none bg-[#121419] border-t border-white/[0.08] px-5 py-2 flex items-center justify-between gap-3"
      >
        {/* Left: ABX Counter + 0.0 dB + Live Hit Count + Locked Time */}
        <div className="flex items-center gap-2 shrink-0 min-w-0">
          <span className="text-[12px] font-medium text-[#D4A853] whitespace-nowrap">
            盲听 ABX
          </span>
          <span className="text-[#636978] text-[11px]">·</span>
          <span className="text-[12px] font-mono tabular-nums text-[#ECEEF2] whitespace-nowrap">
            {isAbxCompleted
              ? `已完成 ${completedTrials} / ${targetTrials}`
              : `第 ${currentTrial} / ${targetTrials} 轮`}
          </span>
          <span className="text-[#636978] text-[11px]">·</span>
          <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
            0.0 dB
          </span>
          {!isAbxCompleted && (
            <>
              <span className="text-[#636978] text-[11px]">·</span>
              <span className="text-[11px] font-mono tabular-nums text-[#9BA1AE] whitespace-nowrap">
                命中 {correctCount} / {completedTrials}
              </span>
              <span className="text-[#636978] text-[11px] hidden xl:inline">·</span>
              <span className="hidden xl:inline-flex">
                <AbLockedTimeChip />
              </span>
            </>
          )}
        </div>

        {/* Center: Active Listening & Guess Controls OR Completed Statistical Summary */}
        {!isAbxCompleted ? (
          <div className="flex-1 min-w-0 flex items-center justify-center gap-2">
            <div className="inline-flex items-center gap-1.5">
              {(['A', 'B', 'X'] as const).map((target) => {
                const isListening = abxListeningUpper === target;
                return (
                  <button
                    key={target}
                    type="button"
                    disabled={busyAction !== null}
                    aria-pressed={isListening}
                    title={refSlotTooltip(target)}
                    onClick={() => void handleListenAbx(target)}
                    className={`h-[30px] px-3 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-50 ${
                      isListening
                        ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#ECEEF2]'
                        : 'bg-[#161920] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
                    }`}
                  >
                    <span
                      className={`inline-flex items-center justify-center w-[18px] h-[18px] rounded text-[11px] font-mono font-semibold shrink-0 ${
                        isListening
                          ? 'bg-[#D4A853] text-[#111215]'
                          : 'bg-white/[0.07] text-[#9BA1AE]'
                      }`}
                    >
                      {target}
                    </span>
                    <span>试听 {target}</span>
                  </button>
                );
              })}
            </div>

            <span className="h-4 w-px bg-white/[0.08] shrink-0" />

            <div className="inline-flex items-center gap-1.5">
              {(['A', 'B'] as const).map((guess) => (
                <button
                  key={guess}
                  type="button"
                  disabled={busyAction !== null}
                  onClick={() => void handleSubmitAbxGuess(guess)}
                  title={`提交本轮判定：X 为 ${guess} 版`}
                  className="h-[30px] px-3 rounded-lg border border-white/[0.1] bg-[#161920] hover:bg-[#D4A853]/15 hover:border-[#D4A853]/40 text-[#ECEEF2] text-[12px] font-medium whitespace-nowrap transition-colors disabled:opacity-50"
                >
                  判定 X = {guess}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div className="flex-1 min-w-0 flex items-center justify-center gap-2.5 overflow-hidden">
            <span className="text-[12px] font-mono tabular-nums font-medium text-[#ECEEF2] whitespace-nowrap shrink-0">
              命中 {correctCount} / {completedTrials}
              {pValueText ? ` · ${pValueText}` : ''}
            </span>
            {verdictLabel && (
              <>
                <span className="text-[#636978] text-[11px] shrink-0">·</span>
                <span className={`text-[12px] font-medium whitespace-nowrap shrink-0 ${verdictToneClass}`}>
                  {verdictLabel}
                </span>
              </>
            )}
            {abxHistory.length > 0 && (
              <div className="hidden lg:flex items-center gap-1 min-w-0 overflow-x-auto">
                <span className="text-[#636978] text-[11px] mr-0.5 shrink-0">·</span>
                {abxHistory.map((rec) => (
                  <span
                    key={rec.trialIndex}
                    title={`第 ${rec.trialIndex} 轮：判定 ${rec.guessSlot} / 实际 ${rec.actualSlot}（${rec.correct ? '命中' : '未中'}）`}
                    className={`px-1.5 py-0.5 rounded bg-[#0C0D10] border border-white/[0.07] font-mono text-[11px] tabular-nums shrink-0 ${
                      rec.correct ? 'text-emerald-300' : 'text-[#636978]'
                    }`}
                  >
                    {rec.trialIndex}:{rec.correct ? '✓' : '×'}
                  </span>
                ))}
              </div>
            )}
          </div>
        )}

        {/* Right: Restart / Return to A/B / Close */}
        <div className="flex items-center gap-1.5 shrink-0">
          {isAbxCompleted && (
            <>
              {renderTrialCountToggle()}
              <button
                type="button"
                disabled={busyAction !== null}
                onClick={() => void handleStartAbx(selectedTrials)}
                title={`重新开始 ${selectedTrials} 轮盲听 ABX`}
                className="h-[30px] px-2.5 rounded-lg border border-[#D4A853]/35 bg-[#D4A853]/15 hover:bg-[#D4A853]/25 text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40"
              >
                <RotateCcw className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                <span>再来一轮</span>
              </button>
              {bothReady && (
                <button
                  type="button"
                  disabled={busyAction !== null}
                  onClick={handleOpenEditionDiff}
                  title="对比当前 A/B 版本的动态范围、有效位深与频谱曲线"
                  className="h-[30px] px-2.5 rounded-lg border border-white/[0.08] bg-[#161920] hover:bg-[#2DD4BF]/12 hover:border-[#2DD4BF]/40 text-[#ECEEF2] hover:text-[#2DD4BF] text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40"
                >
                  <GitCompare className="w-3.5 h-3.5 text-[#2DD4BF] shrink-0" />
                  <span>声学对比</span>
                </button>
              )}
            </>
          )}

          <button
            type="button"
            disabled={busyAction !== null}
            onClick={() => void handleExitAbx()}
            title="返回常规 A/B 对比模式"
            className="h-[30px] px-2.5 rounded-lg border border-white/[0.08] bg-[#161920] hover:border-white/[0.16] text-[#9BA1AE] hover:text-[#ECEEF2] text-[12px] font-medium whitespace-nowrap transition-colors disabled:opacity-40"
          >
            返回 A/B
          </button>

          <button
            type="button"
            onClick={() => void handleClear()}
            disabled={busyAction !== null}
            title="退出 A/B 对比"
            aria-label="退出 A/B 对比"
            className="w-[30px] h-[30px] rounded-lg border border-white/[0.08] bg-[#161920] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16] inline-flex items-center justify-center transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      </section>
    );
  }

  // ============================================================================
  // Mode 1: Direct A/B Compare & Blind X/Y (with ABX Launch Controls)
  // ============================================================================
  const renderNormalSlotButton = (slotKey: 'A' | 'B', slot: AbCompareSlotView | null) => {
    const isActive = currentSlotUpper === slotKey;
    const revealedChannel: 'X' | 'Y' | null = isBlindRevealed
      ? slotKey === 'A'
        ? abCompare.blindSwapped
          ? 'Y'
          : 'X'
        : abCompare.blindSwapped
          ? 'X'
          : 'Y'
      : null;

    if (!slot) {
      return (
        <div
          key={slotKey}
          className="flex-1 min-w-0 max-w-[360px] h-[30px] px-2.5 rounded-lg border border-dashed border-white/[0.1] bg-[#161920]/60 flex items-center gap-2 text-[12px] text-[#636978]"
        >
          <span className="inline-flex items-center justify-center w-[18px] h-[18px] rounded text-[11px] font-mono tabular-nums font-semibold bg-white/[0.05] text-[#636978] shrink-0">
            {slotKey}
          </span>
          <span title={`等待选择 ${slotKey} 版`} className="truncate min-w-0">
            等待选择 {slotKey} 版
          </span>
        </div>
      );
    }

    const label = buildSlotLabel(slot, sameTrackTitle);
    const specBadge = slot.specBadge?.trim() ?? '';

    return (
      <button
        key={slotKey}
        type="button"
        onClick={() => void handleSwitch(slotKey)}
        disabled={!bothReady || busyAction !== null}
        aria-pressed={isActive}
        title={buildSlotTooltip(slotKey, slot, bothReady, revealedChannel)}
        className={`flex-1 min-w-0 max-w-[360px] h-[30px] px-2.5 rounded-lg border flex items-center gap-2 text-[12px] transition-colors ${
          isActive
            ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#ECEEF2]'
            : 'bg-[#161920] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
        } ${
          !bothReady ? 'cursor-default' : 'cursor-pointer disabled:opacity-60'
        }`}
      >
        <span
          className={`inline-flex items-center justify-center w-[18px] h-[18px] rounded text-[11px] font-mono font-semibold shrink-0 ${
            isActive
              ? 'bg-[#D4A853] text-[#111215]'
              : 'bg-white/[0.07] text-[#9BA1AE]'
          }`}
        >
          {slotKey}
        </span>

        {revealedChannel && (
          <span className="text-[11px] font-mono tabular-nums text-[#D4A853] shrink-0">
            原 {revealedChannel}
          </span>
        )}

        <span title={label} className="truncate min-w-0 flex-1 font-medium text-left">
          {label}
        </span>

        {specBadge && (
          <span
            title={specBadge}
            className="text-[11px] font-mono tabular-nums text-[#9BA1AE] shrink-0 whitespace-nowrap"
          >
            · {specBadge}
          </span>
        )}

        {slot.ramReady && (
          <span
            title="已预载至内存"
            className="text-[11px] font-mono tabular-nums text-emerald-300 shrink-0 whitespace-nowrap"
          >
            · RAM
          </span>
        )}
      </button>
    );
  };

  const renderBlindChannelButton = (channel: 'X' | 'Y') => {
    const isActive = activeBlindChannel === channel;

    return (
      <button
        key={channel}
        type="button"
        onClick={() => void handleSwitch(channel)}
        disabled={!bothReady || busyAction !== null}
        aria-pressed={isActive}
        title={`切换至盲听通道 ${channel}（已隐藏版本与规格）`}
        className={`flex-1 min-w-0 max-w-[280px] h-[30px] px-3 rounded-lg border flex items-center justify-center gap-2 text-[12px] font-medium transition-colors ${
          isActive
            ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#ECEEF2]'
            : 'bg-[#161920] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
        } disabled:opacity-50 disabled:cursor-not-allowed`}
      >
        <span
          className={`inline-flex items-center justify-center w-[18px] h-[18px] rounded text-[11px] font-mono font-semibold shrink-0 ${
            isActive
              ? 'bg-[#D4A853] text-[#111215]'
              : 'bg-white/[0.07] text-[#9BA1AE]'
          }`}
        >
          {channel}
        </span>
        <span className="truncate">盲听通道 {channel}</span>
      </button>
    );
  };

  return (
    <section
      aria-label="A/B 对比控制条"
      className="shrink-0 select-none bg-[#121419] border-t border-white/[0.08] px-5 py-2 flex items-center justify-between gap-3"
    >
      {/* Left: Title + Isolated 4Hz Locked Timestamp */}
      <div className="flex items-center gap-2 shrink-0">
        <div className="inline-flex items-center gap-1.5 text-[12px] font-medium text-[#ECEEF2] whitespace-nowrap">
          <ArrowLeftRight className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
          <span>A/B 对比</span>
        </div>

        <span className="text-[#636978] text-[11px]">·</span>
        <AbLockedTimeChip />
      </div>

      {/* Center: Clickable A/B or Blind X/Y Channels */}
      <div className="flex-1 min-w-0 flex items-center justify-center gap-2">
        {isBlindMasked ? (
          <>
            {renderBlindChannelButton('X')}
            {renderBlindChannelButton('Y')}
          </>
        ) : (
          <>
            {renderNormalSlotButton('A', slotA)}
            {renderNormalSlotButton('B', slotB)}
          </>
        )}
      </div>

      {/* Right: Instant Switch + Blind Toggle + ABX Launcher + Close */}
      <div className="flex items-center gap-1.5 shrink-0">
        <button
          type="button"
          onClick={() => void handleSwitch()}
          disabled={!bothReady || busyAction !== null}
          title={
            bothReady
              ? '按当前时间点切换对比通道 (Alt+B)'
              : '请先选择 A 版与 B 版曲目'
          }
          className="h-[30px] px-2.5 rounded-lg border border-[#D4A853]/35 bg-[#D4A853]/15 hover:bg-[#D4A853]/25 text-[#ECEEF2] text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <ArrowLeftRight className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
          <span>切换 A/B</span>
          <span className="text-[11px] font-mono text-[#D4A853]/90">Alt+B</span>
        </button>

        <button
          type="button"
          onClick={() => void handleToggleBlind()}
          disabled={(!bothReady && !abCompare.blindMode) || busyAction !== null}
          aria-pressed={abCompare.blindMode}
          title={
            abCompare.blindMode
              ? '退出盲听模式并恢复 A/B 标识'
              : '开启盲听对比（随机映射 X/Y 并隐藏版本与规格）'
          }
          className={`h-[30px] px-2.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:cursor-not-allowed ${
            abCompare.blindMode
              ? 'bg-[#D4A853]/15 border-[#D4A853]/45 text-[#D4A853]'
              : 'bg-[#161920] border-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16]'
          }`}
        >
          {abCompare.blindMode ? (
            <EyeOff className="w-3.5 h-3.5 shrink-0" />
          ) : (
            <Eye className="w-3.5 h-3.5 shrink-0" />
          )}
          <span>盲听</span>
        </button>

        {isBlindMasked && (
          <button
            type="button"
            onClick={() => void handleRevealBlind()}
            disabled={busyAction !== null}
            title="揭晓盲听通道 X / Y 对应的版本"
            className="h-[30px] px-2.5 rounded-lg border border-[#D4A853]/35 bg-[#161920] hover:bg-[#D4A853]/15 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <Eye className="w-3.5 h-3.5 shrink-0" />
            <span>揭晓</span>
          </button>
        )}

        {bothReady && !isBlindMasked && (
          <button
            type="button"
            onClick={handleOpenEditionDiff}
            disabled={busyAction !== null}
            title="对比当前 A/B 版本的动态范围、有效位深与频谱曲线"
            className="h-[30px] px-2.5 rounded-lg border border-white/[0.08] bg-[#161920] hover:bg-[#2DD4BF]/12 hover:border-[#2DD4BF]/40 text-[#ECEEF2] hover:text-[#2DD4BF] text-[12px] font-medium inline-flex items-center gap-1.5 whitespace-nowrap transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            <GitCompare className="w-3.5 h-3.5 text-[#2DD4BF] shrink-0" />
            <span>声学对比</span>
          </button>
        )}

        {bothReady && (
          <>
            <span className="h-4 w-px bg-white/[0.08] shrink-0" />
            {renderTrialCountToggle()}
            <button
              type="button"
              onClick={() => void handleStartAbx(selectedTrials)}
              disabled={busyAction !== null}
              title={`开启 ${selectedTrials} 轮双盲 ABX 测试（计算二项分布 p 值）`}
              className="h-[30px] px-2.5 rounded-lg border border-white/[0.08] bg-[#161920] hover:bg-[#D4A853]/15 hover:border-[#D4A853]/40 text-[#ECEEF2] hover:text-[#D4A853] text-[12px] font-medium whitespace-nowrap transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
            >
              盲听 ABX
            </button>
          </>
        )}

        <button
          type="button"
          onClick={() => void handleClear()}
          disabled={busyAction !== null}
          title="退出 A/B 对比"
          aria-label="退出 A/B 对比"
          className="w-[30px] h-[30px] rounded-lg border border-white/[0.08] bg-[#161920] text-[#9BA1AE] hover:text-[#ECEEF2] hover:border-white/[0.16] inline-flex items-center justify-center transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <X className="w-3.5 h-3.5" />
        </button>
      </div>
    </section>
  );
};

export default AbCompareBar;
