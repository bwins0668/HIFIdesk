import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  ArrowDown,
  ArrowUpToLine,
  Check,
  CheckCircle2,
  CheckSquare,
  ChevronRight,
  Cloud,
  Disc3,
  Download,
  Eye,
  EyeOff,
  FolderCog,
  FolderOpen,
  KeyRound,
  Loader2,
  Pause,
  Play,
  RefreshCw,
  RotateCcw,
  Smartphone,
  Trash2,
  X,
} from 'lucide-react';
import type { DownloadTask, LocalAlbum, TaskStage } from '../types/ipc';
import {
  formatBytes,
  formatEta,
  formatSpeed,
  parseIpcError,
  pickFolder,
  resolveCoverSrc,
  tauriApi,
} from '../api/tauri';
import { BatchActionBar, type BatchActionItem } from '../components/BatchActionBar';
import { useAppStore } from '../store/useAppStore';
import { useBatchSelection } from '../utils/useBatchSelection';

type FilterTab = 'all' | 'active' | 'completed' | 'attention';
type InlinePasswordMode = 'allNeedPassword' | 'selected' | null;

const PIPELINE_STEPS = [
  { key: 'parse', label: '解析分享' },
  { key: 'transfer', label: '网盘转存' },
  { key: 'download', label: '分片下载' },
  { key: 'extract', label: '解压校验' },
  { key: 'import', label: '入库' },
] as const;

const ACTIVE_STAGES = new Set<TaskStage>([
  'Queued',
  'Parsing',
  'Transferring',
  'FetchingLink',
  'Downloading',
  'Verifying',
  'Extracting',
  'Importing',
  'Cleaning',
  'Paused',
]);

const PAUSABLE_STAGES = new Set<TaskStage>([
  'Queued',
  'Parsing',
  'Transferring',
  'FetchingLink',
  'Downloading',
]);

const ATTENTION_STAGES = new Set<TaskStage>([
  'NeedPassword',
  'NeedBaiduLogin',
  'Failed',
]);

function getStepIndex(stage: TaskStage): number {
  switch (stage) {
    case 'Queued':
    case 'Parsing':
      return 0;
    case 'Transferring':
    case 'FetchingLink':
    case 'NeedBaiduLogin':
      return 1;
    case 'Downloading':
    case 'Verifying':
    case 'Paused':
      return 2;
    case 'Extracting':
    case 'NeedPassword':
      return 3;
    case 'Importing':
    case 'Cleaning':
      return 4;
    case 'Completed':
      return 5;
    case 'Failed':
    default:
      return 2;
  }
}

function getStageMeta(stage: TaskStage): {
  label: string;
  tone: 'gold' | 'emerald' | 'amber' | 'rose' | 'neutral';
} {
  switch (stage) {
    case 'Queued':
      return { label: '排队等待', tone: 'neutral' };
    case 'Parsing':
      return { label: '解析分享', tone: 'gold' };
    case 'Transferring':
      return { label: '网盘转存', tone: 'gold' };
    case 'FetchingLink':
      return { label: '获取下载链接', tone: 'gold' };
    case 'Downloading':
      return { label: '下载中', tone: 'gold' };
    case 'Verifying':
      return { label: '校验文件', tone: 'gold' };
    case 'Extracting':
      return { label: '解压校验', tone: 'gold' };
    case 'Importing':
      return { label: '写入曲库', tone: 'gold' };
    case 'Cleaning':
      return { label: '清理临时文件', tone: 'gold' };
    case 'Completed':
      return { label: '已完成', tone: 'emerald' };
    case 'Paused':
      return { label: '已暂停', tone: 'neutral' };
    case 'NeedPassword':
      return { label: '需输入解压密码', tone: 'amber' };
    case 'NeedBaiduLogin':
      return { label: '需登录百度网盘', tone: 'amber' };
    case 'Failed':
      return { label: '任务失败', tone: 'rose' };
  }
}

function normalizeFolderPath(p?: string | null): string {
  if (!p) return '';
  return p
    .trim()
    .replace(/^\\\\\?\\/, '')
    .replace(/\\/g, '/')
    .replace(/\/+$/, '')
    .toLowerCase();
}

interface LocalAlbumLookupIndex {
  byFolder: Map<string, LocalAlbum>;
  byTitleArtist: Map<string, LocalAlbum>;
  byTitle: Map<string, LocalAlbum>;
}

function buildLocalAlbumLookupIndex(
  localAlbums: LocalAlbum[],
): LocalAlbumLookupIndex {
  const byFolder = new Map<string, LocalAlbum>();
  const byTitleArtist = new Map<string, LocalAlbum>();
  const byTitle = new Map<string, LocalAlbum>();

  for (const la of localAlbums) {
    const folderKey = normalizeFolderPath(la.folderPath);
    if (folderKey && !byFolder.has(folderKey)) {
      byFolder.set(folderKey, la);
    }

    const titleKey = (la.title || '').trim().toLowerCase();
    if (titleKey) {
      const artistKey = (la.artist || '').trim().toLowerCase();
      const titleArtistKey = `${titleKey}\u0001${artistKey}`;
      if (!byTitleArtist.has(titleArtistKey)) {
        byTitleArtist.set(titleArtistKey, la);
      }
      if (!byTitle.has(titleKey)) {
        byTitle.set(titleKey, la);
      }
    }
  }

  return { byFolder, byTitleArtist, byTitle };
}

function resolveMatchedLocalAlbum(
  task: DownloadTask,
  index: LocalAlbumLookupIndex,
): LocalAlbum | null {
  const outputDir = normalizeFolderPath(task.outputDir);
  if (outputDir) {
    const byFolder = index.byFolder.get(outputDir);
    if (byFolder) return byFolder;
  }

  const taskTitle = (task.albumTitle || '').trim().toLowerCase();
  if (!taskTitle) return null;

  const taskArtist = (task.artist || '').trim().toLowerCase();
  const byTitleArtist = index.byTitleArtist.get(
    `${taskTitle}\u0001${taskArtist}`,
  );
  if (byTitleArtist) return byTitleArtist;

  return index.byTitle.get(taskTitle) ?? null;
}

interface DownloadTaskCardProps {
  task: DownloadTask;
  visibleIndex: number;
  isSelected: boolean;
  batchActive: boolean;
  isBusy: boolean;
  isSyncingToDap: boolean;
  matchedLocalAlbum: LocalAlbum | null;
  defaultDownloadDir: string;
  onToggleSelect: (id: string, index?: number, shiftKey?: boolean) => void;
  onOpenFolder: (folderPath?: string | null) => void;
  onPromptPassword: (task: DownloadTask) => void;
  onBaiduLoginAndResume: (task: DownloadTask) => void;
  onPlayAlbum: (albumId: string) => void;
  onViewInLibrary: (albumId: string) => void;
  onPlayCompleted: (task: DownloadTask) => void;
  onSyncToDap: (taskId: string) => void;
  onPauseTask: (taskId: string) => void;
  onResumeTask: (taskId: string) => void;
  onRetryTask: (taskId: string) => void;
  onCancelTask: (taskId: string) => void;
}

