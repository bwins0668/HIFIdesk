import React, { useEffect, useState } from 'react';
import {
  CheckCircle2,
  Crosshair,
  FolderPlus,
  Layers,
  Loader2,
  Trash2,
  Unlink,
  Wrench,
  X,
} from 'lucide-react';
import { formatBytes } from '../../api/tauri';
import { useAppStore } from '../../store/useAppStore';

export interface DapMaintenancePopoverProps {
  open: boolean;
  onClose: () => void;
  isConnected: boolean;
  deviceLabel: string;
  targetRootInput: string;
  onTargetRootInputChange: (value: string) => void;
  onSaveTargetRoot: () => void | Promise<void>;
  savingTargetRoot: boolean;
  customRoots: string[];
  dapLoading: boolean;
  onBindCustomFolder: () => void | Promise<void>;
  onUnbindCustomFolder: (root: string) => void | Promise<unknown>;
  isEnriching: boolean;
  enrichDone: number;
  enrichTotal: number;
  triggeringEnrich: boolean;
  onTriggerEnrich: () => void | Promise<void>;
  hiddenJunkCount: number;
  hiddenJunkBytes: number;
  cleaningJunk: boolean;
  junkRunning: boolean;
  onCleanJunkFiles: () => void | Promise<void>;
  onCancelJunkCleanup: () => void | Promise<void>;
  onOpenDedup?: () => void;
  onOpenCoverRematch?: () => void;
  missingCoverCount?: number;
  dedupDisabled?: boolean;
  coverRematchDisabled?: boolean;
}

