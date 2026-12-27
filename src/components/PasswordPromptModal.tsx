import React, { useEffect, useMemo, useRef, useState } from 'react';
import { AlertTriangle, Eye, EyeOff, FolderOpen, Loader2, X } from 'lucide-react';
import { parseIpcError, tauriApi } from '../api/tauri';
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

function resolveTaskFolder(
  outputDir?: string | null,
  targetDir?: string | null,
  firstArchivePath?: string | null,
): string | null {
  if (outputDir && outputDir.trim()) return outputDir.trim();
  if (firstArchivePath && firstArchivePath.trim()) {
    const trimmed = firstArchivePath.trim();
    const lastSep = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'));
    if (lastSep > 0) return trimmed.slice(0, lastSep);
  }
  if (targetDir && targetDir.trim()) return targetDir.trim();
  return null;
}

export const PasswordPromptModal: React.FC = () => {
  const task = useAppStore((s) => s.passwordPromptTask);
  const tasks = useAppStore((s) => s.tasks);
  const setPasswordPromptTask = useAppStore((s) => s.setPasswordPromptTask);
  const submitTaskPassword = useAppStore((s) => s.submitTaskPassword);
  const batchSubmitTaskPassword = useAppStore((s) => s.batchSubmitTaskPassword);

  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(true);
  const [applyToOthers, setApplyToOthers] = useState(true);
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const modalRef = useRef<HTMLDivElement | null>(null);
  const taskId = task?.id ?? null;
  const initialUnzipPassword = task?.unzipPassword || '';

  const otherNeedPwdCount = useMemo(() => {
    if (!taskId) return 0;
    return tasks.filter((t) => t.stage === 'NeedPassword' && t.id !== taskId).length;
  }, [tasks, taskId]);

  useEffect(() => {
    if (taskId) {
      setPassword(initialUnzipPassword);
      setApplyToOthers(true);
      setErrorMsg(null);
      setSubmitting(false);
    }
  }, [taskId, initialUnzipPassword]);

  useEffect(() => {
    if (!taskId) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!isTopMostModal(modalRef.current)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!submitting) {
          setPasswordPromptTask(null);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [taskId, submitting, setPasswordPromptTask]);

  if (!task) return null;

  const taskFolder = resolveTaskFolder(
    task.outputDir,
    task.targetDir,
    task.localArchivePaths?.[0] ?? null,
  );
  const taskMetaLine = `${task.artist || '未知艺人'} · ${task.formatBadge || 'Hi-Res'}`;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = password.trim();
    if (!trimmed) {
      setErrorMsg('请输入解压密码');
      return;
    }
    setSubmitting(true);
    setErrorMsg(null);
    try {
      if (applyToOthers && otherNeedPwdCount > 0) {
        await batchSubmitTaskPassword(trimmed, null);
        setPasswordPromptTask(null);
      } else {
        await submitTaskPassword(task.id, trimmed);
      }
    } catch (err) {
      setErrorMsg(parseIpcError(err).message);
      setSubmitting(false);
    }
  };

  return (
    <div
      ref={modalRef}
      role="dialog"
      aria-modal="true"
      data-top-modal="true"
      aria-label="输入解压密码"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/75 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !submitting) setPasswordPromptTask(null);
      }}
    >
      <div className="w-full max-w-[430px] max-h-[88vh] flex flex-col rounded-xl bg-[#121419] border border-white/[0.1] shadow-popover overflow-hidden">
        <div className="px-5 py-4 border-b border-white/[0.07] flex items-center justify-between gap-3 shrink-0">
          <h3 className="text-[15px] font-semibold text-[#ECEEF2] truncate">输入解压密码</h3>
          <button
            type="button"
            disabled={submitting}
            onClick={() => setPasswordPromptTask(null)}
            className="p-1.5 rounded-lg text-[#9BA1AE] hover:text-[#ECEEF2] hover:bg-white/[0.07] transition-colors disabled:opacity-40 shrink-0"
            aria-label="关闭密码弹窗"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} className="flex-1 min-h-0 overflow-y-auto p-5 space-y-4">
          <div className="p-3 rounded-lg bg-[#161920] border border-white/[0.07]">
            <div className="flex items-start justify-between gap-2.5">
              <div className="min-w-0 flex-1">
                <p title={task.albumTitle} className="text-[13px] font-medium text-[#ECEEF2] truncate">
                  {task.albumTitle}
                </p>
                <p
                  title={taskMetaLine}
                  className="text-[11px] text-[#9BA1AE] font-mono tabular-nums mt-0.5 truncate"
                >
                  {taskMetaLine}
                </p>
              </div>
              {taskFolder && (
                <button
                  type="button"
                  onClick={() => void tauriApi.systemOpenFolder(taskFolder)}
                  title={`打开目录：${taskFolder}`}
                  className="px-2 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.1] border border-white/[0.08] text-[11px] text-[#9BA1AE] hover:text-[#ECEEF2] inline-flex items-center gap-1 transition-colors shrink-0"
                >
                  <FolderOpen className="w-3 h-3 text-[#D4A853]" />
                  <span>打开目录</span>
                </button>
              )}
            </div>
            {(task.errorDetail || task.message) && (
              <div className="mt-2 pt-2 border-t border-white/[0.07] flex items-start gap-2 text-[11px] text-amber-300/90">
                <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
                <span className="break-words min-w-0">{task.errorDetail || task.message}</span>
              </div>
            )}
          </div>

          {errorMsg && (
            <div className="px-3 py-2 rounded-lg bg-rose-500/10 border border-rose-500/30 text-[12px] text-rose-200 break-words">
              {errorMsg}
            </div>
          )}

          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[#9BA1AE]">解压密码</label>
            <div className="relative">
              <input
                type={showPassword ? 'text' : 'password'}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="输入解压密码"
                autoFocus
                className="w-full pl-3.5 pr-10 py-2 rounded-lg bg-[#0C0D10] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[13px] font-mono text-[#ECEEF2] placeholder:text-[#636978]"
              />
              <button
                type="button"
                onClick={() => setShowPassword((v) => !v)}
                className="absolute right-3 top-1/2 -translate-y-1/2 text-[#636978] hover:text-[#ECEEF2]"
              >
                {showPassword ? <EyeOff className="w-4 h-4" /> : <Eye className="w-4 h-4" />}
              </button>
            </div>
          </div>

          {otherNeedPwdCount > 0 && (
            <label className="flex items-start gap-2.5 p-3 rounded-lg bg-[#161920] border border-white/[0.07] hover:border-[#D4A853]/35 cursor-pointer select-none transition-colors">
              <input
                type="checkbox"
                checked={applyToOthers}
                onChange={(e) => setApplyToOthers(e.target.checked)}
                className="mt-0.5 w-3.5 h-3.5 rounded accent-[#D4A853] shrink-0"
              />
              <span className="text-[12px] leading-relaxed text-[#ECEEF2] tabular-nums">
                {`同时应用于其余 ${otherNeedPwdCount} 个待解压任务`}
              </span>
            </label>
          )}

          <div className="flex items-center justify-end gap-2 pt-1">
            <button
              type="button"
              disabled={submitting}
              onClick={() => setPasswordPromptTask(null)}
              className="px-4 py-2 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] border border-white/[0.08] text-[#ECEEF2] text-[13px] font-medium transition-colors disabled:opacity-45"
            >
              稍后处理
            </button>
            <button
              type="submit"
              disabled={submitting}
              className="px-4 py-2 rounded-lg bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] font-medium text-[13px] inline-flex items-center gap-2 transition-colors disabled:opacity-50 tabular-nums"
            >
              {submitting && <Loader2 className="w-4 h-4 animate-spin" />}
              <span>
                {applyToOthers && otherNeedPwdCount > 0
                  ? `解锁并解压 (${otherNeedPwdCount + 1})`
                  : '解锁并解压'}
              </span>
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