function areDownloadTaskCardPropsEqual(
  prev: DownloadTaskCardProps,
  next: DownloadTaskCardProps,
): boolean {
  if (
    prev.visibleIndex !== next.visibleIndex ||
    prev.isSelected !== next.isSelected ||
    prev.batchActive !== next.batchActive ||
    prev.isBusy !== next.isBusy ||
    prev.isSyncingToDap !== next.isSyncingToDap ||
    prev.defaultDownloadDir !== next.defaultDownloadDir ||
    prev.matchedLocalAlbum !== next.matchedLocalAlbum ||
    prev.onToggleSelect !== next.onToggleSelect ||
    prev.onOpenFolder !== next.onOpenFolder ||
    prev.onPromptPassword !== next.onPromptPassword ||
    prev.onBaiduLoginAndResume !== next.onBaiduLoginAndResume ||
    prev.onPlayAlbum !== next.onPlayAlbum ||
    prev.onViewInLibrary !== next.onViewInLibrary ||
    prev.onPlayCompleted !== next.onPlayCompleted ||
    prev.onSyncToDap !== next.onSyncToDap ||
    prev.onPauseTask !== next.onPauseTask ||
    prev.onResumeTask !== next.onResumeTask ||
    prev.onRetryTask !== next.onRetryTask ||
    prev.onCancelTask !== next.onCancelTask
  ) {
    return false;
  }

  const a = prev.task;
  const b = next.task;
  if (a === b) return true;

  return (
    a.id === b.id &&
    a.albumId === b.albumId &&
    a.albumTitle === b.albumTitle &&
    a.artist === b.artist &&
    a.coverUrl === b.coverUrl &&
    a.formatBadge === b.formatBadge &&
    a.stage === b.stage &&
    a.progress === b.progress &&
    a.speedBytesPerSec === b.speedBytesPerSec &&
    a.downloadedBytes === b.downloadedBytes &&
    a.totalBytes === b.totalBytes &&
    a.etaSeconds === b.etaSeconds &&
    a.message === b.message &&
    a.errorDetail === b.errorDetail &&
    a.outputDir === b.outputDir &&
    a.targetDir === b.targetDir &&
    Boolean(a.syncToDap) === Boolean(b.syncToDap) &&
    Boolean(a.dapSynced) === Boolean(b.dapSynced) &&
    (a.selectedFsIds?.length || 0) === (b.selectedFsIds?.length || 0) &&
    (a.selectedTrackNames?.length || 0) === (b.selectedTrackNames?.length || 0)
  );
}