export const DapMaintenancePopover: React.FC<DapMaintenancePopoverProps> = ({
  open,
  onClose,
  isConnected,
  deviceLabel,
  targetRootInput,
  onTargetRootInputChange,
  onSaveTargetRoot,
  savingTargetRoot,
  customRoots,
  dapLoading,
  onBindCustomFolder,
  onUnbindCustomFolder,
  isEnriching,
  enrichDone,
  enrichTotal,
  triggeringEnrich,
  onTriggerEnrich,
  hiddenJunkCount,
  hiddenJunkBytes,
  cleaningJunk,
  junkRunning,
  onCleanJunkFiles,
  onCancelJunkCleanup,
  onOpenDedup,
  onOpenCoverRematch,
  missingCoverCount = 0,
  dedupDisabled = false,
  coverRematchDisabled = false,
}) => {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const [confirmingJunk, setConfirmingJunk] = useState(false);

  useEffect(() => {
    if (!open || hiddenJunkCount === 0) {
      setConfirmingJunk(false);
    }
  }, [open, hiddenJunkCount]);

  useEffect(() => {
    if (!open) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        const modals = document.querySelectorAll<HTMLElement>(
          '[data-top-modal="true"], [role="dialog"][aria-modal="true"]',
        );
        for (let i = 0; i < modals.length; i += 1) {
          const z = Number.parseInt(window.getComputedStyle(modals[i]).zIndex, 10) || 0;
          if (z > 30) return;
        }
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [open, onClose]);

  if (!open) return null;

  const isJunkBusy = junkRunning || cleaningJunk;
  const maxHeightClass = abCompareActive
    ? 'max-h-[calc(100vh-196px)]'
    : 'max-h-[calc(100vh-140px)]';

  return (
    <>
      <div className="fixed inset-0 z-20" onClick={onClose} />
      <div
        role="dialog"
        aria-modal="true"
        data-top-modal="true"
        aria-label="维护工具"
        className={`absolute right-0 top-10 z-30 w-[356px] max-w-[calc(100vw-2rem)] ${maxHeightClass} overflow-y-auto rounded-xl bg-[#121419]/95 backdrop-blur-xl border border-white/[0.1] shadow-popover`}
      >
        {/* Popover Header */}
        <div className="sticky top-0 z-10 px-4 py-3 bg-[#0C0D10] border-b border-white/[0.07] flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 min-w-0">
            <Wrench className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
            <span className="text-[13px] font-semibold text-[#ECEEF2] shrink-0">维护工具</span>
            <span
              title={deviceLabel}
              className="text-[11px] font-mono text-[#636978] truncate"
            >
              · {deviceLabel}
            </span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭维护工具菜单"
            className="p-1 rounded-md text-[#636978] hover:text-[#ECEEF2] hover:bg-white/[0.06] transition-colors shrink-0"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>

        <div className="p-4 space-y-3.5">
          {/* 1. Library Maintenance Tools (Dedup & Cover Rematch) */}
          {isConnected && (onOpenDedup || onOpenCoverRematch) && (
            <>
              <div className="space-y-1.5">
                <span className="text-[12px] font-medium text-[#ECEEF2]">曲库整理</span>
                <div className="space-y-1.5">
                  {onOpenDedup && (
                    <button
                      type="button"
                      disabled={dedupDisabled}
                      onClick={() => {
                        onClose();
                        onOpenDedup();
                      }}
                      className="w-full px-3 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] hover:border-[#D4A853]/35 text-left transition-colors disabled:opacity-45"
                    >
                      <div className="flex items-center gap-2 min-w-0">
                        <Layers className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                        <p className="text-[12px] font-medium text-[#ECEEF2] truncate">
                          播放器去重
                        </p>
                      </div>
                      <p className="text-[11px] text-[#636978] truncate mt-0.5 pl-5">
                        清理重复曲目与低规格版本
                      </p>
                    </button>
                  )}
                  {onOpenCoverRematch && (
                    <button
                      type="button"
                      disabled={coverRematchDisabled}
                      onClick={() => {
                        onClose();
                        onOpenCoverRematch();
                      }}
                      className="w-full px-3 py-2 rounded-lg bg-[#161920] hover:bg-white/[0.08] border border-white/[0.08] hover:border-[#D4A853]/35 text-left transition-colors disabled:opacity-45"
                    >
                      <div className="flex items-center justify-between gap-2 min-w-0">
                        <div className="flex items-center gap-2 min-w-0">
                          <Crosshair className="w-3.5 h-3.5 text-[#D4A853] shrink-0" />
                          <p className="text-[12px] font-medium text-[#ECEEF2] truncate">
                            重新匹配封面
                          </p>
                        </div>
                        {missingCoverCount > 0 && (
                          <span className="px-1.5 py-0.5 rounded text-[11px] font-mono tabular-nums bg-amber-500/15 text-amber-300 shrink-0">
                            缺 {missingCoverCount}
                          </span>
                        )}
                      </div>
                      <p className="text-[11px] text-[#636978] truncate mt-0.5 pl-5">
                        补全缺失封面或重新匹配专辑封面
                      </p>
                    </button>
                  )}
                </div>
              </div>

              <div className="h-px bg-white/[0.06]" />
            </>
          )}

          {/* 2. Target Sync Root Directory */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[12px] font-medium text-[#ECEEF2]">同步目录</span>
              <span
                title={`/${targetRootInput.trim() || 'Music'}`}
                className="text-[11px] font-mono text-[#636978] truncate max-w-[160px]"
              >
                /{targetRootInput.trim() || 'Music'}
              </span>
            </div>
            <div className="flex items-center gap-2">
              <input
                type="text"
                value={targetRootInput}
                onChange={(e) => onTargetRootInputChange(e.target.value)}
                onBlur={() => void onSaveTargetRoot()}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void onSaveTargetRoot();
                }}
                placeholder="Music"
                className="flex-1 min-w-0 px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.08] focus:border-[#D4A853]/60 focus:outline-none text-[12px] font-mono text-[#ECEEF2]"
              />
              <button
                type="button"
                onClick={() => void onSaveTargetRoot()}
                disabled={savingTargetRoot}
                className="px-3 py-1.5 rounded-lg bg-white/[0.05] hover:bg-white/[0.09] text-zinc-200 border border-white/[0.08] text-[12px] font-medium shrink-0 transition-colors disabled:opacity-50"
              >
                {savingTargetRoot ? '保存中' : '保存'}
              </button>
            </div>
            <p className="text-[11px] text-[#636978]">默认写入该子目录</p>
          </div>

          <div className="h-px bg-white/[0.06]" />

          {/* 3. Metadata Enrichment & Residual Files Cleanup */}
          {isConnected && (
            <>
              <div className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[#ECEEF2]">
                    封面与音频规格
                  </span>
                  {isEnriching && (
                    <span className="text-[11px] font-mono tabular-nums text-[#D4A853]">
                      {enrichDone}/{enrichTotal > 0 ? enrichTotal : '...'}
                    </span>
                  )}
                </div>
                <p className="text-[11px] text-[#636978]">解析缺失封面与采样率</p>
                <button
                  type="button"
                  onClick={() => {
                    void onTriggerEnrich();
                    onClose();
                  }}
                  disabled={isEnriching || triggeringEnrich}
                  className="w-full px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-45"
                >
                  {(isEnriching || triggeringEnrich) && (
                    <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853]" />
                  )}
                  <span>{isEnriching ? '正在解析...' : '解析封面与码率'}</span>
                </button>
              </div>

              <div className="h-px bg-white/[0.06]" />

              {/* 3. System Residual Files Cleanup */}
              <div className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[#ECEEF2]">
                    清理系统残留文件
                  </span>
                  {hiddenJunkCount > 0 && !isJunkBusy && (
                    <span className="text-[11px] font-mono tabular-nums text-amber-300">
                      {hiddenJunkCount} 项 · {formatBytes(hiddenJunkBytes)}
                    </span>
                  )}
                </div>

                {isJunkBusy ? (
                  <div className="rounded-lg bg-[#161920] border border-[#D4A853]/30 px-3 py-2 flex items-center justify-between gap-2">
                    <span className="text-[12px] text-[#ECEEF2] inline-flex items-center gap-1.5">
                      <Loader2 className="w-3.5 h-3.5 animate-spin text-[#D4A853] shrink-0" />
                      <span>正在清理残留文件...</span>
                    </span>
                    <button
                      type="button"
                      onClick={() => void onCancelJunkCleanup()}
                      className="px-2.5 py-1 rounded-md bg-rose-500/12 hover:bg-rose-500/22 border border-rose-500/30 text-rose-300 text-[11px] font-medium transition-colors shrink-0"
                    >
                      取消
                    </button>
                  </div>
                ) : hiddenJunkCount > 0 ? (
                  <div className="space-y-2">
                    <p className="text-[11px] text-[#9BA1AE]">
                      检测到 {hiddenJunkCount} 个 ._* / .DS_Store 文件
                    </p>

                    {confirmingJunk ? (
                      <div className="flex items-center justify-end gap-2">
                        <span className="text-[11px] text-amber-300 mr-auto">
                          确认永久删除？
                        </span>
                        <button
                          type="button"
                          onClick={() => setConfirmingJunk(false)}
                          className="px-2.5 py-1 rounded-md bg-white/[0.05] hover:bg-white/[0.09] text-[#9BA1AE] text-[12px] transition-colors"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          onClick={() => {
                            setConfirmingJunk(false);
                            void onCleanJunkFiles();
                            onClose();
                          }}
                          className="px-2.5 py-1 rounded-md bg-rose-600 hover:bg-rose-500 text-white text-[12px] font-medium inline-flex items-center gap-1 transition-colors"
                        >
                          <Trash2 className="w-3 h-3" />
                          <span>确认清理</span>
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        onClick={() => setConfirmingJunk(true)}
                        className="w-full px-3 py-1.5 rounded-lg bg-amber-500/12 hover:bg-amber-500/20 text-amber-200 border border-amber-400/30 text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                        <span>清理系统残留文件</span>
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="flex items-center gap-1.5 text-[11px] text-[#636978]">
                    <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400 shrink-0" />
                    <span>无 ._* / .DS_Store 残留文件</span>
                  </div>
                )}
              </div>

              <div className="h-px bg-white/[0.06]" />
            </>
          )}

          {/* 4. Custom TF Card / Local Folder Bindings */}
          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[12px] font-medium text-[#ECEEF2]">
                本地目录与存储卡
              </span>
              {customRoots.length > 0 && (
                <span className="text-[11px] font-mono tabular-nums text-[#636978]">
                  {customRoots.length} 个已绑定
                </span>
              )}
            </div>

            <button
              type="button"
              onClick={() => {
                void onBindCustomFolder();
                onClose();
              }}
              disabled={dapLoading}
              className="w-full px-3 py-1.5 rounded-lg bg-[#161920] hover:bg-white/[0.08] text-[#ECEEF2] border border-white/[0.08] text-[12px] font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-50"
            >
              <FolderPlus className="w-3.5 h-3.5 text-[#9BA1AE]" />
              <span>绑定目录或读卡器</span>
            </button>

            {customRoots.length > 0 && (
              <div className="space-y-1.5 max-h-[120px] overflow-y-auto">
                {customRoots.map((root) => (
                  <div
                    key={root}
                    className="px-2.5 py-1.5 rounded-lg bg-[#161920] border border-white/[0.07] flex items-center justify-between gap-2"
                  >
                    <span
                      title={root}
                      className="text-[11px] font-mono text-[#9BA1AE] truncate min-w-0 flex-1"
                    >
                      {root}
                    </span>
                    <button
                      type="button"
                      onClick={() => void onUnbindCustomFolder(root)}
                      className="px-2 py-0.5 rounded bg-rose-500/10 hover:bg-rose-500/20 text-rose-300 text-[11px] inline-flex items-center gap-1 shrink-0 transition-colors"
                    >
                      <Unlink className="w-3 h-3" />
                      <span>解除</span>
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    </>
  );
};
