import React, { Suspense, lazy, useEffect, useState } from 'react';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  FolderDown,
  Info,
  X,
} from 'lucide-react';
import { isTauriRuntime, tauriApi } from './api/tauri';
import { PlayerBar } from './components/PlayerBar';
import { Sidebar } from './components/Sidebar';
import { useAppStore } from './store/useAppStore';
import {
  TOP_MODAL_SELECTOR,
  clampTrackSeekPosition,
  isVirtualCueTrack,
  resolveEffectiveTrackDuration,
} from './utils/audioFormat';

// Code-split primary & secondary workspaces (loaded on demand; primary chunks idle-prewarmed)
const CatalogPage = lazy(() =>
  import('./pages/CatalogPage').then((m) => ({ default: m.CatalogPage })),
);
const LibraryPage = lazy(() =>
  import('./pages/LibraryPage').then((m) => ({ default: m.LibraryPage })),
);
const DapPage = React.lazy(() =>
  import('./pages/DapPage').then((m) => ({ default: m.DapPage })),
);
const DownloadsPage = React.lazy(() =>
  import('./pages/DownloadsPage').then((m) => ({ default: m.DownloadsPage })),
);
const OpticalPage = React.lazy(() =>
  import('./pages/OpticalPage').then((m) => ({ default: m.OpticalPage })),
);
const SettingsPage = React.lazy(() =>
  import('./pages/SettingsPage').then((m) => ({ default: m.SettingsPage })),
);

// Code-split global overlays & modals (strictly mounted only when open)
const MiniTransportBar = React.lazy(() =>
  import('./components/MiniTransportBar').then((m) => ({
    default: m.MiniTransportBar,
  })),
);
const AbCompareBar = React.lazy(() =>
  import('./components/AbCompareBar').then((m) => ({ default: m.AbCompareBar })),
);
const NowPlayingDrawer = React.lazy(() =>
  import('./components/NowPlayingDrawer').then((m) => ({
    default: m.NowPlayingDrawer,
  })),
);
const AlbumDetailModal = React.lazy(() =>
  import('./components/AlbumDetailModal').then((m) => ({
    default: m.AlbumDetailModal,
  })),
);
const LoginModal = React.lazy(() =>
  import('./components/LoginModal').then((m) => ({ default: m.LoginModal })),
);
const PasswordPromptModal = React.lazy(() =>
  import('./components/PasswordPromptModal').then((m) => ({
    default: m.PasswordPromptModal,
  })),
);
const CommandPaletteModal = React.lazy(() =>
  import('./components/CommandPaletteModal').then((m) => ({
    default: m.CommandPaletteModal,
  })),
);
const MasterPurityModal = React.lazy(() =>
  import('./components/MasterPurityModal').then((m) => ({
    default: m.MasterPurityModal,
  })),
);
const EditionDiffModal = React.lazy(() =>
  import('./components/EditionDiffModal').then((m) => ({
    default: m.EditionDiffModal,
  })),
);
const RepackageModal = React.lazy(() =>
  import('./components/RepackageModal').then((m) => ({
    default: m.RepackageModal,
  })),
);
const TagFilenameModal = React.lazy(() =>
  import('./components/TagFilenameModal').then((m) => ({
    default: m.TagFilenameModal,
  })),
);
const CueSplitModal = React.lazy(() =>
  import('./components/CueSplitModal').then((m) => ({
    default: m.CueSplitModal,
  })),
);
const OpticalRipModal = React.lazy(() =>
  import('./components/optical/OpticalRipModal').then((m) => ({
    default: m.OpticalRipModal,
  })),
);
const BaiduSetupWizard = React.lazy(() =>
  import('./components/BaiduSetupWizard').then((m) => ({
    default: m.BaiduSetupWizard,
  })),
);

const INTERACTIVE_SPACE_SELECTOR =
  'button, a, summary, input, textarea, select, [contenteditable="true"], [contenteditable=""], [role="button"], [role="checkbox"], [role="switch"], [role="menuitem"], [role="option"], [role="tab"], [role="slider"], [role="radio"]';

function isElementTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (target.isContentEditable) return true;
  return false;
}

function isTypingTarget(target: EventTarget | null): boolean {
  if (isElementTypingTarget(target)) return true;
  if (typeof document !== 'undefined' && isElementTypingTarget(document.activeElement)) {
    return true;
  }
  return false;
}

function isInteractiveSpaceTarget(target: EventTarget | null): boolean {
  if (isTypingTarget(target)) return true;
  if (target instanceof Element && target.closest(INTERACTIVE_SPACE_SELECTOR)) {
    return true;
  }
  if (typeof document !== 'undefined') {
    const active = document.activeElement;
    if (
      active &&
      active !== document.body &&
      active !== document.documentElement &&
      active.closest(INTERACTIVE_SPACE_SELECTOR)
    ) {
      return true;
    }
  }
  return false;
}

export const App: React.FC = () => {
  const activeWorkspace = useAppStore((s) => s.activeWorkspace);
  const miniMode = useAppStore((s) => s.miniMode);
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const abCompareHasSlot = useAppStore((s) =>
    Boolean(s.abCompare.slotA || s.abCompare.slotB),
  );
  const nowPlayingOpen = useAppStore((s) => s.nowPlayingOpen);
  const detailOpen = useAppStore((s) => s.detailOpen);
  const loginModalOpen = useAppStore((s) => s.loginModalOpen);
  const passwordPromptOpen = useAppStore((s) => Boolean(s.passwordPromptTask));
  const commandPaletteOpen = useAppStore((s) => s.commandPaletteOpen);
  const purityModalOpen = useAppStore((s) => s.purityModalOpen);
  const editionDiffModalOpen = useAppStore((s) => s.editionDiffModalOpen);
  const repackageModalOpen = useAppStore((s) => s.repackageModalOpen);
  const tagFilenameModalOpen = useAppStore((s) => s.tagFilenameModalOpen);
  const cueSplitModalOpen = useAppStore((s) => s.cueSplitModalOpen);
  const opticalRipModalOpen = useAppStore((s) => s.opticalRipModalOpen);
  const baiduWizardModalOpen = useAppStore((s) => s.baiduWizardModalOpen);
  const setBaiduWizardModalOpen = useAppStore((s) => s.setBaiduWizardModalOpen);
  const toasts = useAppStore((s) => s.toasts);
  const dismissToast = useAppStore((s) => s.dismissToast);
  const [isDragOver, setIsDragOver] = useState(false);

  // Idle prewarm primary workspace chunks after first paint for instant tab switching
  useEffect(() => {
    const win = window as Window & {
      requestIdleCallback?: (cb: () => void, opts?: { timeout?: number }) => number;
      cancelIdleCallback?: (handle: number) => void;
    };
    const prewarm = () => {
      void import('./pages/LibraryPage').catch(() => {});
      void import('./pages/CatalogPage').catch(() => {});
    };
    if (typeof win.requestIdleCallback === 'function') {
      const idleId = win.requestIdleCallback(prewarm, { timeout: 600 });
      return () => {
        if (typeof win.cancelIdleCallback === 'function') {
          win.cancelIdleCallback(idleId);
        }
      };
    }
    const timerId = window.setTimeout(prewarm, 120);
    return () => {
      window.clearTimeout(timerId);
    };
  }, []);

  // Bootstrap initial state & register real-time Tauri event listeners
  useEffect(() => {
    const store = useAppStore.getState();
    void store.bootstrapApp();

    const unlistenPromises = [
      tauriApi.onPipelineUpdated((payload) => {
        useAppStore.getState().upsertTaskFromEvent(payload);
      }),
      tauriApi.onPlayerState((state) => {
        useAppStore.getState().setPlaybackFromEvent(state);
      }),
      tauriApi.onPlayerProgress((progress) => {
        useAppStore.getState().handlePlayerProgress(progress);
      }),
      tauriApi.onPlayerError((message) => {
        useAppStore.getState().handlePlayerError(message);
      }),
      tauriApi.onLibraryCoverUpdated((res) => {
        useAppStore.getState().handleLibraryCoverUpdated(res);
      }),
      tauriApi.onLibraryCoverProgress((ev) => {
        useAppStore.getState().handleLibraryCoverProgress(ev);
      }),
      tauriApi.onLibraryScanProgress((ev) => {
        useAppStore.getState().handleLibraryScanProgress(ev);
      }),
      tauriApi.onUpdaterProgress((ev) => {
        useAppStore.getState().handleUpdaterProgress(ev);
      }),
      tauriApi.onNewReleases((notice) => {
        useAppStore.getState().handleNewReleaseEvent(notice);
      }),
      tauriApi.onBaiduOAuthUpdated((status) => {
        useAppStore.getState().setBaiduAuthFromEvent(status);
      }),
      tauriApi.onDapStatusChanged((event) => {
        useAppStore.getState().handleDapStatusEvent(event);
      }),
      tauriApi.onDapLibraryUpdated((snapshot) => {
        useAppStore.getState().handleDapLibraryUpdated(snapshot);
      }),
      tauriApi.onDapSyncProgress((progress) => {
        useAppStore.getState().handleDapSyncProgress(progress);
      }),
      tauriApi.onDapEnrichProgress((progress) => {
        useAppStore.getState().handleDapEnrichProgress(progress);
      }),
      tauriApi.onDapJunkProgress((progress) => {
        useAppStore.getState().setDapJunkProgress(progress);
      }),
      tauriApi.onDapCacheProgress((progress) => {
        useAppStore.getState().setDapCacheProgress(progress);
      }),
      tauriApi.onLibraryAutoRefreshed(() => {
        void useAppStore.getState().handleLibraryAutoRefreshed();
      }),
      tauriApi.onSacdExportProgress((ev) => {
        useAppStore.getState().handleSacdExportProgress(ev);
      }),
      tauriApi.onCueSplitProgress((ev) => {
        useAppStore.getState().handleCueSplitProgress(ev);
      }),
      tauriApi.onCatalogBatchProgress((ev) => {
        useAppStore.getState().handleCatalogBatchProgress(ev);
      }),
      tauriApi.onBatchPurityProgress((ev) => {
        useAppStore.getState().handleBatchPurityProgress(ev);
      }),
      tauriApi.onDapBatchProgress((ev) => {
        useAppStore.getState().handleDapBatchProgress(ev);
      }),
      tauriApi.onOpticalStatusChanged((snapshot) => {
        useAppStore.getState().handleOpticalStatusChanged(snapshot);
      }),
      tauriApi.onOpticalRipProgress((ev) => {
        useAppStore.getState().handleOpticalRipProgress(ev);
      }),
      tauriApi.onRepackageProgress((ev) => {
        useAppStore.getState().handleRepackageProgress(ev);
      }),
      tauriApi.onIntegrityProgress((ev) => {
        useAppStore.getState().handleIntegrityProgress(ev);
      }),
    ];

    return () => {
      void Promise.all(unlistenPromises).then((unlisteners) => {
        for (const unlisten of unlisteners) {
          try {
            unlisten();
          } catch {
            // ignore cleanup errors
          }
        }
      });
    };
  }, []);

  // Tauri v2 window drag-and-drop local music folder import
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let unlisten: (() => void) | null = null;
    let disposed = false;
    let hasExternalFiles = false;

    const resetDrag = () => {
      hasExternalFiles = false;
      setIsDragOver(false);
    };

    window.addEventListener('blur', resetDrag);

    try {
      void getCurrentWebviewWindow()
        .onDragDropEvent((event) => {
          if (disposed) return;
          const payload = event.payload;
          if (payload.type === 'enter') {
            hasExternalFiles =
              Array.isArray(payload.paths) && payload.paths.length > 0;
            setIsDragOver(hasExternalFiles);
          } else if (payload.type === 'over') {
            if (hasExternalFiles) {
              setIsDragOver(true);
            }
          } else if (payload.type === 'leave') {
            resetDrag();
          } else if (payload.type === 'drop') {
            const droppedPaths = Array.isArray(payload.paths) ? payload.paths : [];
            resetDrag();
            if (droppedPaths.length > 0) {
              void (async () => {
                const store = useAppStore.getState();
                for (const droppedPath of droppedPaths) {
                  if (!droppedPath || typeof droppedPath !== 'string') continue;
                  try {
                    await store.addLibraryFolder(droppedPath);
                  } catch {
                    // Errors are surfaced via toast inside addLibraryFolder
                  }
                }
              })();
            }
          }
        })
        .then((fn) => {
          if (disposed) {
            try {
              fn();
            } catch {
              // ignore cleanup errors
            }
          } else {
            unlisten = fn;
          }
        })
        .catch(() => {
          // ignore when drag-drop listener is unavailable
        });
    } catch {
      // ignore outside Tauri webview window
    }

    return () => {
      disposed = true;
      window.removeEventListener('blur', resetDrag);
      if (unlisten) {
        try {
          unlisten();
        } catch {
          // ignore cleanup errors
        }
      }
    };
  }, []);

  // Global desktop keyboard shortcuts (Space, ArrowLeft/Right seek, Ctrl+K, Ctrl+L, Alt+Q, Esc)
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        const s = useAppStore.getState();
        s.setCommandPaletteOpen(!s.commandPaletteOpen);
        return;
      }

      if (
        (e.ctrlKey || e.metaKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === 'l' &&
        !isTypingTarget(e.target)
      ) {
        e.preventDefault();
        useAppStore.getState().locateCurrentTrackAlbum();
        return;
      }

      if (
        e.altKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        e.key.toLowerCase() === 'q' &&
        !isTypingTarget(e.target)
      ) {
        e.preventDefault();
        const s = useAppStore.getState();
        s.setQueueDrawerOpen(!s.queueDrawerOpen);
        return;
      }

      if (
        e.altKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        e.key.toLowerCase() === 'b' &&
        !isTypingTarget(e.target)
      ) {
        const s = useAppStore.getState();
        if (s.abCompare.active) {
          e.preventDefault();
          void s.switchAbCompare();
        }
        return;
      }

      if (
        (e.ctrlKey || e.metaKey) &&
        !e.altKey &&
        !e.shiftKey &&
        (e.key === 'ArrowUp' || e.key === 'ArrowDown') &&
        !isTypingTarget(e.target)
      ) {
        e.preventDefault();
        const s = useAppStore.getState();
        const bitPerfectLocked = Boolean(
          s.settings.bitPerfectMode || s.playback.bitPerfectMode,
        );
        if (bitPerfectLocked) {
          const lockTitle = '源码直通模式下音量锁定 0.0 dB';
          if (!s.toasts.some((t) => t.title === lockTitle)) {
            s.pushToast({
              tone: 'info',
              title: lockTitle,
            });
          }
          return;
        }
        const step = e.key === 'ArrowUp' ? 5 : -5;
        const base = s.playback.muted ? 0 : s.playback.volume;
        const next = Math.max(0, Math.min(100, base + step));
        if (s.playback.muted && next > 0) {
          void s.setMuted(false);
        }
        void s.setVolume(next);
        return;
      }

      if (
        (e.ctrlKey || e.metaKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === 'm' &&
        !isTypingTarget(e.target)
      ) {
        e.preventDefault();
        const s = useAppStore.getState();
        void s.setMuted(!s.playback.muted);
        return;
      }

      if (e.key === 'Escape') {
        if (e.defaultPrevented) return;
        const s = useAppStore.getState();
        if (s.opticalRipModalOpen) {
          e.preventDefault();
          if (!s.opticalRipProgress?.running && !s.opticalSnapshot?.ripping) {
            s.closeOpticalRipModal();
          }
          return;
        }
        if (s.cueSplitModalOpen) {
          e.preventDefault();
          if (!s.cueSplitRunning) {
            s.closeCueSplitModal();
          }
          return;
        }
        if (s.editionDiffModalOpen) {
          e.preventDefault();
          s.closeEditionDiffModal();
          return;
        }
        if (s.purityModalOpen) {
          e.preventDefault();
          s.closePurityModal();
          return;
        }
        if (s.repackageModalOpen) {
          e.preventDefault();
          if (!s.repackageProgress?.running) {
            s.closeRepackageModal();
          }
          return;
        }
        if (s.tagFilenameModalOpen) {
          e.preventDefault();
          s.closeTagFilenameModal();
          return;
        }
        if (s.batchPurityModalOpen) {
          e.preventDefault();
          if (!s.batchPurityProgress?.running) {
            s.setBatchPurityModalOpen(false);
          }
          return;
        }
        if (s.duplicateEditionsModalOpen) {
          e.preventDefault();
          s.setDuplicateEditionsModalOpen(false);
          return;
        }
        if (s.coverRematchModalOpen) {
          e.preventDefault();
          if (!s.coverRematchProgress?.running) {
            s.setCoverRematchModalOpen(false);
          }
          return;
        }
        if (s.commandPaletteOpen) {
          e.preventDefault();
          s.setCommandPaletteOpen(false);
          return;
        }
        if (s.passwordPromptTask) {
          e.preventDefault();
          s.setPasswordPromptTask(null);
          return;
        }
        if (s.loginModalOpen) {
          e.preventDefault();
          s.setLoginModalOpen(false);
          return;
        }
        if (s.baiduWizardModalOpen) {
          e.preventDefault();
          s.setBaiduWizardModalOpen(false);
          return;
        }

        const domModals = document.querySelectorAll(TOP_MODAL_SELECTOR);
        const hasUnmanagedDomModal = s.detailOpen
          ? domModals.length > 1
          : domModals.length > 0;
        if (hasUnmanagedDomModal) {
          return;
        }

        if (s.detailOpen) {
          e.preventDefault();
          s.closeAlbumDetail();
        } else if (s.queueDrawerOpen) {
          e.preventDefault();
          s.setQueueDrawerOpen(false);
        } else if (s.nowPlayingOpen) {
          e.preventDefault();
          s.setNowPlayingOpen(false);
        }
        return;
      }

      if (e.defaultPrevented) return;
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (isTypingTarget(e.target)) return;

      const s = useAppStore.getState();
      const hasBlockingModal =
        s.opticalRipModalOpen ||
        s.cueSplitModalOpen ||
        s.editionDiffModalOpen ||
        s.purityModalOpen ||
        s.repackageModalOpen ||
        s.tagFilenameModalOpen ||
        s.batchPurityModalOpen ||
        s.duplicateEditionsModalOpen ||
        s.coverRematchModalOpen ||
        s.commandPaletteOpen ||
        Boolean(s.passwordPromptTask) ||
        s.loginModalOpen ||
        s.baiduWizardModalOpen ||
        s.detailOpen ||
        Boolean(document.querySelector(TOP_MODAL_SELECTOR));

      if (e.key === '/') {
        const anyModalOpen =
          hasBlockingModal ||
          s.queueDrawerOpen ||
          s.nowPlayingOpen ||
          Boolean(
            document.querySelector(
              `${TOP_MODAL_SELECTOR}, [role="dialog"], [aria-modal="true"]`,
            ),
          );
        if (!anyModalOpen) {
          const input = document.querySelector<HTMLInputElement>(
            '[data-page-search-input="true"]',
          );
          if (input) {
            e.preventDefault();
            input.focus();
            input.select();
            return;
          }
        }
        return;
      }

      if (hasBlockingModal) return;

      if (e.code === 'Space') {
        if (isInteractiveSpaceTarget(e.target)) return;
        if (s.playback.currentTrack || s.playback.auditionTrack) {
          e.preventDefault();
          void s.togglePlay();
        }
        return;
      }

      if (e.code === 'ArrowLeft' || e.code === 'ArrowRight') {
        if (
          e.target instanceof Element &&
          e.target.closest('[role="slider"]')
        ) {
          return;
        }
        if (s.playback.currentTrack || s.playback.auditionTrack) {
          e.preventDefault();
          const progress = s.playbackProgress;
          const hasLiveProgress = Boolean(
            progress &&
              (progress.positionSecs > 0 ||
                progress.durationSecs > 0 ||
                progress.isPlaying),
          );
          const reportedDur =
            (hasLiveProgress && progress.durationSecs > 0
              ? progress.durationSecs
              : 0) ||
            s.playback.durationSecs ||
            0;
          const effectiveDuration = resolveEffectiveTrackDuration(
            s.playback.currentTrack,
            reportedDur,
            s.playback.isAudition,
          );
          const strictCue =
            !s.playback.isAudition && isVirtualCueTrack(s.playback.currentTrack);
          const rawLivePos = hasLiveProgress
            ? progress.positionSecs
            : s.playback.positionSecs || 0;
          const clampedLivePos = clampTrackSeekPosition(
            rawLivePos,
            effectiveDuration,
            strictCue,
          );
          const delta = e.code === 'ArrowLeft' ? -5 : 5;
          const target = clampTrackSeekPosition(
            clampedLivePos + delta,
            effectiveDuration,
            strictCue,
          );
          void s.seekPlayer(target);
        }
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, []);

  if (miniMode) {
    return (
      <Suspense fallback={<div className="h-screen w-screen bg-[#0C0D10]" />}>
        <MiniTransportBar />
      </Suspense>
    );
  }

  return (
    <div className="h-screen w-screen overflow-hidden flex flex-col bg-[#0C0D10] text-[#ECEEF2] selection:bg-[#D4A853]/25 selection:text-[#ECEEF2]">
      {/* Main Split Workspace */}
      <div className="relative flex-1 flex min-h-0 overflow-hidden">
        <Sidebar />
        <main
          id="hiresdesk-main-scroll"
          className="flex-1 min-w-0 h-full overflow-y-auto scroll-smooth"
        >
          <Suspense fallback={<div className="h-full w-full bg-[#0C0D10]" />}>
            {activeWorkspace === 'catalog' && <CatalogPage />}
            {activeWorkspace === 'downloads' && <DownloadsPage />}
            {activeWorkspace === 'library' && <LibraryPage />}
            {activeWorkspace === 'dap' && <DapPage />}
            {activeWorkspace === 'optical' && <OpticalPage />}
            {activeWorkspace === 'settings' && <SettingsPage />}
          </Suspense>
        </main>
      </div>

      {/* Reference Master A/B Comparator Bar (docked above PlayerBar when active) */}
      {(abCompareActive || abCompareHasSlot) && (
        <Suspense fallback={null}>
          <AbCompareBar />
        </Suspense>
      )}

      {/* Persistent Bottom Hi-Res Player */}
      <PlayerBar />

      {/* Global Overlays & Modals (strictly mounted only when open) */}
      {nowPlayingOpen && (
        <Suspense fallback={null}>
          <NowPlayingDrawer />
        </Suspense>
      )}
      {detailOpen && (
        <Suspense fallback={null}>
          <AlbumDetailModal />
        </Suspense>
      )}
      {loginModalOpen && (
        <Suspense fallback={null}>
          <LoginModal />
        </Suspense>
      )}
      {passwordPromptOpen && (
        <Suspense fallback={null}>
          <PasswordPromptModal />
        </Suspense>
      )}
      {commandPaletteOpen && (
        <Suspense fallback={null}>
          <CommandPaletteModal />
        </Suspense>
      )}
      {purityModalOpen && (
        <Suspense fallback={null}>
          <MasterPurityModal />
        </Suspense>
      )}
      {editionDiffModalOpen && (
        <Suspense fallback={null}>
          <EditionDiffModal />
        </Suspense>
      )}
      {repackageModalOpen && (
        <Suspense fallback={null}>
          <RepackageModal />
        </Suspense>
      )}
      {tagFilenameModalOpen && (
        <Suspense fallback={null}>
          <TagFilenameModal />
        </Suspense>
      )}
      {cueSplitModalOpen && (
        <Suspense fallback={null}>
          <CueSplitModal />
        </Suspense>
      )}
      {opticalRipModalOpen && activeWorkspace !== 'optical' && (
        <Suspense fallback={null}>
          <OpticalRipModal />
        </Suspense>
      )}
      {baiduWizardModalOpen && (
        <Suspense fallback={null}>
          <BaiduSetupWizard
            mode="modal"
            onClose={() => setBaiduWizardModalOpen(false)}
          />
        </Suspense>
      )}

      {/* Drag-and-Drop Local Folder Import Overlay */}
      {isDragOver && (
        <div className="pointer-events-none fixed inset-0 z-50 flex items-center justify-center bg-[#0C0D10]/90">
          <div className="rounded-2xl bg-[#121419] border border-[#D4A853]/40 px-10 py-8 flex flex-col items-center gap-3 shadow-popover">
            <div className="w-11 h-11 rounded-xl bg-[#D4A853]/12 border border-[#D4A853]/25 flex items-center justify-center text-[#D4A853]">
              <FolderDown className="w-5 h-5" />
            </div>
            <p className="text-[15px] font-medium text-[#ECEEF2]">
              松开即可导入本地音乐目录
            </p>
            <p className="text-[12px] text-[#9BA1AE]">
              将自动扫描目录中的无损音轨与专辑封面
            </p>
          </div>
        </div>
      )}

      {/* Non-intrusive Toast Notification Stack */}
      {toasts.length > 0 && (
        <div
          className={`fixed right-5 ${
            abCompareActive || abCompareHasSlot ? 'bottom-[148px]' : 'bottom-[100px]'
          } z-50 flex flex-col gap-2 w-[340px] max-w-[calc(100vw-2.5rem)] pointer-events-none transition-[bottom] duration-150`}
        >
          {toasts.map((toast) => (
            <div
              key={toast.id}
              className={`pointer-events-auto rounded-xl px-3.5 py-3 border shadow-popover flex items-start gap-2.5 transition-all ${
                toast.tone === 'success'
                  ? 'bg-[#121815] border-emerald-500/30 text-emerald-100'
                  : toast.tone === 'warning'
                    ? 'bg-[#1A1610] border-amber-500/35 text-amber-100'
                    : toast.tone === 'error'
                      ? 'bg-[#1B1215] border-rose-500/35 text-rose-100'
                      : 'bg-[#161920] border-white/[0.12] text-[#ECEEF2]'
              }`}
            >
              <div className="shrink-0 mt-0.5">
                {toast.tone === 'success' ? (
                  <CheckCircle2 className="w-4 h-4 text-emerald-400" />
                ) : toast.tone === 'warning' ? (
                  <AlertTriangle className="w-4 h-4 text-amber-400" />
                ) : toast.tone === 'error' ? (
                  <AlertCircle className="w-4 h-4 text-rose-400" />
                ) : (
                  <Info className="w-4 h-4 text-[#D4A853]" />
                )}
              </div>
              <div className="min-w-0 flex-1">
                <p className="text-[13px] font-medium leading-snug">{toast.title}</p>
                {toast.description && (
                  <p className="text-[12px] opacity-80 mt-0.5 leading-snug break-words">
                    {toast.description}
                  </p>
                )}
                {toast.actions && toast.actions.length > 0 && (
                  <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                    {toast.actions.map((action, idx) => (
                      <button
                        key={`${action.label}-${idx}`}
                        type="button"
                        onClick={() => {
                          dismissToast(toast.id);
                          action.onClick();
                        }}
                        className={
                          action.primary
                            ? 'px-2.5 py-1 rounded-md bg-[#D4A853] hover:bg-[#DFB968] text-[#111215] text-[12px] font-semibold transition-colors'
                            : 'px-2.5 py-1 rounded-md bg-white/[0.06] hover:bg-white/[0.12] border border-white/[0.1] text-[#ECEEF2] text-[12px] font-medium transition-colors'
                        }
                      >
                        {action.label}
                      </button>
                    ))}
                  </div>
                )}
              </div>
              <button
                type="button"
                onClick={() => dismissToast(toast.id)}
                className="p-0.5 rounded opacity-60 hover:opacity-100 transition-opacity shrink-0"
                aria-label="关闭通知"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
};

export default App;