const DownloadTaskCard = React.memo(function DownloadTaskCard({
  task,
  visibleIndex,
  isSelected,
  batchActive,
  isBusy,
  isSyncingToDap,
  matchedLocalAlbum,
  defaultDownloadDir,
  onToggleSelect,
  onOpenFolder,
  onPromptPassword,
  onBaiduLoginAndResume,
  onPlayAlbum,
  onViewInLibrary,
  onPlayCompleted,
  onSyncToDap,
  onPauseTask,
  onResumeTask,
  onRetryTask,
  onCancelTask,
}: DownloadTaskCardProps) {
  const stageMeta = getStageMeta(task.stage);
  const stepIndex = getStepIndex(task.stage);
  const pct = Math.min(100, Math.max(0, Math.round(task.progress)));
  const coverSrc = resolveCoverSrc(task.coverUrl);
  const isPausable = PAUSABLE_STAGES.has(task.stage);
  const partialCount =
    task.selectedFsIds?.length || task.selectedTrackNames?.length || 0;
  const taskDir = task.outputDir || task.targetDir || defaultDownloadDir;

  return (
    <article
      onMouseDown={(e) => {
        if (batchActive && e.shiftKey) {
          e.preventDefault();
        }
      }}
      onClick={(e) => {
        if (!batchActive) return;
        const target = e.target as HTMLElement | null;
        if (target?.closest('button, a, input, label')) return;
        onToggleSelect(task.id, visibleIndex, e.shiftKey);
      }}
      className={`rounded-xl border p-4 sm:p-5 space-y-4 transition-colors ${
        isSelected
          ? 'bg-[#161920] border-[#D4A853]/45 ring-1 ring-[#D4A853]/20'
          : stageMeta.tone === 'amber'
            ? 'bg-[#121419] border-amber-500/30'
            : stageMeta.tone === 'rose'
              ? 'bg-[#121419] border-rose-500/30'
              : stageMeta.tone === 'emerald'
                ? 'bg-[#121419] border-emerald-500/20'
                : 'bg-[#121419] border-white/[0.07]'
      }`}
    >
      {/* Top Row: Leading Checkbox + Cover + Title + Stage Badge + Actions */}
      <div className="flex flex-col md:flex-row md:items-center justify-between gap-4">
        <div className="flex items-center gap-3.5 min-w-0">
          <button
            type="button"
            role="checkbox"
            aria-checked={isSelected}
            aria-label={`选择任务 ${task.albumTitle}`}
            title="点击选择任务（按住 Shift 点击可区间连选）"
            onMouseDown={(e) => {
              if (e.shiftKey) e.preventDefault();
            }}
            onClick={(e) => {
              e.stopPropagation();
              onToggleSelect(task.id, visibleIndex, e.shiftKey);
            }}
            className={`w-5 h-5 rounded-md border flex items-center justify-center shrink-0 transition-colors select-none ${
              isSelected
                ? 'bg-[#D4A853] border-[#D4A853] text-[#111215]'
                : batchActive
                  ? 'bg-[#0C0D10] border-white/[0.24] hover:border-[#D4A853]/70 text-transparent'
                  : 'bg-[#0C0D10] border-white/[0.14] hover:border-[#D4A853]/60 text-transparent'
            }`}
          >
            <Check className="w-3.5 h-3.5 stroke-[2.6]" />
          </button>

          <div className="w-14 h-14 rounded-lg bg-[#0C0D10] overflow-hidden shrink-0 flex items-center justify-center">
            {coverSrc ? (
              <img
                src={coverSrc}
                alt={task.albumTitle}
                loading="lazy"
                decoding="async"
                className="w-full h-full object-cover"
              />
            ) : (
              <Disc3 className="w-6 h-6 text-[#636978]" />
            )}
          </div>

          <div className="min-w-0 space-y-1">
            <div className="flex items-center gap-2 flex-wrap min-w-0">
              <h3
                title={task.albumTitle}
                className="text-[15px] font-semibold text-[#ECEEF2] truncate max-w-[440px]"
              >
                {task.albumTitle}
              </h3>
              <span
                className={`px-2 py-0.5 rounded text-[11px] font-medium shrink-0 ${
                  stageMeta.tone === 'emerald'
                    ? 'bg-emerald-500/12 text-emerald-300 border border-emerald-500/25'
                    : stageMeta.tone === 'amber'
                      ? 'bg-amber-500/12 text-amber-300 border border-amber-500/30'
                      : stageMeta.tone === 'rose'
                        ? 'bg-rose-500/12 text-rose-300 border border-rose-500/30'
                        : stageMeta.tone === 'gold'
                          ? 'bg-[#D4A853]/12 text-[#D4A853] border border-[#D4A853]/25'
                          : 'bg-white/[0.05] text-[#9BA1AE] border border-white/[0.07]'
                }`}
              >
                {stageMeta.label}
              </span>
            </div>

            <div className="flex items-center gap-1.5 flex-wrap text-[12px] text-[#9BA1AE] min-w-0">
              <span
                title={task.artist || '未知艺人'}
                className="truncate max-w-[260px]"
              >
                {task.artist || '未知艺人'}
              </span>
              {task.formatBadge && (
                <>
                  <span className="text-[#6E7482]">·</span>
                  <span
                    title={task.formatBadge}
                    className="font-mono tabular-nums text-[#9BA1AE] shrink-0"
                  >
                    {task.formatBadge}
                  </span>
                </>
              )}
              {partialCount > 0 && (
                <>
                  <span className="text-[#6E7482]">·</span>
                  <span className="font-mono tabular-nums text-[#D4A853] shrink-0">
                    分曲 {partialCount} 首
                  </span>
                </>
              )}
              {task.dapSynced ? (
                <>
                  <span className="text-[#6E7482]">·</span>
                  <span className="text-emerald-300/90 shrink-0">已同步播放器</span>
                </>
              ) : task.syncToDap && task.stage !== 'Completed' ? (
                <>
                  <span className="text-[#6E7482]">·</span>
                  <span className="text-[#9BA1AE] shrink-0">完成后同步播放器</span>
                </>
              ) : null}
            </div>

            <button
              type="button"
              onClick={() => onOpenFolder(taskDir)}
              title={`打开保存目录：${taskDir || '默认曲库目录'}`}
              className="group/dir inline-flex items-center gap-1.5 text-[11px] font-mono text-[#636978] hover:text-[#D4A853] truncate max-w-[540px] transition-colors text-left"
            >
              <FolderOpen className="w-3 h-3 shrink-0" />
              <span className="truncate">{taskDir || '默认曲库目录'}</span>
            </button>
          </div>
        </div>

        {/* Contextual Action Buttons */}
        <div className="flex items-center gap-2 flex-wrap shrink-0">
          {task.stage === 'NeedPassword' && (
            <button
              type="button"
              onClick={() => onPromptPassword(task)}
              className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
            >
              <KeyRound className="w-3.5 h-3.5" />
              <span>输入密码继续</span>
            </button>
          )}

          {task.stage === 'NeedBaiduLogin' && (
            <button
              type="button"
              onClick={() => onBaiduLoginAndResume(task)}
              disabled={isBusy}
              className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              {isBusy ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Cloud className="w-3.5 h-3.5" />
              )}
              <span>登录百度网盘继续</span>
            </button>
          )}

          {task.stage === 'Completed' && (
            <>
              {matchedLocalAlbum ? (
                <>
                  <button
                    type="button"
                    onClick={() => onPlayAlbum(matchedLocalAlbum.id)}
                    title={`立即播放：${matchedLocalAlbum.title}`}
                    className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                  >
                    <Play className="w-3.5 h-3.5 fill-current" />
                    <span>立即播放</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => onViewInLibrary(matchedLocalAlbum.id)}
                    title="跳转到本地曲库查看此专辑"
                    className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors"
                  >
                    <Disc3 className="w-3.5 h-3.5 text-[#D4A853]" />
                    <span>在曲库查看</span>
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  onClick={() => onPlayCompleted(task)}
                  className="px-3.5 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.11] text-[#ECEEF2] border border-white/[0.09] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                >
                  <Play className="w-3.5 h-3.5 text-[#D4A853]" />
                  <span>播放</span>
                </button>
              )}
              <button
                type="button"
                onClick={() => onSyncToDap(task.id)}
                disabled={isSyncingToDap}
                className={`px-3 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 border transition-colors disabled:opacity-60 ${
                  task.dapSynced
                    ? 'bg-emerald-500/12 hover:bg-emerald-500/20 border-emerald-500/25 text-emerald-300'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-zinc-200'
                }`}
              >
                {isSyncingToDap ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                ) : task.dapSynced ? (
                  <Check className="w-3.5 h-3.5" />
                ) : (
                  <Smartphone className="w-3.5 h-3.5" />
                )}
                <span>
                  {isSyncingToDap
                    ? '同步中...'
                    : task.dapSynced
                      ? '已同步播放器'
                      : '同步到播放器'}
                </span>
              </button>
            </>
          )}

          <button
            type="button"
            onClick={() => onOpenFolder(taskDir)}
            title={`打开目录：${taskDir}`}
            className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors"
          >
            <FolderOpen className="w-3.5 h-3.5 text-[#9BA1AE]" />
            <span>打开目录</span>
          </button>

          {isPausable && (
            <button
              type="button"
              onClick={() => onPauseTask(task.id)}
              disabled={isBusy}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <Pause className="w-3.5 h-3.5" />
              <span>暂停</span>
            </button>
          )}

          {task.stage === 'Paused' && (
            <button
              type="button"
              onClick={() => onResumeTask(task.id)}
              disabled={isBusy}
              className="px-3 py-1.5 rounded-lg bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border border-[#D4A853]/30 text-[#D4A853] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <Play className="w-3.5 h-3.5 fill-current" />
              <span>继续</span>
            </button>
          )}

          {task.stage === 'Failed' && (
            <>
              {/(密码|password|decrypt|encrypted|解压)/i.test(
                `${task.errorDetail || ''} ${task.message || ''}`,
              ) && (
                <button
                  type="button"
                  onClick={() => onPromptPassword(task)}
                  className="px-3 py-1.5 rounded-lg bg-amber-500/14 hover:bg-amber-500/22 border border-amber-500/30 text-amber-200 font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors"
                >
                  <KeyRound className="w-3.5 h-3.5" />
                  <span>修改密码重试</span>
                </button>
              )}
              {/(百度|baidu|网盘|oauth|bduss|登录|授权|401|403)/i.test(
                `${task.errorDetail || ''} ${task.message || ''}`,
              ) && (
                <button
                  type="button"
                  onClick={() => onBaiduLoginAndResume(task)}
                  disabled={isBusy}
                  className="px-3 py-1.5 rounded-lg bg-amber-500/14 hover:bg-amber-500/22 border border-amber-500/30 text-amber-200 font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
                >
                  <Cloud className="w-3.5 h-3.5" />
                  <span>重新授权网盘</span>
                </button>
              )}
              <button
                type="button"
                onClick={() => onRetryTask(task.id)}
                disabled={isBusy}
                className="px-3 py-1.5 rounded-lg bg-white/[0.06] hover:bg-white/[0.11] border border-white/[0.1] text-[#ECEEF2] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <RotateCcw className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>重试</span>
              </button>
            </>
          )}

          {task.stage !== 'Completed' && (
            <button
              type="button"
              onClick={() => onCancelTask(task.id)}
              disabled={isBusy}
              title="取消并移除任务"
              className="p-1.5 rounded-lg bg-white/[0.04] hover:bg-rose-500/15 border border-white/[0.07] hover:border-rose-500/30 text-[#9BA1AE] hover:text-rose-300 transition-colors disabled:opacity-50"
            >
              <X className="w-4 h-4" />
            </button>
          )}
        </div>
      </div>

      {/* 5-Stage Pipeline Stepper */}
      <div className="grid grid-cols-5 gap-2 pt-0.5">
        {PIPELINE_STEPS.map((step, idx) => {
          const done = stepIndex > idx || task.stage === 'Completed';
          const active = stepIndex === idx && task.stage !== 'Completed';
          const isWarn =
            active &&
            (task.stage === 'NeedPassword' || task.stage === 'NeedBaiduLogin');
          const isFail = active && task.stage === 'Failed';
          return (
            <div key={step.key} className="space-y-1.5">
              <div className="flex items-center gap-1.5 text-[11px]">
                <span
                  className={`w-4 h-4 rounded-full flex items-center justify-center text-[11px] font-mono tabular-nums shrink-0 ${
                    done
                      ? 'bg-emerald-500/15 text-emerald-400 border border-emerald-500/35'
                      : isFail
                        ? 'bg-rose-500/15 text-rose-400 border border-rose-500/35'
                        : isWarn
                          ? 'bg-amber-500/15 text-amber-300 border border-amber-400/40'
                          : active
                            ? 'bg-[#D4A853]/18 text-[#D4A853] border border-[#D4A853]/45'
                            : 'bg-white/[0.04] text-[#636978] border border-white/[0.07]'
                  }`}
                >
                  {done ? <Check className="w-2.5 h-2.5" /> : idx + 1}
                </span>
                <span
                  className={`truncate ${
                    done
                      ? 'text-emerald-300/90'
                      : isFail
                        ? 'text-rose-300'
                        : isWarn
                          ? 'text-amber-300 font-medium'
                          : active
                            ? 'text-[#D4A853] font-medium'
                            : 'text-[#636978]'
                  }`}
                >
                  {step.label}
                </span>
              </div>
              <div className="h-1 rounded-full bg-white/[0.06] overflow-hidden">
                <div
                  className={`h-full transition-all duration-300 ${
                    done
                      ? 'w-full bg-emerald-400/80'
                      : isFail
                        ? 'w-full bg-rose-500/80'
                        : isWarn
                          ? 'w-2/3 bg-amber-400'
                          : active
                            ? 'bg-[#D4A853]'
                            : 'w-0'
                  }`}
                  style={
                    active && !isFail && !isWarn
                      ? { width: `${Math.max(12, pct)}%` }
                      : undefined
                  }
                />
              </div>
            </div>
          );
        })}
      </div>

      {/* Overall Progress Bar & Live Telemetry */}
      <div className="space-y-1.5">
        <div className="h-1.5 w-full rounded-full bg-white/[0.06] overflow-hidden">
          <div
            className={`h-full rounded-full transition-all duration-300 ${
              task.stage === 'Completed'
                ? 'bg-emerald-400'
                : task.stage === 'Failed'
                  ? 'bg-rose-500'
                  : task.stage === 'NeedPassword' ||
                      task.stage === 'NeedBaiduLogin'
                    ? 'bg-amber-400'
                    : 'bg-[#D4A853]'
            }`}
            style={{
              width: `${task.stage === 'Completed' ? 100 : Math.max(2, pct)}%`,
            }}
          />
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
          <div className="flex items-center gap-2 min-w-0 text-[#9BA1AE]">
            {task.stage === 'Completed' ? (
              <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
            ) : task.stage === 'Failed' ||
              task.stage === 'NeedPassword' ||
              task.stage === 'NeedBaiduLogin' ? (
              <AlertTriangle className="w-3.5 h-3.5 text-amber-400 shrink-0" />
            ) : null}
            <span
              title={task.errorDetail || task.message || stageMeta.label}
              className="truncate"
            >
              {task.errorDetail || task.message || stageMeta.label}
            </span>
          </div>

          <div className="flex items-center gap-3 font-mono tabular-nums text-[#9BA1AE] shrink-0">
            {task.totalBytes > 0 && (
              <span>
                {formatBytes(task.downloadedBytes)} / {formatBytes(task.totalBytes)}
              </span>
            )}
            {task.stage === 'Downloading' && task.speedBytesPerSec > 0 && (
              <span className="text-[#D4A853] font-medium">
                {formatSpeed(task.speedBytesPerSec)}
              </span>
            )}
            {task.stage === 'Downloading' && task.etaSeconds != null && (
              <span className="text-[#636978]">
                剩余 {formatEta(task.etaSeconds)}
              </span>
            )}
            <span className="text-[#ECEEF2] font-medium">
              {task.stage === 'Completed' ? '100%' : `${pct}%`}
            </span>
          </div>
        </div>
      </div>
    </article>
  );
}, areDownloadTaskCardPropsEqual);
DownloadTaskCard.displayName = 'DownloadTaskCard';

export const DownloadsPage: React.FC = () => {
  const tasks = useAppStore((s) => s.tasks);
  const tasksLoading = useAppStore((s) => s.tasksLoading);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const localAlbums = useAppStore((s) => s.localAlbums);
  const settings = useAppStore((s) => s.settings);
  const dapSnapshot = useAppStore((s) => s.dapSnapshot);
  const dapSyncingKeys = useAppStore((s) => s.dapSyncingKeys);
  const refreshTasks = useAppStore((s) => s.refreshTasks);
  const refreshBaiduStatus = useAppStore((s) => s.refreshBaiduStatus);
  const refreshLibrary = useAppStore((s) => s.refreshLibrary);
  const updateSettings = useAppStore((s) => s.updateSettings);
  const syncTaskToDap = useAppStore((s) => s.syncTaskToDap);
  const setPasswordPromptTask = useAppStore((s) => s.setPasswordPromptTask);
  const setBaiduWizardModalOpen = useAppStore((s) => s.setBaiduWizardModalOpen);
  const playAlbum = useAppStore((s) => s.playAlbum);
  const setFocusLibraryAlbumId = useAppStore((s) => s.setFocusLibraryAlbumId);
  const setWorkspace = useAppStore((s) => s.setWorkspace);
  const pushToast = useAppStore((s) => s.pushToast);
  const retryAllFailedTasks = useAppStore((s) => s.retryAllFailedTasks);
  const batchControlTasks = useAppStore((s) => s.batchControlTasks);
  const prioritizeDownloadTasks = useAppStore((s) => s.prioritizeDownloadTasks);
  const batchSetTasksDapSync = useAppStore((s) => s.batchSetTasksDapSync);
  const batchSubmitTaskPassword = useAppStore((s) => s.batchSubmitTaskPassword);

  const [tab, setTab] = useState<FilterTab>('all');
  const [completedExpanded, setCompletedExpanded] = useState(false);
  const [busyTaskIds, setBusyTaskIds] = useState<Record<string, boolean>>({});
  const [batchBusy, setBatchBusy] = useState(false);
  const [retryingAllFailed, setRetryingAllFailed] = useState(false);
  const [batchSyncingDap, setBatchSyncingDap] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [changingOutputDir, setChangingOutputDir] = useState(false);
  const [batchMode, setBatchMode] = useState(false);
  const [activeBatchOp, setActiveBatchOp] = useState<string | null>(null);
  const [inlinePwdMode, setInlinePwdMode] = useState<InlinePasswordMode>(null);
  const [inlinePwdValue, setInlinePwdValue] = useState('');
  const [showInlinePwd, setShowInlinePwd] = useState(true);
  const [inlinePwdSubmitting, setInlinePwdSubmitting] = useState(false);
  const [inlinePwdError, setInlinePwdError] = useState<string | null>(null);

  const localAlbumIndex = useMemo(
    () => buildLocalAlbumLookupIndex(localAlbums),
    [localAlbums],
  );
  const localAlbumIndexRef = useRef(localAlbumIndex);
  localAlbumIndexRef.current = localAlbumIndex;

  const dapConnected = Boolean(dapSnapshot.device && dapSnapshot.device.connected);
  const dapDeviceLabel = dapSnapshot.device?.name || '播放器';
  const completedTasks = useMemo(
    () => tasks.filter((t) => t.stage === 'Completed'),
    [tasks],
  );
  const activeOrAttentionTasks = useMemo(
    () => tasks.filter((t) => ACTIVE_STAGES.has(t.stage) || ATTENTION_STAGES.has(t.stage)),
    [tasks],
  );
  const unsyncedCompletedTasks = useMemo(
    () => completedTasks.filter((t) => !t.dapSynced),
    [completedTasks],
  );
  const shouldCollapseCompleted =
    tab === 'all' && activeOrAttentionTasks.length > 0 && completedTasks.length > 3;

  const counts = useMemo(() => {
    const active = tasks.filter((t) => ACTIVE_STAGES.has(t.stage)).length;
    const pausable = tasks.filter((t) => PAUSABLE_STAGES.has(t.stage)).length;
    const paused = tasks.filter((t) => t.stage === 'Paused').length;
    const completed = tasks.filter((t) => t.stage === 'Completed').length;
    const attention = tasks.filter((t) => ATTENTION_STAGES.has(t.stage)).length;
    const failed = tasks.filter((t) => t.stage === 'Failed').length;
    const needPassword = tasks.filter((t) => t.stage === 'NeedPassword').length;
    const needBaiduLogin = tasks.filter((t) => t.stage === 'NeedBaiduLogin').length;
    const totalSpeed = tasks
      .filter((t) => t.stage === 'Downloading')
      .reduce((acc, t) => acc + (t.speedBytesPerSec || 0), 0);
    return {
      all: tasks.length,
      active,
      pausable,
      paused,
      completed,
      attention,
      failed,
      needPassword,
      needBaiduLogin,
      totalSpeed,
    };
  }, [tasks]);

  const filteredTasks = useMemo(() => {
    if (tab === 'active') return tasks.filter((t) => ACTIVE_STAGES.has(t.stage));
    if (tab === 'completed') return tasks.filter((t) => t.stage === 'Completed');
    if (tab === 'attention') return tasks.filter((t) => ATTENTION_STAGES.has(t.stage));
    return tasks;
  }, [tasks, tab]);

  const visibleTasks = useMemo(() => {
    if (shouldCollapseCompleted) {
      return completedExpanded
        ? [...activeOrAttentionTasks, ...completedTasks]
        : activeOrAttentionTasks;
    }
    return filteredTasks;
  }, [
    shouldCollapseCompleted,
    completedExpanded,
    activeOrAttentionTasks,
    completedTasks,
    filteredTasks,
  ]);

  const allTaskIdsSet = useMemo(() => new Set(tasks.map((t) => t.id)), [tasks]);
  const getTaskId = useCallback((item: DownloadTask) => item.id, []);
  const taskSelection = useBatchSelection({
    items: visibleTasks,
    getId: getTaskId,
    universeIds: allTaskIdsSet,
  });

  const selectedTasks = useMemo(
    () => tasks.filter((t) => taskSelection.selectedSet.has(t.id)),
    [tasks, taskSelection.selectedSet],
  );

  const selectedPasswordEligibleCount = useMemo(
    () =>
      selectedTasks.filter(
        (t) => t.stage === 'NeedPassword' || t.stage === 'Failed',
      ).length,
    [selectedTasks],
  );

  const allSelectedHaveDapSync = useMemo(
    () => selectedTasks.length > 0 && selectedTasks.every((t) => Boolean(t.syncToDap)),
    [selectedTasks],
  );

  const selectedTotalBytes = useMemo(
    () => selectedTasks.reduce((sum, t) => sum + (t.totalBytes || 0), 0),
    [selectedTasks],
  );

  useEffect(() => {
    if (inlinePwdMode === null) return;
    const onCaptureKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (document.querySelector('[data-top-modal="true"], [role="dialog"], [aria-modal="true"]')) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (!inlinePwdSubmitting) {
        setInlinePwdMode(null);
        setInlinePwdValue('');
        setInlinePwdError(null);
      }
    };
    window.addEventListener('keydown', onCaptureKeyDown, true);
    return () => window.removeEventListener('keydown', onCaptureKeyDown, true);
  }, [inlinePwdMode, inlinePwdSubmitting]);

  useEffect(() => {
    if (!batchMode || taskSelection.selectedCount > 0) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (e.target instanceof HTMLElement) {
        const tag = e.target.tagName;
        if (
          tag === 'INPUT' ||
          tag === 'TEXTAREA' ||
          tag === 'SELECT' ||
          e.target.isContentEditable
        ) {
          return;
        }
      }
      const st = useAppStore.getState();
      if (
        st.queueDrawerOpen ||
        st.nowPlayingOpen ||
        st.detailOpen ||
        document.querySelector('[data-top-modal="true"], [role="dialog"], [aria-modal="true"]')
      ) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      setBatchMode(false);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [batchMode, taskSelection.selectedCount]);

  useEffect(() => {
    if (inlinePwdMode === 'allNeedPassword' && counts.needPassword === 0) {
      setInlinePwdMode(null);
      setInlinePwdValue('');
      setInlinePwdError(null);
    } else if (
      inlinePwdMode === 'selected' &&
      (taskSelection.selectedCount === 0 || selectedPasswordEligibleCount === 0)
    ) {
      setInlinePwdMode(null);
      setInlinePwdValue('');
      setInlinePwdError(null);
    }
  }, [
    inlinePwdMode,
    counts.needPassword,
    taskSelection.selectedCount,
    selectedPasswordEligibleCount,
  ]);

  const runTaskAction = useCallback(
    async (taskId: string, fn: () => Promise<void>, errTitle: string) => {
      setBusyTaskIds((s) => ({ ...s, [taskId]: true }));
      try {
        await fn();
        await refreshTasks();
      } catch (err) {
        pushToast({
          tone: 'error',
          title: errTitle,
          description: parseIpcError(err).message,
        });
      } finally {
        setBusyTaskIds((s) => {
          const next = { ...s };
          delete next[taskId];
          return next;
        });
      }
    },
    [refreshTasks, pushToast],
  );

  const handlePauseAll = async () => {
    setBatchBusy(true);
    try {
      await tauriApi.pipelinePauseAll();
      await refreshTasks();
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '批量暂停失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setBatchBusy(false);
    }
  };

  const handleResumeAll = async () => {
    setBatchBusy(true);
    try {
      await tauriApi.pipelineResumeAll();
      await refreshTasks();
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '批量继续失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setBatchBusy(false);
    }
  };

  const handleBaiduLoginAndResume = useCallback(
    (task: DownloadTask) => {
      const currentBaiduAuth = useAppStore.getState().baiduAuth;
      if (!currentBaiduAuth.configured || !currentBaiduAuth.oauthConnected) {
        setBaiduWizardModalOpen(true);
        return;
      }
      void runTaskAction(
        task.id,
        async () => {
          const status = await tauriApi.baiduOpenWebLogin();
          await refreshBaiduStatus();
          if (status.webSessionReady) {
            await tauriApi.pipelineResume(task.id);
          }
        },
        '登录百度网盘并恢复任务失败',
      );
    },
    [setBaiduWizardModalOpen, runTaskAction, refreshBaiduStatus],
  );

  const handlePlayCompleted = useCallback(
    async (task: DownloadTask) => {
      let matched = resolveMatchedLocalAlbum(task, localAlbumIndexRef.current);
      if (!matched) {
        await refreshLibrary();
        const updated = useAppStore.getState().localAlbums;
        matched = resolveMatchedLocalAlbum(
          task,
          buildLocalAlbumLookupIndex(updated),
        );
      }
      if (matched) {
        await playAlbum(matched.id);
      } else {
        setWorkspace('library');
        pushToast({
          tone: 'info',
          title: '已跳转到本地曲库',
          description: '可在本地曲库中查看刚解压的专辑',
        });
      }
    },
    [refreshLibrary, playAlbum, setWorkspace, pushToast],
  );

  const handlePlayAlbum = useCallback(
    (albumId: string) => {
      void playAlbum(albumId);
    },
    [playAlbum],
  );

  const handleViewInLibrary = useCallback(
    (albumId: string) => {
      setFocusLibraryAlbumId(albumId);
      setWorkspace('library');
    },
    [setFocusLibraryAlbumId, setWorkspace],
  );

  const handleSyncTaskToDap = useCallback(
    (taskId: string) => {
      void syncTaskToDap(taskId);
    },
    [syncTaskToDap],
  );

  const handlePauseTask = useCallback(
    (taskId: string) => {
      void runTaskAction(
        taskId,
        () => tauriApi.pipelinePause(taskId),
        '暂停任务失败',
      );
    },
    [runTaskAction],
  );

  const handleResumeTask = useCallback(
    (taskId: string) => {
      void runTaskAction(
        taskId,
        () => tauriApi.pipelineResume(taskId),
        '恢复任务失败',
      );
    },
    [runTaskAction],
  );

  const handleRetryTask = useCallback(
    (taskId: string) => {
      void runTaskAction(
        taskId,
        () => tauriApi.pipelineRetry(taskId),
        '重试任务失败',
      );
    },
    [runTaskAction],
  );

  const handleCancelTask = useCallback(
    (taskId: string) => {
      void runTaskAction(
        taskId,
        () => tauriApi.pipelineCancel(taskId),
        '取消任务失败',
      );
    },
    [runTaskAction],
  );

  const handleChangeDefaultOutputDir = async () => {
    setChangingOutputDir(true);
    try {
      const picked = await pickFolder(
        '选择默认下载与解压输出目录',
        settings.defaultDownloadDir || undefined,
      );
      if (picked) {
        const ok = await updateSettings({ defaultDownloadDir: picked }, { silent: true });
        if (ok) {
          pushToast({
            tone: 'success',
            title: '默认输出目录已更新',
            description: picked,
          });
        }
      }
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '更改输出目录失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setChangingOutputDir(false);
    }
  };

  const handleOpenFolder = useCallback(
    async (folderPath?: string | null) => {
      const target = (folderPath || '').trim();
      if (!target) {
        pushToast({
          tone: 'warning',
          title: '尚未设置输出目录',
          description: '请先点击「更改目录」选择一个本地文件夹',
        });
        return;
      }
      try {
        await tauriApi.systemOpenFolder(target);
      } catch (err) {
        pushToast({
          tone: 'error',
          title: '无法打开目录',
          description: parseIpcError(err).message,
        });
      }
    },
    [pushToast],
  );

  const handleClearCompleted = async () => {
    setClearing(true);
    try {
      await tauriApi.pipelineClearCompleted();
      await refreshTasks();
      pushToast({ tone: 'info', title: '已清理已完成记录' });
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '清理失败',
        description: parseIpcError(err).message,
      });
    } finally {
      setClearing(false);
    }
  };

  const handleToggleAutoSyncDap = async (enabled: boolean) => {
    const ok = await updateSettings({ autoSyncDownloadsToDap: enabled }, { silent: true });
    if (ok) {
      pushToast({
        tone: 'success',
        title: enabled ? '已开启下载完成后自动同步到播放器' : '已关闭自动同步到播放器',
      });
    }
  };

  const handleBatchSyncCompletedToDap = async () => {
    const targets = unsyncedCompletedTasks.length > 0 ? unsyncedCompletedTasks : completedTasks;
    if (targets.length === 0 || batchSyncingDap) return;
    setBatchSyncingDap(true);
    let okCount = 0;
    try {
      for (const item of targets) {
        const res = await syncTaskToDap(item.id);
        if (res) okCount += 1;
      }
      if (okCount > 0) {
        pushToast({
          tone: 'success',
          title: `批量同步完成 (${okCount}/${targets.length})`,
          description: `已完成专辑已同步至${dapDeviceLabel}`,
        });
      }
    } finally {
      setBatchSyncingDap(false);
    }
  };

  const handleRetryAllFailed = async () => {
    if (retryingAllFailed || counts.failed === 0) return;
    setRetryingAllFailed(true);
    try {
      await retryAllFailedTasks();
    } catch (err) {
      pushToast({
        tone: 'error',
        title: '批量重试失败任务出错',
        description: parseIpcError(err).message,
      });
    } finally {
      setRetryingAllFailed(false);
    }
  };

  const openInlinePasswordBar = useCallback((mode: Exclude<InlinePasswordMode, null>) => {
    setInlinePwdMode((prev) => {
      if (prev === mode) return null;
      return mode;
    });
    setInlinePwdError(null);
  }, []);

  const closeInlinePasswordBar = useCallback(() => {
    setInlinePwdMode(null);
    setInlinePwdValue('');
    setInlinePwdError(null);
  }, []);

  const handleInlinePasswordSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = inlinePwdValue.trim();
    if (!trimmed) {
      setInlinePwdError('请输入压缩包解压密码');
      return;
    }
    setInlinePwdSubmitting(true);
    setInlinePwdError(null);
    try {
      if (inlinePwdMode === 'selected') {
        await batchSubmitTaskPassword(trimmed, taskSelection.selectedIds);
      } else {
        await batchSubmitTaskPassword(trimmed, null);
      }
      setInlinePwdValue('');
      setInlinePwdMode(null);
    } catch (err) {
      setInlinePwdError(parseIpcError(err).message);
    } finally {
      setInlinePwdSubmitting(false);
    }
  };

  const runSelectedBatchOp = useCallback(
    async (key: string, fn: () => Promise<void>, errTitle: string) => {
      if (activeBatchOp || taskSelection.selectedIds.length === 0) return;
      setActiveBatchOp(key);
      try {
        await fn();
      } catch (err) {
        pushToast({
          tone: 'error',
          title: errTitle,
          description: parseIpcError(err).message,
        });
      } finally {
        setActiveBatchOp(null);
      }
    },
    [activeBatchOp, taskSelection.selectedIds.length, pushToast],
  );

  const handleToggleBatchMode = () => {
    if (batchMode || taskSelection.selectedCount > 0) {
      setBatchMode(false);
      taskSelection.clearSelection();
      if (inlinePwdMode === 'selected') {
        closeInlinePasswordBar();
      }
    } else {
      setBatchMode(true);
    }
  };

  const batchActions = useMemo<BatchActionItem[]>(() => {
    const selectedIds = taskSelection.selectedIds;
    const busy = activeBatchOp !== null;
    const items: BatchActionItem[] = [
      {
        key: 'prioritize',
        label: '插队优先下载',
        icon: ArrowUpToLine,
        tone: 'primary',
        disabled: busy,
        loading: activeBatchOp === 'prioritize',
        title: '将所选任务移至队列最前并优先调度下载',
        onClick: () =>
          void runSelectedBatchOp(
            'prioritize',
            () => prioritizeDownloadTasks(selectedIds),
            '插队优先下载失败',
          ),
      },
      {
        key: 'resume',
        label: '批量继续',
        icon: Play,
        tone: 'default',
        disabled: busy,
        loading: activeBatchOp === 'resume',
        onClick: () =>
          void runSelectedBatchOp(
            'resume',
            () => batchControlTasks(selectedIds, 'resume'),
            '批量继续任务失败',
          ),
      },
      {
        key: 'pause',
        label: '批量暂停',
        icon: Pause,
        tone: 'default',
        disabled: busy,
        loading: activeBatchOp === 'pause',
        onClick: () =>
          void runSelectedBatchOp(
            'pause',
            () => batchControlTasks(selectedIds, 'pause'),
            '批量暂停任务失败',
          ),
      },
      {
        key: 'retry',
        label: '批量重试',
        icon: RotateCcw,
        tone: 'default',
        disabled: busy,
        loading: activeBatchOp === 'retry',
        onClick: () =>
          void runSelectedBatchOp(
            'retry',
            () => batchControlTasks(selectedIds, 'retry'),
            '批量重试任务失败',
          ),
      },
    ];

    if (selectedPasswordEligibleCount > 0) {
      items.push({
        key: 'password',
        label: '批量填密码',
        icon: KeyRound,
        tone: 'default',
        disabled: busy,
        title: '为所选待输密码或解压失败任务统一填入解压密码',
        onClick: () => openInlinePasswordBar('selected'),
      });
    }

    items.push(
      {
        key: 'dapSync',
        label: allSelectedHaveDapSync ? '关闭同步播放器' : '开启同步播放器',
        icon: Smartphone,
        tone: 'default',
        disabled: busy,
        loading: activeBatchOp === 'dapSync',
        onClick: () =>
          void runSelectedBatchOp(
            'dapSync',
            () => batchSetTasksDapSync(selectedIds, !allSelectedHaveDapSync),
            '更新自动同步播放器设置失败',
          ),
      },
      {
        key: 'cancel',
        label: '批量取消并清缓存',
        icon: Trash2,
        tone: 'danger',
        disabled: busy,
        loading: activeBatchOp === 'cancel',
        confirmMessage: '确认取消所选任务并清理临时分片？',
        onClick: () =>
          void runSelectedBatchOp(
            'cancel',
            async () => {
              await batchControlTasks(selectedIds, 'cancel');
              taskSelection.clearSelection();
              if (inlinePwdMode === 'selected') {
                closeInlinePasswordBar();
              }
            },
            '批量取消任务失败',
          ),
      },
    );

    return items;
  }, [
    taskSelection,
    activeBatchOp,
    selectedPasswordEligibleCount,
    allSelectedHaveDapSync,
    inlinePwdMode,
    runSelectedBatchOp,
    prioritizeDownloadTasks,
    batchControlTasks,
    batchSetTasksDapSync,
    openInlinePasswordBar,
    closeInlinePasswordBar,
  ]);

  const batchActive = batchMode || taskSelection.selectedCount > 0;
  const defaultDownloadDir = settings.defaultDownloadDir || '';

  const renderTaskCard = (task: DownloadTask, visibleIndex: number) => {
    const matchedLocalAlbum =
      task.stage === 'Completed'
        ? resolveMatchedLocalAlbum(task, localAlbumIndex)
        : null;

    return (
      <DownloadTaskCard
        key={task.id}
        task={task}
        visibleIndex={visibleIndex}
        isSelected={taskSelection.isSelected(task.id)}
        batchActive={batchActive}
        isBusy={Boolean(busyTaskIds[task.id])}
        isSyncingToDap={Boolean(
          dapSyncingKeys[`task:${task.id}`] || dapSyncingKeys[task.id],
        )}
        matchedLocalAlbum={matchedLocalAlbum}
        defaultDownloadDir={defaultDownloadDir}
        onToggleSelect={taskSelection.toggleItem}
        onOpenFolder={handleOpenFolder}
        onPromptPassword={setPasswordPromptTask}
        onBaiduLoginAndResume={handleBaiduLoginAndResume}
        onPlayAlbum={handlePlayAlbum}
        onViewInLibrary={handleViewInLibrary}
        onPlayCompleted={handlePlayCompleted}
        onSyncToDap={handleSyncTaskToDap}
        onPauseTask={handlePauseTask}
        onResumeTask={handleResumeTask}
        onRetryTask={handleRetryTask}
        onCancelTask={handleCancelTask}
      />
    );
  };

  return (
    <div className="min-h-full flex flex-col">
      {/* Header */}
      <header className="sticky top-0 z-20 bg-[#0C0D10] border-b border-white/[0.07] px-6 py-3 space-y-2.5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-baseline gap-3">
            <h2 className="text-[18px] font-semibold text-[#ECEEF2] tracking-tight">下载队列</h2>
            <span className="text-[12px] font-mono tabular-nums text-[#6E7482]">
              {counts.active} 进行中 · {counts.completed} 已完成
            </span>
            {counts.totalSpeed > 0 && (
              <span className="inline-flex items-center gap-1 text-[12px] font-mono font-medium tabular-nums text-[#D4A853]">
                <ArrowDown className="w-3 h-3" />
                {formatSpeed(counts.totalSpeed)}
              </span>
            )}
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            {counts.failed > 0 && (
              <button
                type="button"
                onClick={() => void handleRetryAllFailed()}
                disabled={retryingAllFailed}
                className="px-3 py-1.5 rounded-lg bg-rose-500/12 hover:bg-rose-500/20 border border-rose-500/30 text-rose-200 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 tabular-nums"
              >
                {retryingAllFailed ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <RotateCcw className="w-3.5 h-3.5 text-rose-300" />
                )}
                <span>{`重试全部失败任务 (${counts.failed})`}</span>
              </button>
            )}
            {counts.needBaiduLogin > 0 && (
              <button
                type="button"
                onClick={() => setBaiduWizardModalOpen(true)}
                className="px-3 py-1.5 rounded-lg bg-amber-500/12 hover:bg-amber-500/20 border border-amber-500/30 text-amber-200 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors tabular-nums"
              >
                <Cloud className="w-3.5 h-3.5" />
                <span>{`授权百度网盘 (${counts.needBaiduLogin})`}</span>
              </button>
            )}
            {counts.needPassword > 1 && (
              <button
                type="button"
                onClick={() => openInlinePasswordBar('allNeedPassword')}
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors tabular-nums ${
                  inlinePwdMode === 'allNeedPassword'
                    ? 'bg-[#D4A853] text-[#111215] border-[#D4A853]'
                    : 'bg-amber-500/12 hover:bg-amber-500/20 border-amber-500/30 text-amber-200'
                }`}
              >
                <KeyRound className="w-3.5 h-3.5" />
                <span>{`统一填入解压密码 (${counts.needPassword})`}</span>
              </button>
            )}
            {counts.pausable > 0 && (
              <button
                type="button"
                onClick={() => void handlePauseAll()}
                disabled={batchBusy}
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <Pause className="w-3.5 h-3.5 text-[#D4A853]" />
                <span>全部暂停</span>
              </button>
            )}
            {counts.paused > 0 && (
              <button
                type="button"
                onClick={() => void handleResumeAll()}
                disabled={batchBusy}
                className="px-3 py-1.5 rounded-lg bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border border-[#D4A853]/30 text-[#D4A853] text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <Play className="w-3.5 h-3.5 fill-current" />
                <span>全部继续</span>
              </button>
            )}
            {tasks.length > 0 && (
              <button
                type="button"
                onClick={handleToggleBatchMode}
                className={`px-3 py-1.5 rounded-lg border text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors tabular-nums ${
                  batchMode || taskSelection.selectedCount > 0
                    ? 'bg-[#D4A853]/14 hover:bg-[#D4A853]/22 border-[#D4A853]/35 text-[#D4A853]'
                    : 'bg-white/[0.05] hover:bg-white/[0.09] border-white/[0.08] text-zinc-200'
                }`}
              >
                <CheckSquare
                  className={`w-3.5 h-3.5 ${
                    batchMode || taskSelection.selectedCount > 0
                      ? 'text-[#D4A853]'
                      : 'text-[#9BA1AE]'
                  }`}
                />
                <span>
                  {batchMode || taskSelection.selectedCount > 0
                    ? taskSelection.selectedCount > 0
                      ? `退出批量 (${taskSelection.selectedCount})`
                      : '退出批量'
                    : '批量选择'}
                </span>
              </button>
            )}
            <button
              type="button"
              onClick={() => void refreshTasks()}
              disabled={tasksLoading}
              className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors"
            >
              <RefreshCw className={`w-3.5 h-3.5 ${tasksLoading ? 'animate-spin' : ''}`} />
              <span>刷新</span>
            </button>
            {counts.completed > 0 && (
              <button
                type="button"
                onClick={() => void handleBatchSyncCompletedToDap()}
                disabled={batchSyncingDap}
                title={
                  dapConnected
                    ? `将已完成专辑同步至 ${dapDeviceLabel}`
                    : '尝试连接并同步至播放器'
                }
                className="px-3 py-1.5 rounded-lg bg-emerald-500/12 hover:bg-emerald-500/20 border border-emerald-500/25 text-emerald-300 text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                {batchSyncingDap ? (
                  <Loader2 className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <Smartphone className="w-3.5 h-3.5" />
                )}
                <span className="tabular-nums">
                  {batchSyncingDap
                    ? '同步中...'
                    : unsyncedCompletedTasks.length > 0
                      ? `同步到播放器 (${unsyncedCompletedTasks.length})`
                      : '同步到播放器'}
                </span>
              </button>
            )}
            {counts.completed > 0 && (
              <button
                type="button"
                onClick={() => void handleClearCompleted()}
                disabled={clearing}
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50"
              >
                <Trash2 className="w-3.5 h-3.5 text-[#9BA1AE]" />
                <span>清理已完成</span>
              </button>
            )}
          </div>
        </div>

        {/* Compact Single-Row Output Directory & Player Auto-Sync Status Bar */}
        <div className="py-1.5 px-3 rounded-lg bg-[#121419] border border-white/[0.06] flex items-center justify-between gap-3 min-w-0">
          <div className="flex items-center gap-2 min-w-0 flex-1">
            <FolderOpen className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
            <span className="text-[11px] text-[#6E7482] shrink-0">输出目录</span>
            <span
              title={settings.defaultDownloadDir || '未配置默认输出目录'}
              className="text-[12px] font-mono text-[#ECEEF2] truncate min-w-0"
            >
              {settings.defaultDownloadDir || '未设置，请点击更改'}
            </span>
          </div>

          <div className="flex items-center gap-2.5 shrink-0">
            <label
              title={
                dapConnected
                  ? `下载完成后自动同步至 ${dapDeviceLabel}`
                  : '下载完成后自动同步到播放器'
              }
              className="inline-flex items-center gap-1.5 cursor-pointer select-none"
            >
              <input
                type="checkbox"
                checked={Boolean(settings.autoSyncDownloadsToDap)}
                onChange={(e) => void handleToggleAutoSyncDap(e.target.checked)}
                className="w-3.5 h-3.5 accent-[#D4A853]"
              />
              <Smartphone
                className={`w-3.5 h-3.5 ${dapConnected ? 'text-emerald-400' : 'text-[#6E7482]'}`}
              />
              <span className="text-[12px] text-[#9BA1AE] hover:text-[#ECEEF2] whitespace-nowrap transition-colors">
                自动同步播放器
              </span>
            </label>

            <span className="w-px h-3.5 bg-white/[0.08]" aria-hidden="true" />

            <button
              type="button"
              onClick={() => void handleChangeDefaultOutputDir()}
              disabled={changingOutputDir}
              title="更改默认输出目录"
              className="px-2 py-0.5 rounded-md bg-white/[0.04] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.07] text-[12px] font-medium inline-flex items-center gap-1 transition-colors disabled:opacity-50 whitespace-nowrap"
            >
              {changingOutputDir ? (
                <Loader2 className="w-3 h-3 animate-spin text-[#D4A853]" />
              ) : (
                <FolderCog className="w-3 h-3 text-[#D4A853]" />
              )}
              <span>更改</span>
            </button>
            <button
              type="button"
              onClick={() => void handleOpenFolder(settings.defaultDownloadDir)}
              title={
                settings.defaultDownloadDir
                  ? `打开目录：${settings.defaultDownloadDir}`
                  : '打开默认输出目录'
              }
              className="px-2 py-0.5 rounded-md bg-white/[0.04] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.07] text-[12px] inline-flex items-center gap-1 transition-colors whitespace-nowrap"
            >
              <FolderOpen className="w-3 h-3 text-[#9BA1AE]" />
              <span>打开</span>
            </button>
          </div>
        </div>

        {/* Filter Tabs */}
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <div className="flex items-center gap-2 flex-wrap">
            {(
              [
                { id: 'all', label: '全部', count: counts.all },
                { id: 'active', label: '进行中', count: counts.active },
                { id: 'completed', label: '已完成', count: counts.completed },
                { id: 'attention', label: '需处理', count: counts.attention },
              ] as const
            ).map((item) => {
              const active = tab === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => setTab(item.id)}
                  className={`px-3 py-1.5 rounded-lg text-[12px] font-medium inline-flex items-center gap-1.5 transition-colors ${
                    active
                      ? 'bg-[#D4A853]/14 text-[#D4A853] border border-[#D4A853]/30'
                      : 'bg-white/[0.04] hover:bg-white/[0.08] text-[#9BA1AE] hover:text-[#ECEEF2] border border-white/[0.07]'
                  }`}
                >
                  <span>{item.label}</span>
                  <span
                    className={`text-[11px] font-mono tabular-nums ${
                      active
                        ? 'text-[#D4A853]'
                        : item.id === 'attention' && item.count > 0
                          ? 'text-amber-300'
                          : 'text-[#6E7482]'
                    }`}
                  >
                    {item.count}
                  </span>
                </button>
              );
            })}
          </div>

          {batchMode && visibleTasks.length > 0 && taskSelection.selectedCount === 0 && (
            <div className="flex items-center gap-2.5 text-[12px] text-[#9BA1AE]">
              <span>按住 Shift 点击复选框可区间多选</span>
              <button
                type="button"
                onClick={taskSelection.selectAllVisible}
                className="px-2.5 py-1 rounded-md bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] text-[#D4A853] font-medium tabular-nums transition-colors"
              >
                {`全选当前可见 (${visibleTasks.length})`}
              </button>
            </div>
          )}
        </div>

        {/* Inline Shared Password Bar */}
        {inlinePwdMode !== null && (
          <form
            onSubmit={(e) => void handleInlinePasswordSubmit(e)}
            className="rounded-xl bg-[#121419] border border-[#D4A853]/35 px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3"
          >
            <div className="flex items-center gap-2 min-w-0">
              <KeyRound className="w-4 h-4 text-[#D4A853] shrink-0" />
              <div className="min-w-0">
                <p className="text-[13px] font-medium text-[#ECEEF2] tabular-nums truncate">
                  {inlinePwdMode === 'selected'
                    ? `为所选 ${taskSelection.selectedCount} 个任务统一填入解压密码`
                    : `统一填入解压密码并解锁全部 ${counts.needPassword} 个待输密码任务`}
                </p>
                {inlinePwdError && (
                  <p className="text-[11px] text-rose-300 truncate">{inlinePwdError}</p>
                )}
              </div>
            </div>

            <div className="flex items-center gap-2 flex-1 sm:flex-initial justify-end min-w-[260px]">
              <div className="relative flex-1 sm:w-64">
                <input
                  type={showInlinePwd ? 'text' : 'password'}
                  value={inlinePwdValue}
                  onChange={(e) => {
                    setInlinePwdValue(e.target.value);
                    if (inlinePwdError) setInlinePwdError(null);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.preventDefault();
                      e.stopPropagation();
                      closeInlinePasswordBar();
                    }
                  }}
                  placeholder="输入解压密码，按回车提交"
                  autoFocus
                  className="w-full pl-3 pr-9 py-1.5 rounded-lg bg-[#0C0D10] border border-white/[0.09] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2] placeholder:text-[#636978]"
                />
                <button
                  type="button"
                  onClick={() => setShowInlinePwd((v) => !v)}
                  className="absolute right-2.5 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
                  aria-label="切换密码显示"
                >
                  {showInlinePwd ? (
                    <EyeOff className="w-3.5 h-3.5" />
                  ) : (
                    <Eye className="w-3.5 h-3.5" />
                  )}
                </button>
              </div>
              <button
                type="submit"
                disabled={inlinePwdSubmitting}
                className="px-3.5 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[12px] inline-flex items-center gap-1.5 transition-colors disabled:opacity-50 shrink-0"
              >
                {inlinePwdSubmitting && <Loader2 className="w-3.5 h-3.5 animate-spin" />}
                <span>提交解锁</span>
              </button>
              <button
                type="button"
                onClick={closeInlinePasswordBar}
                className="p-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.07] text-[#9BA1AE] hover:text-[#ECEEF2] transition-colors shrink-0"
                aria-label="关闭密码输入栏"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            </div>
          </form>
        )}
      </header>

      {/* Task List */}
      <div
        className={`flex-1 px-6 pt-4 ${
          taskSelection.selectedCount > 0 || abCompareActive ? 'pb-36' : 'pb-24'
        }`}
      >
        {filteredTasks.length === 0 ? (
          <div className="py-20 text-center space-y-3 rounded-xl bg-[#121419] border border-white/[0.06]">
            <Download className="w-8 h-8 text-[#6E7482] mx-auto" />
            <div className="space-y-1">
              <p className="text-[15px] font-semibold text-[#ECEEF2]">
                {tab === 'all' ? '暂无下载任务' : '暂无匹配任务'}
              </p>
              <p className="text-[12px] text-[#9BA1AE]">
                {tab === 'all'
                  ? '从在线目录选择专辑即可开始下载'
                  : '可切换至全部标签查看其他任务'}
              </p>
            </div>
            {tab === 'all' ? (
              <button
                type="button"
                onClick={() => setWorkspace('catalog')}
                className="mt-1 px-4 py-1.5 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[13px] font-medium transition-colors"
              >
                浏览在线目录
              </button>
            ) : (
              <button
                type="button"
                onClick={() => setTab('all')}
                className="mt-1 px-4 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors"
              >
                查看全部任务
              </button>
            )}
          </div>
        ) : shouldCollapseCompleted ? (
          <div className="space-y-3.5">
            {activeOrAttentionTasks.map((task, idx) => renderTaskCard(task, idx))}

            <div className="pt-1 space-y-3">
              <button
                type="button"
                onClick={() => setCompletedExpanded((prev) => !prev)}
                aria-expanded={completedExpanded}
                className="w-full px-3.5 py-2.5 rounded-lg bg-[#121419] hover:bg-[#161920] border border-white/[0.06] hover:border-white/[0.12] flex items-center justify-between gap-3 transition-colors"
              >
                <div className="flex items-center gap-2 min-w-0 text-[13px]">
                  <ChevronRight
                    className={`w-4 h-4 text-[#9BA1AE] transition-transform duration-150 shrink-0 ${
                      completedExpanded ? 'rotate-90 text-[#D4A853]' : ''
                    }`}
                  />
                  <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                  <span className="font-medium text-[#ECEEF2] tabular-nums">
                    已完成记录 ({completedTasks.length})
                  </span>
                  {unsyncedCompletedTasks.length > 0 && (
                    <>
                      <span className="text-[#6E7482]">·</span>
                      <span className="text-[12px] font-mono tabular-nums text-[#9BA1AE]">
                        {unsyncedCompletedTasks.length} 项待同步
                      </span>
                    </>
                  )}
                </div>
                <span className="text-[12px] font-medium text-[#D4A853] shrink-0">
                  {completedExpanded ? '收起' : '展开'}
                </span>
              </button>

              {completedExpanded && (
                <div className="space-y-3.5">
                  {completedTasks.map((task, idx) =>
                    renderTaskCard(task, activeOrAttentionTasks.length + idx),
                  )}
                </div>
              )}
            </div>
          </div>
        ) : (
          <div className="space-y-3.5">
            {filteredTasks.map((task, idx) => renderTaskCard(task, idx))}
          </div>
        )}
      </div>

      {/* Bottom-Docked Multi-Select Batch Action Bar */}
      <BatchActionBar
        count={taskSelection.selectedCount}
        unitLabel="个任务"
        summaryText={
          selectedTotalBytes > 0 ? `总计 ${formatBytes(selectedTotalBytes)}` : undefined
        }
        allSelected={taskSelection.allVisibleSelected}
        onToggleSelectAll={taskSelection.toggleAllVisible}
        onInvertSelection={taskSelection.invertVisible}
        onClear={() => {
          taskSelection.clearSelection();
          if (inlinePwdMode === 'selected') {
            closeInlinePasswordBar();
          }
        }}
        actions={batchActions}
      />
    </div>
  );
};
